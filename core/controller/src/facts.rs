//! What a controller reads of others in the locket's log.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::pin::Pin;
use std::time::Duration;

use futures::future::select_all;
use locket::schema::database::{Pages, Position, Start};
use locket::schema::{Event, Result, TopicName};
use locket::{Database, Topic, sleep};

/// The wait before the log is followed again after the database refused.
const AGAIN: Duration = Duration::from_secs(10);

/// The newest events of others, such as the addresses of a host. A controller that has read one in
/// [`wanted`](crate::Controller::wanted) is asked again what it wants once there is a newer one.
#[derive(Debug, Default)]
pub struct Facts {
    /// The position of each event that was read, by its topic and its key.
    read: RefCell<BTreeMap<(TopicName, String), Option<Position>>>,
}

impl Facts {
    /// Returns the newest event of `key`, if there is one.
    pub async fn get<E: Event<Key: std::fmt::Display>>(&self, key: &E::Key) -> Result<Option<E>> {
        let newest = Topic::<E>::new().get(key).await?;
        let position = newest.as_ref().map(|newest| newest.position);
        let read = (E::TOPIC, key.to_string());
        self.read.borrow_mut().insert(read, position);
        Ok(newest.and_then(|newest| newest.value))
    }

    /// Waits until an event that was read is not the newest of its key, and returns the position of the
    /// one that is, which counts as read from then on, so that nobody is told twice of one that is not read
    /// again. It may be dropped and called again at any time.
    pub(crate) async fn changed(&self) -> Position {
        let read = self.read.borrow().clone();
        let read = read.into_iter().map(|(of, position)| {
            let followed: Pin<Box<dyn Future<Output = _>>> = Box::pin(async move {
                let newest = follow(of.0.clone(), of.1.clone(), position).await;
                (of, newest)
            });
            followed
        });
        let read: Vec<_> = read.collect();
        if read.is_empty() {
            return std::future::pending().await;
        }
        let ((of, newest), ..) = select_all(read).await;
        self.read.borrow_mut().insert(of, Some(newest));
        newest
    }
}

/// Waits until the newest event of `key` is not the one at `position`, and returns where it is.
async fn follow(topic: TopicName, key: String, position: Option<Position>) -> Position {
    let mut pages = Pages::new(Database, topic, Some(key), Start::Newest);
    loop {
        match pages.next().await {
            Ok(page) => {
                let newest = page.events.last().map(|event| event.position);
                if let Some(newest) = newest.filter(|newest| Some(*newest) != position) {
                    return newest;
                }
            }
            Err(error) => {
                eprintln!("failed to follow the log: {error}");
                pages.begin(Start::Newest);
                sleep(AGAIN).await;
            }
        }
    }
}
