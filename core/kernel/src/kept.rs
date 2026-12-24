//! The last values of what the host's components read of the database, so that none of them waits for
//! it to act.
//!
//! A read of the newest event of each key is answered from the host's disk where the database does not
//! answer: with the newest that the host has read, and the position that they are as of. The reader goes
//! on from there once the database answers again, and misses no event.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use parking_lot::Mutex;
use schema::Result;
use schema::database::{Next, Page, Position, Start};
use tokio::time::{sleep, timeout};

use crate::Message;

/// How long the database has to answer before the host does.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long after the database refused to answer it is asked again.
const AGAIN: Duration = Duration::from_secs(1);

/// The most bytes that are kept of one topic, or of one key.
const LARGEST: usize = 1 << 20;

/// What was read, by a hash of the topic and the key, each in a file of `directory` of that name.
#[derive(Debug)]
pub(crate) struct Kept {
    directory: PathBuf,
    pages: Mutex<BTreeMap<String, Page>>,
}

/// Returns `kept` with what `page`, read after `position`, adds to it: the newest event of each key, but for
/// the keys that are removed. Returns `None` where it adds nothing, or where events between the two are
/// missing.
fn folded(kept: &Page, position: Position, page: &Page) -> Option<Page> {
    if position > kept.next || page.next <= kept.next {
        return None;
    }
    let events = kept.events.iter().chain(&page.events);
    let newest: BTreeMap<_, _> = events.map(|event| (&event.key, event)).collect();
    let mut events: Vec<_> = newest.into_values().cloned().collect();
    events.retain(|event| event.value.is_some());
    events.sort_by_key(|event| event.position);
    Some(Page {
        events,
        next: page.next,
        last: kept.last || page.last,
    })
}

impl Kept {
    pub(crate) fn new(directory: PathBuf) -> Kept {
        Kept {
            directory,
            pages: Mutex::default(),
        }
    }

    /// Returns what the database answers to `next`, which `ask` sends it, or for the newest events what
    /// the host has, once the database has not answered for [`PATIENCE`].
    pub(crate) async fn next<A: Future<Output = Result<Message>>>(
        &self,
        next: Next,
        ask: impl Fn() -> A,
    ) -> Result<Message> {
        let name = schema::encode(&(&next.topic, &next.key));
        let name = blake3::hash(&name).to_hex().to_string();
        match next.start {
            Start::All => ask().await,
            Start::After(position) => {
                let answer = ask().await?;
                self.follow(name, position, &schema::decode(&answer.value)?);
                Ok(answer)
            }
            Start::Newest => {
                let kept = self.read(&name);
                let answered = async {
                    loop {
                        match ask().await {
                            Err(error) if kept.is_some() && error.is_transient() => {
                                sleep(AGAIN).await;
                            }
                            answer => return answer,
                        }
                    }
                };
                let patience = kept.as_ref().map_or(Duration::MAX, |_| PATIENCE);
                let Ok(answer) = timeout(patience, answered).await else {
                    // Another reader may have brought a newer page meanwhile.
                    let kept = self.read(&name).or(kept);
                    return Ok(Message::from(schema::encode(&kept.expect("it was there"))));
                };
                let answer = answer?;
                self.keep(name, schema::decode(&answer.value)?);
                Ok(answer)
            }
        }
    }

    /// Folds `page`, which was read after `position`, into what is kept.
    fn follow(&self, name: String, position: Position, page: &Page) {
        let kept = self.pages.lock().get(&name).cloned();
        let Some(kept) = kept.and_then(|kept| folded(&kept, position, page)) else {
            return;
        };
        if page.events.is_empty() {
            // The disk has the same events, as of an older position.
            self.pages.lock().insert(name, kept);
        } else {
            self.keep(name, kept);
        }
    }

    /// Keeps `page`, unless it is too large.
    fn keep(&self, name: String, page: Page) {
        let bytes = schema::encode(&page);
        let path = self.directory.join(&name);
        let kept = if bytes.len() > LARGEST {
            self.pages.lock().remove(&name);
            std::fs::remove_file(path)
        } else {
            self.pages.lock().insert(name, page);
            let made = std::fs::create_dir_all(&self.directory);
            made.and_then(|()| crate::blocking(|| crate::inner::save(&path, &bytes)))
        };
        match kept {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("what was read of the database is not kept: {error}");
            }
            _ => {}
        }
    }

    /// Returns what is kept as `name`, from the disk the first time.
    fn read(&self, name: &str) -> Option<Page> {
        if let Some(kept) = self.pages.lock().get(name) {
            return Some(kept.clone());
        }
        let kept = std::fs::read(self.directory.join(name)).ok()?;
        let kept: Page = schema::decode(&kept).ok()?;
        self.pages.lock().insert(name.to_owned(), kept.clone());
        Some(kept)
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use proptest::prelude::*;
    use schema::Error;
    use schema::database::Record;

    use super::*;

    fn event(position: u64, key: u8, value: Option<u8>) -> Record {
        Record {
            position: position.into(),
            key: Some(key.to_string()),
            value: value.map(|value| vec![value]),
            file: None,
            by: schema::test::user(),
            time: 0,
            cause: None,
        }
    }

    fn page(events: &[Record], next: usize) -> Page {
        Page {
            events: events.to_vec(),
            next: Position::from(next as u64),
            last: true,
        }
    }

    fn asks(start: Start) -> Next {
        Next {
            topic: "test.notes.v1".to_owned(),
            key: None,
            start,
        }
    }

    proptest! {
        #[test]
        fn what_is_kept_is_the_newest_event_of_each_key_whatever_pages_are_read(
            events in proptest::collection::vec((0..4_u8, any::<Option<u8>>()), 0..20),
            reads in proptest::collection::vec((0..24_usize, 0..6_usize), 0..12),
        ) {
            let events = (1..).zip(events).map(|(position, (key, value))| event(position, key, value));
            let events: Vec<Record> = events.collect();
            let (mut kept, mut until) = (page(&[], 0), 0);
            for (after, size) in reads {
                let after = after.min(events.len());
                let end = (after + size).min(events.len());
                let read = page(&events[after..end], end);
                if let Some(folded) = folded(&kept, Position::from(after as u64), &read) {
                    (kept, until) = (folded, end);
                }
            }
            let is_newest = |event: &&Record| {
                let mut later = events[..until].iter().filter(|later| later.position > event.position);
                event.value.is_some() && !later.any(|later| later.key == event.key)
            };
            let newest: Vec<Record> = events[..until].iter().filter(is_newest).cloned().collect();
            prop_assert_eq!(kept, page(&newest, until));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_answers_with_the_last_that_it_read_where_the_database_does_not() {
        let directory = tempfile::tempdir().expect("a directory");
        let kept = Kept::new(directory.path().join("read"));
        let away = || std::future::ready(Err(Error::Retry("the database is away".to_owned())));
        let refused = kept.next(asks(Start::Newest), away).await;
        assert_matches!(refused, Err(Error::Retry(_)), "nothing was read");

        let [first, second] = [event(1, 0, Some(0)), event(3, 1, Some(1))];
        let read = [
            (Start::Newest, page(std::slice::from_ref(&first), 2)),
            (
                Start::After(Position::from(2)),
                page(std::slice::from_ref(&second), 3),
            ),
        ];
        for (start, page) in read {
            let answer = || std::future::ready(Ok(Message::from(schema::encode(&page))));
            let answer = kept.next(asks(start), answer).await.expect("answered");
            assert_eq!(schema::decode::<Page>(&answer.value).expect("a page"), page);
        }
        // Another process of the host has what this one read.
        let kept = Kept::new(directory.path().join("read"));
        let answer = kept.next(asks(Start::Newest), away).await;
        let answer = answer.expect("answered").value;
        let both = page(&[first, second], 3);
        assert_eq!(schema::decode::<Page>(&answer).expect("a page"), both);
        let silent = kept.next(asks(Start::Newest), std::future::pending).await;
        assert_matches!(silent, Ok(_));
        for start in [Start::All, Start::After(Position::from(3))] {
            let refused = kept.next(asks(start), away).await;
            assert_matches!(refused, Err(Error::Retry(_)), "{start:?}");
        }
    }
}
