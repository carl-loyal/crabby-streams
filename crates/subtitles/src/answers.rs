use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::time::Instant;

pub(crate) type Answer = Arc<Option<Value>>;

struct Known {
    at: Instant,
    answer: Answer,
    bytes: u64,
}

type Cell = Arc<OnceCell<Known>>;

pub(crate) struct Answers {
    lifetime: Duration,
    most_bytes: u64,
    cells: Mutex<HashMap<String, Cell>>,
}

impl Answers {
    pub(crate) fn new(lifetime: Duration, most_bytes: u64) -> Self {
        Self {
            lifetime,
            most_bytes,
            cells: Mutex::new(HashMap::new()),
        }
    }

    fn cells(&self) -> MutexGuard<'_, HashMap<String, Cell>> {
        self.cells.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_kept(&self, cell: &Cell, now: Instant) -> bool {
        cell.get().map_or(Arc::strong_count(cell) > 1, |known| {
            now.duration_since(known.at) < self.lifetime
        })
    }

    fn cell(&self, path: &str) -> Cell {
        let now = Instant::now();
        let mut cells = self.cells();
        if let Some(cell) = cells.get(path)
            && cell
                .get()
                .is_none_or(|known| now.duration_since(known.at) < self.lifetime)
        {
            return Arc::clone(cell);
        }
        cells.retain(|_, cell| self.is_kept(cell, now));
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

    pub(crate) async fn get_or_fetch<F, Fetch, E>(&self, path: &str, fetch: F) -> Result<Answer, E>
    where
        F: FnOnce() -> Fetch,
        Fetch: Future<Output = Result<(Option<Value>, u64), E>>,
    {
        let cell = self.cell(path);
        cell.get_or_try_init(|| async {
            let (answer, bytes) = fetch().await?;
            Ok(Known {
                at: Instant::now(),
                answer: Arc::new(answer),
                bytes,
            })
        })
        .await
        .map(|known| Arc::clone(&known.answer))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    const LIFETIME: Duration = Duration::from_secs(3600);
    const ANSWER_BYTES: u64 = 100;
    const ROOM_FOR_TWO: u64 = 2 * ANSWER_BYTES;
    const FETCH_TIME: Duration = Duration::from_millis(300);
    const PATH: &str = "/torrents/7";

    struct Counted {
        answers: Answers,
        fetches: AtomicUsize,
    }

    impl Counted {
        fn new(most_bytes: u64) -> Self {
            Self {
                answers: Answers::new(LIFETIME, most_bytes),
                fetches: AtomicUsize::new(0),
            }
        }

        async fn get(&self, path: &str) -> Result<Answer, ()> {
            self.answers
                .get_or_fetch(path, || async {
                    self.fetches.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(FETCH_TIME).await;
                    Ok((Some(json!({ "path": path })), ANSWER_BYTES))
                })
                .await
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
    async fn an_answer_is_kept_for_its_lifetime_only() {
        let counted = Counted::new(ROOM_FOR_TWO);
        counted.get(PATH).await.expect("an answer");
        tokio::time::advance(LIFETIME - FETCH_TIME * 2).await;
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 1);
        tokio::time::advance(FETCH_TIME * 2).await;
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_is_not_kept() {
        let answers = Answers::new(LIFETIME, ROOM_FOR_TWO);
        let failed = answers
            .get_or_fetch(PATH, || async { Err::<(Option<Value>, u64), _>("refused") })
            .await;
        assert_eq!(failed, Err("refused"));
        let answered = answers
            .get_or_fetch(PATH, || async { Ok::<_, &str>((None, ANSWER_BYTES)) })
            .await;
        assert_eq!(answered, Ok(Arc::new(None)));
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
    async fn a_cancelled_lookup_leaves_the_request_to_the_next_one() {
        let counted = Counted::new(ROOM_FOR_TWO);
        assert!(
            tokio::time::timeout(FETCH_TIME / 2, counted.get(PATH))
                .await
                .is_err()
        );
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 2);
        counted.get(PATH).await.expect("an answer");
        assert_eq!(counted.fetches(), 2);
    }
}
