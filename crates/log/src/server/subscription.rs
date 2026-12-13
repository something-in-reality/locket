//! A subscription as the leader serves it: the pages of one topic, read from the store.
//!
//! A subscription is admitted where its author reads the topic and this store leads, once a
//! quorum confirms that it does. It is then read in batches. A batch is the events of one
//! [`Cut`] from where the batch before ended, a page at a time, and ends with the bookmark of the
//! cut's end. The first batch of a subscription from [`Start::Newest`] is each key's newest
//! event, by the topic's index of keys; every other batch is a range of the topic, less, from
//! [`Start::Newest`], each event a newer one of its key in the cut replaces. Between batches it
//! waits for an append to its topic.
//!
//! Each page is read only once it is asked for, so a subscriber that stops reading holds one
//! page and one snapshot of the store. The subscription ends, with the failure as its last
//! page, once its author no longer reads the topic or this store no longer leads.

use std::sync::Arc;

use futures::stream::{self, BoxStream};
use futures::{SinkExt as _, StreamExt as _};
use openraft::ServerState;
use openraft::async_runtime::watch::WatchReceiver as _;
use schema::Principal;
use schema::declaration::Mode;
use schema::log::{Item, Offset, Start};
use tokio::sync::watch;

use super::Inner;
use crate::consensus::encode;
use crate::error::Failure;
use crate::machine::{Cursor, Cut, MAX_KEY, blocking};
use crate::wire::{Hosts, Page, Reader, Subscribe, Writer};

/// The pages of a subscription admitted, each read as it is asked for; the last is the failure
/// that ends it.
pub(crate) type Pages = BoxStream<'static, Page>;

impl Inner {
    /// Admits the subscription `asked`, which `from` sent, and returns its pages.
    ///
    /// # Errors
    ///
    /// [`Failure::Rejected`] where `from` may not ask as its author, or its key is too long;
    /// [`Failure::PermissionDenied`] where its author does not read the topic;
    /// [`Failure::Leaderless`] where this store does not lead.
    pub(crate) async fn subscribe(
        self: &Arc<Self>,
        from: &Principal,
        asked: Subscribe,
    ) -> Result<Pages, Failure> {
        if !super::vouches(from, &asked.author) {
            let refused = format!("permission denied: {from} cannot act as {}", asked.author);
            return Err(Failure::Rejected(refused));
        }
        let length = asked.key.as_ref().map_or(0, String::len);
        if length > MAX_KEY {
            let refused = format!("key of {length} bytes exceeds {MAX_KEY}");
            return Err(Failure::Rejected(refused));
        }
        self.granted(&asked.author, &asked.topic, Mode::Read)?;
        if self.leader().await.as_ref() != Some(&self.member) {
            return Err(self.not_leading());
        }
        self.linearize().await?;
        let reading = Reading {
            appended: self.machine.follow(&asked.topic),
            hosts: self.hosts.clone(),
            from: asked.from,
            inner: self.clone(),
            asked,
            batch: None,
            first: true,
        };
        let pages = stream::unfold(Some(reading), |reading| async move {
            let mut reading = reading?;
            match reading.page().await {
                Ok(page) => Some((Ok(page), Some(reading))),
                Err(failure) => Some((Err(failure), None)),
            }
        });
        Ok(pages.boxed())
    }

    /// Serves the subscription `asked`, which `from` sent, on its stream: writes its admission
    /// to `answers`, then each page as the peer takes it, until the subscription ends or the
    /// peer ends `requests`, its half.
    pub(super) async fn stream(
        self: &Arc<Self>,
        from: &Principal,
        asked: Subscribe,
        mut answers: Writer,
        mut requests: Reader,
    ) {
        let (admitted, mut pages) = match self.subscribe(from, asked).await {
            Ok(pages) => (Ok(Vec::new()), pages),
            Err(failure) => (Err(failure), stream::empty().boxed()),
        };
        let mut page = Some(admitted);
        while let Some(read) = page {
            if answers.send(encode(&read).as_slice()).await.is_err() {
                return;
            }
            page = tokio::select! {
                biased;
                _ = requests.next() => None,
                page = pages.next() => page,
            };
        }
    }
}

/// A subscription being read.
struct Reading {
    inner: Arc<Inner>,
    asked: Subscribe,
    /// The offset the next batch begins at.
    from: Offset,
    /// The batch being read: its cut, and where its next page begins.
    batch: Option<(Cut, Cursor)>,
    /// Whether no batch is read yet.
    first: bool,
    /// The topic's end, which changes as an apply appends to it.
    appended: watch::Receiver<Offset>,
    /// The declaration that grants the author the topic, as it changes.
    hosts: Hosts,
}

impl Reading {
    /// Returns the next page: the next of the batch being read, or the first of the next batch
    /// once the topic has changed.
    async fn page(&mut self) -> Page {
        loop {
            self.admitted()?;
            let (cut, cursor) = match self.batch.take() {
                Some(batch) => batch,
                None => self.next().await?,
            };
            let (key, newest) = (self.asked.key.as_deref(), self.asked.start == Start::Newest);
            let (events, next) = blocking(|| cut.page(cursor, key, newest)).await?;
            let mut items: Vec<Item> = events.into_iter().map(Item::Event).collect();
            match next {
                Some(cursor) => self.batch = Some((cut, cursor)),
                None if items.is_empty() && cut.end == self.from && !self.first => continue,
                None => {
                    items.push(Item::Bookmark(cut.end));
                    (self.from, self.first) = (cut.end, false);
                }
            }
            if !items.is_empty() {
                return Ok(items);
            }
        }
    }

    /// Returns the next batch: at once where none is read yet, and otherwise once an apply
    /// appends to the topic, while the subscription stays admitted.
    async fn next(&mut self) -> Result<(Cut, Cursor), Failure> {
        let mut state = self.inner.raft.server_metrics();
        while !self.first {
            tokio::select! {
                changed = self.appended.changed() => match changed {
                    Ok(()) => break,
                    Err(_) => return Err(Failure::Unavailable(String::from("store closed"))),
                },
                () = self.hosts.changed() => {}
                changed = state.changed() => if changed.is_err() {
                    return Err(self.inner.not_leading());
                },
            }
            self.admitted()?;
        }
        let (asked, from) = (&self.asked, self.from);
        let indexed = self.first && asked.start == Start::Newest;
        let batch = blocking(|| {
            let cut = self.inner.machine.cut(&asked.topic)?;
            let cursor = if indexed {
                cut.newest(asked.key.as_deref(), from)?
            } else {
                Cursor::From(from)
            };
            Ok((cut, cursor))
        });
        Ok(batch.await?)
    }

    /// Returns whether the subscription stays admitted: this store leads, and the author reads
    /// the topic by the declaration as it stands.
    fn admitted(&self) -> Result<(), Failure> {
        let state = self.inner.raft.server_metrics();
        if state.borrow_watched().state != ServerState::Leader {
            return Err(self.inner.not_leading());
        }
        self.inner
            .granted(&self.asked.author, &self.asked.topic, Mode::Read)
    }
}
