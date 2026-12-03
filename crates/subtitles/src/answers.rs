use std::collections::HashMap;
use std::panic::resume_unwind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::OnceCell;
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

type Cell = Arc<OnceCell<Known>>;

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
            && cell.get().is_none_or(|known| known.is_fresh(now))
        {
            return Arc::clone(cell);
        }
        cells.retain(|_, cell| {
            cell.get()
                .map_or(Arc::strong_count(cell) > 1, |known| known.is_fresh(now))
        });
        let mut bytes: u64 = cells
            .values()
            .filter_map(|cell| cell.get())
            .map(|known| known.bytes)
            .sum();
        while bytes > self.most_bytes {
            let Some((oldest, freed)) = cells
                .iter()
                .filter_map(|(path, cell)| cell.get().map(|known| (path, known)))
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
        if let Some(known) = cell.get() {
            return Ok(Arc::clone(&known.answer));
        }
        let finished = tokio::spawn(async move {
            cell.get_or_try_init(|| async {
                let (answer, bytes) = fetch.await?;
                Ok(Known {
                    at: Instant::now(),
                    lifetime,
                    answer: Arc::new(answer),
                    bytes,
                })
            })
            .await
            .map(|known| Arc::clone(&known.answer))
        })
        .await;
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
    }

    impl Counted {
        fn new(most_bytes: u64) -> Self {
            Self {
                answers: Answers::new(most_bytes),
                fetches: Arc::new(AtomicUsize::new(0)),
            }
        }

        async fn get_for(&self, path: &str, lifetime: Duration) -> Result<Answer, ()> {
            let fetches = Arc::clone(&self.fetches);
            let owned = path.to_owned();
            let fetch = async move {
                fetches.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(FETCH_TIME).await;
                Ok((Some(json!({ "path": owned })), ANSWER_BYTES))
            };
            self.answers.get_or_fetch(path, lifetime, fetch).await
        }

        async fn get(&self, path: &str) -> Result<Answer, ()> {
            self.get_for(path, LIFETIME).await
        }

        fn fetches(&self) -> usize {
            self.fetches.load(Ordering::SeqCst)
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
    async fn a_cancelled_lookup_still_finishes_its_request_for_the_others() {
        let counted = Counted::new(ROOM_FOR_TWO);
        let started = Instant::now();
        assert!(
            tokio::time::timeout(FETCH_TIME / 2, counted.get(PATH))
                .await
                .is_err()
        );
        counted.get(PATH).await.expect("an answer");
        assert_eq!(Instant::now() - started, FETCH_TIME);
        assert_eq!(counted.fetches(), 1);
    }
}
