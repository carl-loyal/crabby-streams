use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use crabby_egress::Priority;
use tokio::sync::watch;

use crate::Error;
use crate::upstream::Pieces;

fn rank(priority: Priority) -> u8 {
    match priority {
        Priority::Spare => 0,
        Priority::Background => 1,
        Priority::Playback => 2,
    }
}

#[derive(Default)]
struct Received {
    pieces: Vec<Bytes>,
    ended: bool,
}

pub(crate) struct Shared {
    end: u64,
    priority: Priority,
    received: Mutex<Received>,
    changed: watch::Sender<()>,
}

impl Shared {
    fn received(&self) -> MutexGuard<'_, Received> {
        self.received.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, data: &Bytes) {
        {
            let mut received = self.received();
            if received.ended {
                return;
            }
            received.pieces.push(data.clone());
        }
        self.changed.send_modify(|()| {});
    }

    fn end(&self) {
        self.received().ended = true;
        self.changed.send_modify(|()| {});
    }

    fn may_lead(&self, end: u64, priority: Priority) -> bool {
        let received = self.received();
        self.end >= end
            && !received.ended
            && (rank(self.priority) >= rank(priority)
                || (self.priority == Priority::Background && !received.pieces.is_empty()))
    }

    pub(crate) async fn follow(&self, start: u64, end: u64, pieces: &Pieces) -> Result<u64, Error> {
        let mut changed = self.changed.subscribe();
        let mut at = start;
        let mut seen = 0;
        loop {
            let ended = {
                let received = self.received();
                for piece in &received.pieces[seen..] {
                    let room = usize::try_from(end.saturating_sub(at)).unwrap_or(usize::MAX);
                    if room == 0 {
                        break;
                    }
                    let piece = piece.slice(..piece.len().min(room));
                    at += piece.len() as u64;
                    pieces.send(piece).map_err(|_| Error::Stopped)?;
                }
                seen = received.pieces.len();
                received.ended
            };
            if at >= end || ended || changed.changed().await.is_err() {
                return Ok(at);
            }
        }
    }
}

pub(crate) enum Part {
    Follow(Arc<Shared>),
    Own(Owner),
}

#[derive(Default, Debug)]
pub(crate) struct Inflight(Mutex<HashMap<u64, Arc<Shared>>>);

impl std::fmt::Debug for Shared {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Shared")
            .field("end", &self.end)
            .field("priority", &self.priority)
            .finish_non_exhaustive()
    }
}

impl Inflight {
    fn parts(&self) -> MutexGuard<'_, HashMap<u64, Arc<Shared>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn part(self: &Arc<Self>, start: u64, end: u64, priority: Priority) -> Part {
        let mut parts = self.parts();
        let takes_the_start = match parts.get(&start) {
            Some(shared) if shared.may_lead(end, priority) => {
                return Part::Follow(Arc::clone(shared));
            }
            Some(shared) => rank(priority) >= rank(shared.priority) || shared.received().ended,
            None => true,
        };
        let shared = Arc::new(Shared {
            end,
            priority,
            received: Mutex::new(Received::default()),
            changed: watch::Sender::new(()),
        });
        if takes_the_start {
            parts.insert(start, Arc::clone(&shared));
        }
        Part::Own(Owner {
            inflight: Arc::clone(self),
            start,
            shared,
        })
    }
}

pub(crate) struct Owner {
    inflight: Arc<Inflight>,
    start: u64,
    shared: Arc<Shared>,
}

impl Owner {
    pub(crate) fn publish(&self, data: &Bytes) {
        self.shared.publish(data);
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.shared.end();
        let mut parts = self.inflight.parts();
        if parts
            .get(&self.start)
            .is_some_and(|shared| Arc::ptr_eq(shared, &self.shared))
        {
            parts.remove(&self.start);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::mpsc;

    use super::*;

    const START: u64 = 1000;
    const END: u64 = 1300;
    const PIECE: usize = 100;
    const WAIT: Duration = Duration::from_millis(50);

    fn piece(value: u8) -> Bytes {
        Bytes::from(vec![value; PIECE])
    }

    fn owned(part: Part) -> Owner {
        match part {
            Part::Own(owner) => owner,
            Part::Follow(_) => panic!("the part was not owned"),
        }
    }

    fn followed(part: Part) -> Arc<Shared> {
        match part {
            Part::Follow(shared) => shared,
            Part::Own(_) => panic!("the part was not followed"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_read_of_the_same_part_follows_the_first() {
        let inflight = Arc::new(Inflight::default());
        let owner = owned(inflight.part(START, END, Priority::Background));
        owner.publish(&piece(1));
        let shared = followed(inflight.part(START, END, Priority::Playback));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let following =
            tokio::spawn(async move { shared.follow(START, END, &Pieces::new(sender)).await });
        tokio::time::sleep(WAIT).await;
        owner.publish(&piece(2));
        owner.publish(&piece(3));
        assert_eq!(following.await.expect("the task").expect("a follow"), END);
        let mut got = Vec::new();
        while let Ok(data) = receiver.try_recv() {
            got.push(data);
        }
        assert_eq!(got, vec![piece(1), piece(2), piece(3)]);
        drop(owner);
        assert!(matches!(
            inflight.part(START, END, Priority::Playback),
            Part::Own(_)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn playback_follows_a_background_read_only_once_it_has_data_and_never_a_spare_read() {
        let inflight = Arc::new(Inflight::default());
        let background = owned(inflight.part(START, END, Priority::Background));
        assert!(matches!(
            inflight.part(START, END, Priority::Spare),
            Part::Follow(_)
        ));
        background.publish(&piece(1));
        assert!(matches!(
            inflight.part(START, END, Priority::Playback),
            Part::Follow(_)
        ));
        drop(background);
        let spare = owned(inflight.part(START, END, Priority::Spare));
        spare.publish(&piece(1));
        let playback = owned(inflight.part(START, END, Priority::Playback));
        assert!(matches!(
            inflight.part(START, END, Priority::Playback),
            Part::Follow(_)
        ));
        drop(playback);
        assert!(matches!(
            inflight.part(START, END, Priority::Playback),
            Part::Own(_)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_replaced_owner_leaves_the_new_owner_in_place() {
        let inflight = Arc::new(Inflight::default());
        let background = owned(inflight.part(START, END, Priority::Background));
        let playback = owned(inflight.part(START, END, Priority::Playback));
        drop(background);
        let follower = followed(inflight.part(START, END, Priority::Playback));
        playback.publish(&piece(1));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        drop(playback);
        assert_eq!(
            follower
                .follow(START, END, &Pieces::new(sender))
                .await
                .expect("a follow"),
            START + PIECE as u64
        );
        assert_eq!(receiver.try_recv().expect("a piece"), piece(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lower_read_that_cannot_follow_leaves_the_higher_owner_in_place() {
        let inflight = Arc::new(Inflight::default());
        let _playback = owned(inflight.part(START, END, Priority::Playback));
        let spare = owned(inflight.part(START, END + 1, Priority::Spare));
        assert!(matches!(
            inflight.part(START, END, Priority::Playback),
            Part::Follow(_)
        ));
        drop(spare);
        assert!(matches!(
            inflight.part(START, END, Priority::Playback),
            Part::Follow(_)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_follows_only_a_part_that_covers_it() {
        let inflight = Arc::new(Inflight::default());
        let _owner = owned(inflight.part(START, END, Priority::Playback));
        assert!(matches!(
            inflight.part(START, END - 1, Priority::Playback),
            Part::Follow(_)
        ));
        let _longer = owned(inflight.part(START, END + 1, Priority::Playback));
        assert!(matches!(
            inflight.part(START, END + 1, Priority::Playback),
            Part::Follow(_)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_follower_stops_where_an_ended_part_stopped() {
        let inflight = Arc::new(Inflight::default());
        let owner = owned(inflight.part(START, END, Priority::Playback));
        owner.publish(&piece(1));
        let shared = followed(inflight.part(START, END, Priority::Playback));
        let (sender, _receiver) = mpsc::unbounded_channel();
        let following =
            tokio::spawn(async move { shared.follow(START, END, &Pieces::new(sender)).await });
        tokio::time::sleep(WAIT).await;
        drop(owner);
        assert_eq!(
            following.await.expect("the task").expect("a follow"),
            START + PIECE as u64
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_shorter_follower_takes_only_its_own_bytes() {
        let inflight = Arc::new(Inflight::default());
        let owner = owned(inflight.part(START, END, Priority::Playback));
        owner.publish(&piece(1));
        owner.publish(&piece(2));
        let shared = followed(inflight.part(START, START + 150, Priority::Playback));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        assert_eq!(
            shared
                .follow(START, START + 150, &Pieces::new(sender))
                .await
                .expect("a follow"),
            START + 150
        );
        assert_eq!(receiver.try_recv().expect("a piece"), piece(1));
        assert_eq!(receiver.try_recv().expect("a piece"), piece(2).slice(..50));
    }
}
