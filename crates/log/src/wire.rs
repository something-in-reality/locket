//! The messages the log on one host sends to the log on a `log` host: a [`Request`], to which the
//! host responds with the postcard encoding of `Result<T, Failure>`, where `T` is the response
//! type each variant names.
//!
//! A request is one bidirectional stream of the protocol [`ALPN`](crate::ALPN) on the kernel's
//! endpoint ([`Hosts`]). Each direction is a sequence of frames, and each frame is the postcard
//! encoding of a value prefixed by its length ([`framed`]). The client writes the request as one
//! frame. The server writes its response as one frame, except for [`Request::Subscribe`]: its
//! response is one frame for its admission and then one for each [`Page`], for as long as the
//! client keeps its half open. A stream that ends without a response means the host was not
//! reached.
//!
//! [`Failure`]: crate::error::Failure

use std::io;
use std::pin::Pin;
use std::sync::Arc;

use futures::{SinkExt as _, StreamExt as _};

use openraft::raft::{AppendEntriesRequest, AppendError, AppendResult, ConflictHint, VoteRequest};
use schema::declaration::Declaration;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

use crate::consensus::{LogId, Member, SnapshotMeta, Types, Vote};
use crate::error::Failure;
use crate::event::{Offset, Put};
use schema::log::{Item, Start};
use schema::{Principal, TopicName};

/// The maximum size in bytes of a frame, whether a request, a response or a page.
const LIMIT: usize = 64 << 20;

/// The frames one side of a stream reads.
pub(crate) type Reader = FramedRead<Pin<Box<dyn AsyncRead + Send + Sync>>, LengthDelimitedCodec>;

/// The frames one side of a stream writes.
pub(crate) type Writer = FramedWrite<Pin<Box<dyn AsyncWrite + Send + Sync>>, LengthDelimitedCodec>;

/// Returns `stream` as the frames this side writes and the frames it reads, each at most
/// [`LIMIT`] bytes. Reading a longer frame returns [`io::ErrorKind::InvalidData`].
pub(crate) fn framed(stream: net::BiStream) -> (Writer, Reader) {
    let codec = || {
        LengthDelimitedCodec::builder()
            .max_frame_length(LIMIT)
            .new_codec()
    };
    let net::BiStream { send, recv } = stream;
    (
        FramedWrite::new(send, codec()),
        FramedRead::new(recv, codec()),
    )
}

/// A message on a subscription's stream after its admission: the items read since the last
/// page, in order, or the failure that ends the subscription.
pub(crate) type Page = Result<Vec<Item>, Failure>;

/// A subscription request from a client to a `log` host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Subscribe {
    /// The subscriber, as the kernel identifies them.
    pub(crate) author: Principal,
    /// The topic.
    pub(crate) topic: TopicName,
    /// The only key whose events are yielded, or `None` for every key.
    pub(crate) key: Option<String>,
    /// The events the subscription begins with.
    pub(crate) start: Start,
    /// The lowest offset of any yielded event: zero, or the offset at which an interrupted
    /// subscription resumes.
    pub(crate) from: Offset,
}

/// A request to the log on a `log` host.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    /// A Raft RPC from another `log` host to the store `to`; no other store responds to it.
    Raft {
        /// The store the RPC is addressed to.
        to: Member,
        /// The RPC.
        rpc: Box<Rpc>,
    },
    /// Responded to with the host's store as an [`Identity`].
    Identify,
    /// A batch to append, from any kernel, on behalf of `author`, whom the sending kernel
    /// vouches for. Responded to with a `Result<Offset, Conflict>`, the offset of its first event.
    Append {
        /// The author of the append, as the kernel identifies them.
        author: Principal,
        /// The batch.
        puts: Vec<Put>,
    },
    /// A batch that a `log` host that is not the leader forwards to the leader, as `author`
    /// requested it. Responded to in the same way as [`Request::Append`].
    Forward {
        /// The author of the append, as the kernel identifies them.
        author: Principal,
        /// The batch.
        puts: Vec<Put>,
    },
    /// A subscription, from any kernel, whose author the sending kernel vouches for. Responded
    /// to with a [`Page`] of no items once it is admitted, then with each page read.
    Subscribe(Subscribe),
}

/// A store's response to [`Request::Identify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Identity {
    /// The store's id.
    pub(crate) store: u128,
    /// Whether the store has a log, because it was initialised or a leader added it.
    pub(crate) logged: bool,
}

/// A Raft RPC.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Rpc {
    /// Responded to with an [`AppendReply`].
    Append(AppendEntriesRequest<Types>),
    /// Responded to with a `VoteResponse`.
    Vote(VoteRequest<Types>),
    /// Responded to with a `VoteResponse`.
    PreVote(VoteRequest<Types>),
    /// Bytes of a snapshot's file, responded to with `()`.
    Chunk {
        /// The transfer the bytes belong to.
        transfer: u128,
        /// The position in the file where the bytes begin.
        offset: u64,
        /// The bytes.
        bytes: Vec<u8>,
    },
    /// The snapshot whose file was sent in the chunks of `transfer`, responded to with a
    /// `SnapshotResponse`.
    Snapshot {
        /// The leader's vote.
        vote: Vote,
        /// The metadata describing what the snapshot covers.
        meta: SnapshotMeta,
        /// The transfer of its file.
        transfer: u128,
        /// The file's length.
        length: u64,
    },
}

/// The wire form of an [`AppendResult`], since openraft leaves its encoding to the transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum AppendReply {
    /// The follower accepted the entries up to this id.
    Accepted(Option<LogId>),
    /// The follower's log does not contain the request's previous entry.
    Conflict {
        /// The previous entry's id.
        log_id: LogId,
        /// The ids of the follower's conflict hint, if it sent one.
        hint: Option<Vec<LogId>>,
    },
    /// The follower has a higher vote.
    HigherVote(Vote),
}

impl From<AppendResult<Types>> for AppendReply {
    fn from(result: AppendResult<Types>) -> Self {
        match result {
            Ok(log_id) => AppendReply::Accepted(log_id),
            Err(AppendError::Conflict { log_id, hint }) => AppendReply::Conflict {
                log_id,
                hint: hint.map(|hint| hint.log_ids),
            },
            Err(AppendError::HigherVote(vote)) => AppendReply::HigherVote(vote),
        }
    }
}

impl From<AppendReply> for AppendResult<Types> {
    fn from(reply: AppendReply) -> Self {
        match reply {
            AppendReply::Accepted(log_id) => Ok(log_id),
            AppendReply::Conflict { log_id, hint } => Err(AppendError::Conflict {
                log_id,
                hint: hint.map(ConflictHint::new),
            }),
            AppendReply::HigherVote(vote) => Err(AppendError::HigherVote(vote)),
        }
    }
}

/// The log on each other host, reached on the kernel's endpoint at the id the declaration lists
/// for the host. Clones reach the same hosts.
#[derive(Debug, Clone)]
pub(crate) struct Hosts {
    endpoint: net::Endpoint,
    declaration: watch::Receiver<Option<Arc<Declaration>>>,
}

impl Hosts {
    /// Returns the hosts listed by each declaration that `declaration` receives, reached on
    /// `endpoint`.
    pub(crate) fn new(
        endpoint: net::Endpoint,
        declaration: watch::Receiver<Option<Arc<Declaration>>>,
    ) -> Hosts {
        Hosts {
            endpoint,
            declaration,
        }
    }

    /// Returns the newest declaration, if there is one.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.declaration.borrow().clone()
    }

    /// Returns the serial of the newest declaration, if there is one. This is the declaration
    /// this kernel has, against which a rejection is read.
    pub(crate) fn serial(&self) -> Option<u64> {
        let declaration = self.declaration.borrow();
        declaration.as_ref().map(|declaration| declaration.serial)
    }

    /// Returns the `log` hosts in the newest declaration's order, or none if there is no
    /// declaration.
    pub(crate) fn stores(&self) -> Vec<String> {
        let declaration = self.declaration.borrow();
        let stores = declaration.as_ref().map(|declaration| declaration.logs());
        stores
            .unwrap_or_default()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Returns the same hosts, whose [`Hosts::changed`] waits for a declaration newer than the
    /// current one.
    pub(crate) fn watching(&self) -> Hosts {
        let mut hosts = self.clone();
        hosts.declaration.mark_unchanged();
        hosts
    }

    /// Returns once the current declaration changes; never returns if it can no longer change.
    pub(crate) async fn changed(&mut self) {
        if self.declaration.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Sends `request` to the log on `host` and returns its response.
    ///
    /// # Errors
    ///
    /// The errors of [`Hosts::open`], and [`io::ErrorKind::UnexpectedEof`] if the stream ends
    /// without a response.
    pub(crate) async fn send(&self, host: &str, request: &[u8]) -> io::Result<Vec<u8>> {
        let (_requests, mut answers) = self.open(host, request).await?;
        let unanswered = || io::Error::new(io::ErrorKind::UnexpectedEof, "unanswered");
        Ok(answers.next().await.ok_or_else(unanswered)??.to_vec())
    }

    /// Opens a stream to the log on `host`, writes `request`, and returns the stream: the half
    /// the host reads, which ends the request when dropped, and the frames of the response.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::NotFound`] if the declaration does not list `host`; the endpoint's or the
    /// stream's error if the host is not reached.
    pub(crate) async fn open(&self, host: &str, request: &[u8]) -> io::Result<(Writer, Reader)> {
        let id = self
            .declaration
            .borrow()
            .as_ref()
            .and_then(|declaration| declaration.hosts.get(host).map(|listed| listed.id));
        let id = id.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no host `{host}` is declared"),
            )
        })?;
        let opened = self.endpoint.open(id.into(), crate::ALPN).await;
        let (mut requests, answers) = framed(opened.map_err(io::Error::other)?);
        requests.send(request).await?;
        Ok((requests, answers))
    }
}
