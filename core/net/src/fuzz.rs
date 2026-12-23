//! The readers of what a peer sends on a connection, and the table of the streams that arrive on
//! it, as the fuzz target `streams` runs them. Only cargo-fuzz sets `cfg(fuzzing)`.

use std::io;
use std::sync::{Arc, LazyLock};

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use iroh::endpoint::{Dir, Side, StreamId};
use schema::wire::{MessageHead, StreamName};
use tokio::runtime::Runtime;
use tokio::sync::{Semaphore, oneshot};
use tokio_util::codec::{FramedRead, FramedWrite};

use crate::frame::codec;
use crate::iroh::{Heads, Slots, WINDOW, charge, chunks, name, write_stream};

/// The bytes of a connection's window that each stream a head declares keeps until it arrives.
pub const SLOT: usize = crate::iroh::SLOT as usize;

/// Its clock bounds the time a head takes to arrive.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build();
    runtime.expect("a runtime is built")
});

/// Returns the head that a connection reads from `bytes`, and the bytes of the connection's window
/// that it keeps: for its frame, and for the streams it declares. Returns `None` if the connection
/// refuses it.
pub fn head(bytes: &[u8]) -> Option<(MessageHead, usize, usize)> {
    RUNTIME.block_on(async {
        let (head, frame, declared) = Heads::default().read(bytes).await.ok()?;
        Some((head, frame.num_permits(), declared.num_permits()))
    })
}

/// Returns the name, the chunks and the end that a connection reads from `bytes`, a stream that a
/// message carries, or `None` if it has no name.
pub fn stream(bytes: &[u8]) -> Option<(StreamName, Vec<schema::Result<Bytes>>)> {
    RUNTIME.block_on(async {
        let mut frames = FramedRead::new(io::Cursor::new(bytes.to_vec()), codec());
        let name = name(&mut frames).await?;
        Some((name, chunks(frames).collect().await))
    })
}

/// Returns the bytes of the stream named `name` whose writer yields `chunks`.
pub fn written(name: StreamName, chunks: Vec<schema::Result<Bytes>>) -> Vec<u8> {
    RUNTIME.block_on(async {
        let mut frames = FramedWrite::new(Vec::new(), codec());
        let pipe = stream::iter(chunks).boxed();
        let written = write_stream(&mut frames, name, pipe).await;
        written.expect("a stream is written to memory");
        frames.into_inner()
    })
}

/// The table of the streams that arrive on a connection, each stream a number, and the connection's
/// window.
#[derive(Debug)]
pub struct Table {
    slots: Slots<u32>,
    window: Arc<Semaphore>,
}

impl Default for Table {
    fn default() -> Table {
        Table {
            slots: Slots::default(),
            window: Arc::new(Semaphore::new(WINDOW as usize)),
        }
    }
}

impl Table {
    /// Records that the message on the bidirectional stream `index` that the client opens, or the
    /// server if `client` is false, is open and its head is unread. Returns the message's id.
    pub fn open(&mut self, client: bool, index: u64) -> u64 {
        let side = if client { Side::Client } else { Side::Server };
        let id = StreamId::new(side, Dir::Bi, index);
        self.slots.open(id);
        u64::from(id)
    }

    /// Delivers the stream `stream`, named `name`, to the receiver that expects it, keeps it if its
    /// message's head is unread, and drops it otherwise.
    pub fn arrive(&mut self, name: StreamName, stream: u32) {
        self.slots.arrive(name.message, name.index, stream);
    }

    /// Records that the head of the message `id` was read and declares `count` streams, and returns
    /// a receiver of each. Returns `None` and forgets the message if the window has no room for the
    /// head, where a connection would wait or refuse it.
    pub fn read(&mut self, id: u64, count: u32) -> Option<Vec<oneshot::Receiver<u32>>> {
        let charged = charge(0, count).ok();
        let window = self.window.clone();
        let declared = charged.and_then(|charged| window.try_acquire_many_owned(charged).ok());
        let Some(declared) = declared else {
            drop(self.slots.read(id, 0, None));
            return None;
        };
        Some(self.slots.read(id, count, Some(declared)))
    }

    /// Returns the bytes of the window that the streams expected keep, and the bytes acquired from
    /// it.
    pub fn window(&self) -> (usize, usize) {
        let acquired = WINDOW as usize - self.window.available_permits();
        (self.slots.declared(), acquired)
    }

    /// Returns whether a stream of the message `id` is kept, or its head is unread.
    pub fn keeps(&self, id: u64) -> bool {
        self.slots.keeps(id)
    }
}
