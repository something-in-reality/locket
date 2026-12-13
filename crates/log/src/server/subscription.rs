//! A subscription as the leader serves it: the pages of one topic, read from the store.
//!
//! A subscription is admitted if its author may read the topic and this store is the leader, once
//! a quorum confirms that it is. It is then read in batches. A batch is the events of one [`Cut`]
//! from where the previous batch ended, read a page at a time, and ends with the bookmark of the
//! cut's end. The first batch of a subscription from [`Start::Newest`] is the newest event of each
//! key, read by the topic's index of keys. Every other batch is a range of the topic; for
//! [`Start::Newest`] it omits each event that a newer event of the same key in the cut replaces.
//! Between batches the subscription waits for an append to its topic.
//!
//! Each page is read only when it is requested, so a subscriber that stops reading keeps only one
//! page and one snapshot of the store. The subscription ends, with the failure as its last page,
//! once its author may no longer read the topic or this store is no longer the leader.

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

/// The pages of an admitted subscription, each read on demand; the last is the failure that ends
/// it.
pub(crate) type Pages = BoxStream<'static, Page>;

impl Inner {
    /// Admits the subscription `asked`, which `from` sent, and returns its pages.
    ///
    /// # Errors
    ///
    /// [`Failure::Rejected`] if `from` may not act as its author, or its key is too long;
    /// [`Failure::PermissionDenied`] if its author may not read the topic;
    /// [`Failure::Leaderless`] if this store is not the leader.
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

    /// Serves the subscription `asked`, which `from` sent, on its stream. Writes its admission
    /// to `answers`, then each page as the peer reads it, until the subscription ends or the
    /// peer ends `requests`, its half of the stream.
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
    /// The batch being read: its cut, and the position where its next page begins.
    batch: Option<(Cut, Cursor)>,
    /// Whether no batch has been read yet.
    first: bool,
    /// The topic's end, which changes when an apply appends to the topic.
    appended: watch::Receiver<Offset>,
    /// The declaration that grants the author the topic, following its changes.
    hosts: Hosts,
}

impl Reading {
    /// Returns the next page: the next page of the current batch, or the first page of the next
    /// batch once the topic has changed.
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

    /// Returns the next batch: immediately if no batch has been read yet, and otherwise once an
    /// apply appends to the topic, as long as the subscription remains admitted.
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

    /// Returns whether the subscription remains admitted: this store is the leader, and the
    /// author may read the topic under the current declaration.
    fn admitted(&self) -> Result<(), Failure> {
        let state = self.inner.raft.server_metrics();
        if state.borrow_watched().state != ServerState::Leader {
            return Err(self.inner.not_leading());
        }
        self.inner
            .granted(&self.asked.author, &self.asked.topic, Mode::Read)
    }
}
