//! [`Network`], which carries Raft's RPCs between stores to each store's host over the log's
//! protocol. Every store except the addressed one rejects an RPC. A snapshot's file is sent in
//! chunks. The network reports which stores did not respond to the last RPC Raft sent them.

use std::collections::BTreeSet;
use std::os::unix::fs::FileExt;
use std::time::Duration;

use openraft::errors::{RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::{RPCOption, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendResult, SnapshotResponse, VoteRequest, VoteResponse,
};
use openraft::{EmptyNode, OptionalSend, RaftNetworkV2};
use serde::de::DeserializeOwned;
use tokio::sync::watch;

use crate::consensus::{Member, Snapshot, Types, Vote, decode, encode, minted};
use crate::error::Failure;
use crate::machine::{SnapshotFile, blocking};
use crate::wire::{AppendReply, Hosts, Request, Rpc};

/// The maximum number of bytes of a snapshot's file that one request carries.
const CHUNK: usize = 1 << 20;

/// Creates a [`Connection`] to each store Raft sends to.
pub(crate) struct Network {
    /// How this host reaches the others.
    pub(crate) hosts: Hosts,
    /// The stores Raft sends to that did not respond to their last RPC.
    pub(crate) unreached: watch::Sender<BTreeSet<Member>>,
}

impl RaftNetworkFactory<Types> for Network {
    type Network = Connection;

    async fn new_client(&mut self, target: Member, _node: &EmptyNode) -> Connection {
        Connection {
            target,
            hosts: self.hosts.clone(),
            unreached: self.unreached.clone(),
        }
    }
}

/// Raft's RPCs to one store.
pub(crate) struct Connection {
    target: Member,
    hosts: Hosts,
    unreached: watch::Sender<BTreeSet<Member>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.answered(true);
    }
}

impl Connection {
    /// Removes the target from the unreached stores if it `answered`, otherwise adds it.
    fn answered(&self, answered: bool) {
        self.unreached.send_if_modified(|unreached| {
            if answered {
                unreached.remove(&self.target)
            } else {
                unreached.insert(self.target.clone())
            }
        });
    }

    /// Sends `rpc` to the target and returns its response, a `T`, within `ttl`.
    ///
    /// # Errors
    ///
    /// [`Unreachable`] if the target does not respond within `ttl`, or responds with a failure or
    /// with something other than a `T`.
    async fn call<T: DeserializeOwned>(
        &self,
        rpc: Rpc,
        ttl: Duration,
    ) -> Result<T, Unreachable<Types>> {
        let answer = self.send(rpc, ttl).await;
        self.answered(answer.is_ok());
        answer
    }

    /// Sends `rpc` to the target like [`Connection::call`], without updating the unreached stores.
    async fn send<T: DeserializeOwned>(
        &self,
        rpc: Rpc,
        ttl: Duration,
    ) -> Result<T, Unreachable<Types>> {
        let request = encode(&Request::Raft {
            to: self.target.clone(),
            rpc: Box::new(rpc),
        });
        let answer = tokio::time::timeout(ttl, self.hosts.send(&self.target.host, &request))
            .await
            .map_err(|elapsed| unreachable(&elapsed))?
            .map_err(|error| unreachable(&error))?;
        decode::<Result<T, Failure>>(&answer)
            .map_err(|error| unreachable(&error))?
            .map_err(|failure| unreachable(&failure.read(None)))
    }

    /// Sends the file of `snapshot` in chunks tagged with `transfer`, each within `ttl`, then sends
    /// the snapshot, and returns the target's response.
    async fn send_snapshot(
        &self,
        vote: Vote,
        snapshot: Snapshot,
        transfer: u128,
        ttl: Duration,
    ) -> Result<SnapshotResponse<Types>, Unreachable<Types>> {
        let Snapshot {
            meta,
            snapshot: SnapshotFile { mut file, .. },
        } = snapshot;
        let mut offset = 0;
        loop {
            let (read, bytes) = blocking(move || {
                let mut bytes = vec![0; CHUNK];
                let length = file.read_at(&mut bytes, offset)?;
                bytes.truncate(length);
                Ok((file, bytes))
            })
            .await
            .map_err(|error| unreachable(&error))?;
            file = read;
            if bytes.is_empty() {
                break;
            }
            let length = bytes.len() as u64;
            let chunk = Rpc::Chunk {
                transfer,
                offset,
                bytes,
            };
            self.call::<()>(chunk, ttl).await?;
            offset += length;
        }
        let rpc = Rpc::Snapshot {
            vote,
            meta,
            transfer,
            length: offset,
        };
        self.call(rpc, ttl).await
    }
}

impl RaftNetworkV2<Types> for Connection {
    type SnapshotData = SnapshotFile;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<Types>,
        option: RPCOption,
    ) -> Result<AppendResult<Types>, RPCError<Types>> {
        let reply: AppendReply = self.call(Rpc::Append(rpc), option.soft_ttl()).await?;
        Ok(reply.into())
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<Types>,
        option: RPCOption,
    ) -> Result<VoteResponse<Types>, RPCError<Types>> {
        Ok(self.call(Rpc::Vote(rpc), option.soft_ttl()).await?)
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<Types>,
        option: RPCOption,
    ) -> Result<VoteResponse<Types>, RPCError<Types>> {
        Ok(self.call(Rpc::PreVote(rpc), option.soft_ttl()).await?)
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<Types>, StreamingError<Types>> {
        let sent = self.send_snapshot(vote, snapshot, minted(), option.soft_ttl());
        tokio::select! {
            biased;
            closed = cancel => Err(StreamingError::Closed(closed)),
            answer = sent => answer.map_err(StreamingError::Unreachable),
        }
    }
}

/// Returns the error for a store that did not respond, or responded with `error`.
fn unreachable(error: &(dyn std::error::Error + 'static)) -> Unreachable<Types> {
    Unreachable::from_string(error)
}
