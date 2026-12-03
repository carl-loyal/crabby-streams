use std::collections::HashMap;
use std::panic::resume_unwind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::task::AbortHandle;
use tokio::time::Instant;

pub(crate) type Answer = Arc<Option<Value>>;

struct Known {
    at: Instant,
    lifetime: Duration,
    answer: Answer,
    bytes: u64,
}

impl Known {
    fn is_fresh(&self, now: Instant) -> bool {
        now.duration_since(self.at) < self.lifetime
    }
}

#[derive(Default)]
struct Waiting {
    callers: usize,
    fetches: Vec<AbortHandle>,
}

#[derive(Default)]
struct Slot {
    known: OnceCell<Known>,
    waiting: Mutex<Waiting>,
}

impl Slot {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

type Cell = Arc<Slot>;

struct Caller(Cell);

impl Caller {
    fn new(cell: Cell) -> Self {
        cell.waiting().callers += 1;
        Self(cell)
    }
}

impl Drop for Caller {
    fn drop(&mut self) {
        let mut waiting = self.0.waiting();
        waiting.callers = waiting.callers.saturating_sub(1);
        if waiting.callers == 0 {
            for fetch in waiting.fetches.drain(..) {
                fetch.abort();
            }
        }
    }
}

pub(crate) struct Answers {
    most_bytes: u64,
    cells: Mutex<HashMap<String, Cell>>,
}

impl Answers {
    pub(crate) fn new(most_bytes: u64) -> Self {
        Self {
            most_bytes,
            cells: Mutex::new(HashMap::new()),
        }
    }

    fn cells(&self) -> MutexGuard<'_, HashMap<String, Cell>> {
        self.cells.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cell(&self, path: &str) -> Cell {
        let now = Instant::now();
        let mut cells = self.cells();
        if let Some(cell) = cells.get(path)
            && cell.known.get().is_none_or(|known| known.is_fresh(now))
        {
            return Arc::clone(cell);
        }
        cells.retain(|_, cell| {
            cell.known
                .get()
                .map_or(Arc::strong_count(cell) > 1, |known| known.is_fresh(now))
        });
        let mut bytes: u64 = cells
            .values()
            .filter_map(|cell| cell.known.get())
            .map(|known| known.bytes)
            .sum();
        while bytes > self.most_bytes {
            let Some((oldest, freed)) = cells
                .iter()
                .filter_map(|(path, cell)| cell.known.get().map(|known| (path, known)))
                .min_by_key(|(_, known)| known.at)
                .map(|(path, known)| (path.clone(), known.bytes))
            else {
                break;
            };
            cells.remove(&oldest);
            bytes -= freed;
        }
        let cell = Cell::default();
        cells.insert(path.to_owned(), Arc::clone(&cell));
        cell
    }

    fn forget_if_stale(&self, path: &str, cell: &Cell) {
        let now = Instant::now();
        let mut cells = self.cells();
        if cells.get(path).is_some_and(|kept| Arc::ptr_eq(kept, cell))
            && cell.known.get().is_some_and(|known| !known.is_fresh(now))
        {
            cells.remove(path);
        }
    }

    pub(crate) async fn get_or_fetch<Fetch, E>(
        &self,
        path: &str,
        lifetime: Duration,
        fetch: Fetch,
    ) -> Result<Answer, E>
    where
        Fetch: Future<Output = Result<(Option<Value>, u64), E>> + Send + 'static,
        E: Send + 'static,
    {
        let cell = self.cell(path);
        if let Some(known) = cell.known.get() {
            return Ok(Arc::clone(&known.answer));
        }
        let caller = Caller::new(Arc::clone(&cell));
        let kept = Arc::clone(&cell);
        let most_bytes = self.most_bytes;
        let task = tokio::spawn(async move {
            cell.known
                .get_or_try_init(|| async {
                    let (answer, bytes) = fetch.await?;
                    Ok(Known {
                        at: Instant::now(),
                        lifetime: if bytes > most_bytes {
                            Duration::ZERO
                        } else {
                            lifetime
                        },
                        answer: Arc::new(answer),
                        bytes,
                    })
                })
                .await
                .map(|known| Arc::clone(&known.answer))
        });
        caller.0.waiting().fetches.push(task.abort_handle());
        let finished = task.await;
        drop(caller);
        self.forget_if_stale(path, &kept);
        match finished {
            Ok(answer) => answer,
            Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
            Err(_) => std::future::pending().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    const LIFETIME: Duration = Duration::from_secs(3600);
    const SHORT_LIFETIME: Duration = Duration::from_secs(300);
    const ANSWER_BYTES: u64 = 100;
    const ROOM_FOR_TWO: u64 = 2 * ANSWER_BYTES;
    const FETCH_TIME: Duration = Duration::from_millis(300);
    const PATH: &str = "/torrents/7";

    struct Counted {
        answers: Answers,
        fetches: Arc<AtomicUsize>,
        finished: Arc<AtomicUsize>,
    }

    impl Counted {
        fn new(most_bytes: u64) -> Self {
            Self {
                answers: Answers::new(most_bytes),
                fetches: Arc::new(AtomicUsize::new(0)),
                finished: Arc::new(AtomicUsize::new(0)),
            }
        }

        async fn get_sized(
            &self,
            path: &str,
            lifetime: Duration,
            bytes: u64,
        ) -> Result<Answer, ()> {
            let fetches = Arc::clone(&self.fetches);
            let finished = Arc::clone(&self.finished);
            let owned = path.to_owned();
            let fetch = async move {
                fetches.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(FETCH_TIME).await;
                finished.fetch_add(1, Ordering::SeqCst);
                Ok((Some(json!({ "path": owned })), bytes))
            };
            self.answers.get_or_fetch(path, lifetime, fetch).await
        }

        async fn get_for(&self, path: &str, lifetime: Duration) -> Result<Answer, ()> {
            self.get_sized(path, lifetime, ANSWER_BYTES).await
        }

        async fn get(&self, path: &str) -> Result<Answer, ()> {
            self.get_for(path, LIFETIME).await
        }

        fn fetches(&self) -> usize {
            self.fetches.load(Ordering::SeqCst)
        }

        fn finished(&self) -> usize {
            self.finished.load(Ordering::SeqCst)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn lookups_at_the_same_time_share_one_request() {
        let counted = Counted::new(ROOM_FOR_TWO);
        let (first, second) = tokio::join!(counted.get(PATH), counted.get(PATH));
        assert_eq!(first, second);
        assert_eq!(counted.fetches(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_is_kept_for_its_own_lifetime_only() {
        let counted = Counted::new(ROOM_FOR_TWO);
        counted.get(PATH).await.expect("an answer");
        counted
            .get_for("/animes/1/episodes/2", SHORT_LIFETIME)
            .await
            .expect("an answer");
        tokio::time::advance(SHORT_LIFETIME).await;
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 2);
        counted
            .get_for("/animes/1/episodes/2", SHORT_LIFETIME)
            .await
            .expect("an answer");
        assert_eq!(counted.fetches(), 3);
        tokio::time::advance(LIFETIME - SHORT_LIFETIME - FETCH_TIME * 4).await;
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 3);
        tokio::time::advance(FETCH_TIME * 2).await;
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_is_not_kept_and_a_missing_answer_is() {
        let answers = Answers::new(ROOM_FOR_TWO);
        let failed = answers
            .get_or_fetch(PATH, LIFETIME, async {
                Err::<(Option<Value>, u64), _>("refused")
            })
            .await;
        assert_eq!(failed, Err("refused"));
        let missing = answers
            .get_or_fetch(PATH, LIFETIME, async { Ok::<_, &str>((None, 0)) })
            .await;
        assert_eq!(missing, Ok(Arc::new(None)));
        let kept = answers
            .get_or_fetch(PATH, LIFETIME, async {
                Err::<(Option<Value>, u64), _>("not asked again")
            })
            .await;
        assert_eq!(kept, Ok(Arc::new(None)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_oldest_answers_go_when_the_answers_are_too_large() {
        let counted = Counted::new(ROOM_FOR_TWO);
        for path in ["/animes/1", "/animes/2", "/animes/3"] {
            counted.get(path).await.expect("an answer");
        }
        counted.get("/animes/4").await.expect("an answer");
        assert_eq!(counted.fetches(), 4);
        counted.get("/animes/3").await.expect("an answer");
        assert_eq!(counted.fetches(), 4);
        counted.get("/animes/1").await.expect("an answer");
        assert_eq!(counted.fetches(), 5);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_larger_than_all_room_is_not_kept() {
        let counted = Counted::new(ROOM_FOR_TWO);
        counted.get("/animes/1").await.expect("an answer");
        counted
            .get_sized(PATH, LIFETIME, ROOM_FOR_TWO + 1)
            .await
            .expect("an answer");
        assert!(!counted.answers.cells().contains_key(PATH));
        counted.get("/animes/1").await.expect("an answer");
        counted
            .get_sized(PATH, LIFETIME, ROOM_FOR_TWO + 1)
            .await
            .expect("an answer");
        assert_eq!(counted.fetches(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_lookup_leaves_its_request_to_a_lookup_that_still_waits() {
        let counted = Counted::new(ROOM_FOR_TWO);
        let started = Instant::now();
        let (cancelled, waited) = tokio::join!(
            tokio::time::timeout(FETCH_TIME / 2, counted.get(PATH)),
            counted.get(PATH)
        );
        assert!(cancelled.is_err());
        waited.expect("an answer");
        assert_eq!(Instant::now() - started, FETCH_TIME);
        assert_eq!(counted.fetches(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lookup_after_a_stopped_one_asks_again() {
        let counted = Counted::new(ROOM_FOR_TWO);
        assert!(
            tokio::time::timeout(FETCH_TIME / 2, counted.get(PATH))
                .await
                .is_err()
        );
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 2);
        assert_eq!(counted.finished(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lookup_that_nobody_waits_for_stops() {
        let counted = Counted::new(ROOM_FOR_TWO);
        assert!(
            tokio::time::timeout(FETCH_TIME / 2, counted.get(PATH))
                .await
                .is_err()
        );
        tokio::time::sleep(FETCH_TIME * 2).await;
        assert_eq!(counted.fetches(), 1);
        assert_eq!(counted.finished(), 0);
    }
}
