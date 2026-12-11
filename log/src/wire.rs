//! What the log on one host sends the log on a `log` host: a [`Request`], answered with the
//! postcard of `Result<T, Failure>`, where `T` is the answer each variant names.
//!
//! A request is one bidirectional stream of the protocol [`ALPN`](crate::ALPN) on the kernel's
//! endpoint ([`Hosts`]), each way a sequence of frames, each the postcard of a value after its
//! length ([`framed`]). The client writes the request as one frame. The server writes its answer
//! as one frame, but to [`Request::Subscribe`], whose answer is a frame for its admission and one
//! for each [`Page`] after, for as long as the client holds its half open. A stream that ends
//! unanswered is a host not reached.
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

/// The most bytes of a frame: a request, an answer or a page.
const LIMIT: usize = 64 << 20;

/// The frames one side of a stream reads.
pub(crate) type Reader = FramedRead<Pin<Box<dyn AsyncRead + Send + Sync>>, LengthDelimitedCodec>;

/// The frames one side of a stream writes.
pub(crate) type Writer = FramedWrite<Pin<Box<dyn AsyncWrite + Send + Sync>>, LengthDelimitedCodec>;

/// Returns `stream` as the frames this side writes and those it reads, each of at most
/// [`LIMIT`] bytes: a longer one read is [`io::ErrorKind::InvalidData`].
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

/// What a subscription's stream carries after its admission: the items read since, in order, or
/// the failure that ends it.
pub(crate) type Page = Result<Vec<Item>, Failure>;

/// A subscription, as a client asks a `log` host for it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Subscribe {
    /// Who subscribes, as the kernel names them.
    pub(crate) author: Principal,
    /// The topic.
    pub(crate) topic: TopicName,
    /// The key whose events alone are yielded, or every key.
    pub(crate) key: Option<String>,
    /// The events it begins with.
    pub(crate) start: Start,
    /// The offset no event yielded is before: zero, or where a subscription cut short resumes.
    pub(crate) from: Offset,
}

/// A request to the log on a `log` host.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    /// A Raft RPC from another `log` host to the store `to`, which no other store answers.
    Raft {
        /// The store the RPC is for.
        to: Member,
        /// The RPC.
        rpc: Box<Rpc>,
    },
    /// Answered with the store on the host as an [`Identity`].
    Identify,
    /// An operation of the log, from any kernel, on behalf of `author`, whom the kernel that
    /// sent it vouches for.
    Log {
        /// Who asks, as the kernel names them.
        author: Principal,
        /// What they ask.
        operation: Operation,
    },
    /// An operation a `log` host that does not lead forwards to the leader, as `author` asked
    /// it; answered as [`Request::Log`] is.
    Forward {
        /// Who asks, as the kernel names them.
        author: Principal,
        /// What they ask.
        operation: Operation,
    },
    /// A subscription, from any kernel, whose author the kernel that sent it vouches for.
    /// Answered with a [`Page`] of no items once it is admitted, then each page read.
    Subscribe(Subscribe),
}

/// A store, as it answers [`Request::Identify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Identity {
    /// The store's id.
    pub(crate) store: u128,
    /// Whether the store holds a log: it was initialised, or a leader added it.
    pub(crate) logged: bool,
}

/// A Raft RPC.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Rpc {
    /// Answered with an [`AppendReply`].
    Append(AppendEntriesRequest<Types>),
    /// Answered with a `VoteResponse`.
    Vote(VoteRequest<Types>),
    /// Answered with a `VoteResponse`.
    PreVote(VoteRequest<Types>),
    /// Bytes of a snapshot's file, answered with `()`.
    Chunk {
        /// The transfer the bytes are of.
        transfer: u128,
        /// Where in the file they begin.
        offset: u64,
        /// The bytes.
        bytes: Vec<u8>,
    },
    /// The snapshot whose file the chunks of `transfer` sent, answered with a
    /// `SnapshotResponse`.
    Snapshot {
        /// The leader's vote.
        vote: Vote,
        /// What the snapshot covers.
        meta: SnapshotMeta,
        /// The transfer of its file.
        transfer: u128,
        /// The file's length.
        length: u64,
    },
}

/// An operation of the log.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Operation {
    /// Answered with a `Range<Offset>`.
    Append(Vec<Put>),
    /// Answered with a `Vec<String>`.
    Keys {
        /// The topic.
        topic: TopicName,
        /// The key the first key answered is after.
        after: Option<String>,
        /// The most keys to answer.
        limit: usize,
    },
    /// Answered with a `Vec<Record>`.
    Range {
        /// The topic.
        topic: TopicName,
        /// The offset the first event answered is at or after.
        from: Offset,
        /// The most events to answer.
        limit: usize,
    },
    /// Answered with an `Option<Record>`: the topic's first event at or after `from`, or `None`
    /// where none came within the store's wait.
    Next {
        /// The topic.
        topic: TopicName,
        /// The offset the event answered is at or after.
        from: Offset,
    },
}

/// An [`AppendResult`] on the wire: openraft leaves its encoding to the transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum AppendReply {
    /// The follower accepted the entries up to this id.
    Accepted(Option<LogId>),
    /// The follower's log does not hold the request's previous entry.
    Conflict {
        /// The previous entry's id.
        log_id: LogId,
        /// The ids of the follower's conflict hint, if it sent one.
        hint: Option<Vec<LogId>>,
    },
    /// The follower holds a higher vote.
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

/// The log on each other host: reached on the kernel's endpoint, at the id the declaration
/// lists for the host. Clones reach the same hosts.
#[derive(Debug, Clone)]
pub(crate) struct Hosts {
    endpoint: net::Endpoint,
    declaration: watch::Receiver<Option<Arc<Declaration>>>,
}

impl Hosts {
    /// Returns the hosts each declaration `declaration` holds lists, reached on `endpoint`.
    pub(crate) fn new(
        endpoint: net::Endpoint,
        declaration: watch::Receiver<Option<Arc<Declaration>>>,
    ) -> Hosts {
        Hosts {
            endpoint,
            declaration,
        }
    }

    /// Returns the newest declaration, where there is one.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.declaration.borrow().clone()
    }

    /// Returns the `log` hosts, in the newest declaration's order; none without one.
    pub(crate) fn stores(&self) -> Vec<String> {
        let declaration = self.declaration.borrow();
        let stores = declaration.as_ref().map(|declaration| declaration.logs());
        stores
            .unwrap_or_default()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Returns the same hosts, whose [`Hosts::changed`] waits for a declaration after the one
    /// held now.
    pub(crate) fn watching(&self) -> Hosts {
        let mut hosts = self.clone();
        hosts.declaration.mark_unchanged();
        hosts
    }

    /// Returns once the declaration held changes; never once none can.
    pub(crate) async fn changed(&mut self) {
        if self.declaration.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Sends `request` to the log on `host`, and returns its answer.
    ///
    /// # Errors
    ///
    /// As [`Hosts::open`], and [`io::ErrorKind::UnexpectedEof`] where the stream ends
    /// unanswered.
    pub(crate) async fn send(&self, host: &str, request: &[u8]) -> io::Result<Vec<u8>> {
        let (_requests, mut answers) = self.open(host, request).await?;
        let unanswered = || io::Error::new(io::ErrorKind::UnexpectedEof, "unanswered");
        Ok(answers.next().await.ok_or_else(unanswered)??.to_vec())
    }

    /// Opens a stream to the log on `host`, writes `request`, and returns the stream: the half
    /// the host reads, which ends the request once dropped, and the frames of its answer.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::NotFound`] where the declaration lists no such host; the endpoint's or
    /// the stream's error where the host is not reached.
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
