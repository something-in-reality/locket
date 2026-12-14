//! Raft's network: each message to a node is a request to `database` on the node's host, through
//! the kernel, naming the node so that a host whose store was replaced does not answer for it.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use openraft::RaftNetworkV2;
use openraft::errors::{NetworkError, RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::{RPCOption, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendResult, SnapshotResponse, StreamAppendResult, VoteRequest,
    VoteResponse,
};
use schema::Name;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Kernel;
use crate::peer::{self, ToNode, function};
use crate::raft::{Config, Snapshot, SnapshotFile, Vote};

/// The network of a member: requests through the kernel.
#[derive(Clone)]
pub(crate) struct Network {
    pub(crate) kernel: Arc<dyn Kernel>,
}

impl RaftNetworkFactory<Config> for Network {
    type Network = Peer;

    async fn new_client(&mut self, target: u64, node: &Name) -> Peer {
        Peer {
            kernel: Arc::clone(&self.kernel),
            host: node.clone(),
            target,
        }
    }
}

/// The node `target`, on `host`.
pub(crate) struct Peer {
    kernel: Arc<dyn Kernel>,
    host: Name,
    target: u64,
}

/// The answer of a Raft message, as the receiving node gives it: its response, or why it gave
/// none.
pub(crate) type Answered<T> = Result<T, String>;

impl Peer {
    /// Sends `message` as the request `function` to the node, within `ttl`, openraft's soft
    /// deadline for it, and returns its response.
    async fn send<T: Serialize, R: DeserializeOwned>(
        &self,
        function: &'static str,
        message: T,
        streams: Vec<futures::stream::BoxStream<'static, schema::Result<bytes::Bytes>>>,
        ttl: Duration,
    ) -> Result<R, RPCError<Config>> {
        let request = ToNode {
            target: self.target,
            message,
        };
        let sent = self
            .kernel
            .request(&self.host, function, peer::message(&request, streams));
        let unreachable = |error: &dyn std::fmt::Display| {
            RPCError::Unreachable(Unreachable::new(&std::io::Error::other(error.to_string())))
        };
        let response = match tokio::time::timeout(ttl, sent).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => return Err(unreachable(&error)),
            Err(elapsed) => return Err(unreachable(&elapsed)),
        };
        let (answered, _) =
            peer::value::<Answered<R>>(response).map_err(|error| unreachable(&error))?;
        answered.map_err(|refused| {
            RPCError::Network(NetworkError::new(&std::io::Error::other(refused)))
        })
    }
}

impl RaftNetworkV2<Config> for Peer {
    type SnapshotData = SnapshotFile;

    async fn append_entries(
        &mut self,
        request: AppendEntriesRequest<Config>,
        option: RPCOption,
    ) -> Result<AppendResult<Config>, RPCError<Config>> {
        let answered: StreamAppendResult<Config> = self
            .send(
                function::APPEND_ENTRIES,
                request,
                Vec::new(),
                option.soft_ttl(),
            )
            .await?;
        Ok(answered.map_err(Into::into))
    }

    async fn vote(
        &mut self,
        request: VoteRequest<Config>,
        option: RPCOption,
    ) -> Result<VoteResponse<Config>, RPCError<Config>> {
        self.send(function::VOTE, request, Vec::new(), option.soft_ttl())
            .await
    }

    async fn pre_vote(
        &mut self,
        request: VoteRequest<Config>,
        option: RPCOption,
    ) -> Result<VoteResponse<Config>, RPCError<Config>> {
        self.send(function::PRE_VOTE, request, Vec::new(), option.soft_ttl())
            .await
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + Send + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<Config>, StreamingError<Config>> {
        let file = crate::raft::chunks(&snapshot.snapshot.path)
            .map_err(|error| StreamingError::Unreachable(Unreachable::new(&error)))?;
        let sent = self.send(
            function::SNAPSHOT,
            (vote, snapshot.meta),
            vec![file],
            option.soft_ttl(),
        );
        tokio::select! {
            sent = sent => sent.map_err(StreamingError::from),
            closed = cancel => Err(StreamingError::Closed(closed)),
        }
    }
}
