//! The tag protocol, on [`TAG`]: a principal asks a store to keep content under a prefix, the
//! store asks its [`Authorizer`], then tags the content and fetches it from the principal.

use std::collections::BTreeSet;
use std::sync::Arc;

use identity::{EndpointId, Format};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh_blobs::HashAndFormat;
use log::Prefix;
use net::Alpn;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::debug;

use crate::error::{Error, Result};
use crate::store::Store;

/// The ALPN of the tag protocol.
pub const TAG: Alpn = Alpn::from_static("locket/tag/1");

/// The longest request a store reads: a prefix and some 30,000 contents.
const MAX_REQUEST: usize = 1 << 20;

/// What a store asks of each tag request as it arrives, as `log::Authorizer` is asked of each
/// append.
pub trait Authorizer: Send + Sync + 'static {
    /// Returns whether `principal` may make what is kept under `prefix`.
    fn tags(&self, principal: &EndpointId, prefix: &Prefix) -> bool;
}

impl<A: Authorizer> Authorizer for watch::Receiver<A> {
    fn tags(&self, principal: &EndpointId, prefix: &Prefix) -> bool {
        self.borrow().tags(principal, prefix)
    }
}

/// A request to keep exactly `contents` under `prefix`.
#[derive(Debug, Serialize, Deserialize)]
struct Request {
    prefix: Prefix,
    contents: BTreeSet<HashAndFormat>,
}

impl Format for Request {
    const NAME: &'static str = "a tag request";
}

/// A store's answer: done, or why not.
#[derive(Debug, Serialize, Deserialize)]
struct Answer(Result<(), String>);

impl Format for Answer {
    const NAME: &'static str = "a tag answer";
}

/// The tag protocol's [`ProtocolHandler`] over a store: it keeps what a principal asks under a
/// prefix its [`Authorizer`] admits, fetching the content from the principal, and answers once
/// the store holds it.
///
/// # Examples
///
/// ```no_run
/// use object::{Authorizer, Store, Tags};
///
/// # fn serve(endpoint: net::Endpoint, store: Store, authorizer: impl Authorizer) {
/// let router = endpoint.router().accept(object::ALPN, store.clone());
/// let router = router.accept(object::TAG, Tags::new(store, authorizer)).spawn();
/// # }
/// ```
#[derive(Clone)]
pub struct Tags {
    store: Store,
    authorizer: Arc<dyn Authorizer>,
}

impl std::fmt::Debug for Tags {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tags")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl Tags {
    /// Returns the handler keeping content in `store` as `authorizer` admits.
    #[must_use]
    pub fn new(store: Store, authorizer: impl Authorizer) -> Tags {
        Tags {
            store,
            authorizer: Arc::new(authorizer),
        }
    }

    /// Answers `request` of `peer`.
    async fn answer(&self, peer: EndpointId, request: Request) -> Result<(), String> {
        let Request { prefix, contents } = request;
        if !self.authorizer.tags(&peer, &prefix) {
            return Err(format!("`{peer}` not permitted to tag under `{prefix}`"));
        }
        let kept = self.store.tag(&prefix, contents.iter().copied()).await;
        kept.map_err(|error| error.to_string())?;
        for content in contents {
            let fetched = self.store.fetch(content, [peer]).await;
            fetched.map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

impl ProtocolHandler for Tags {
    /// Reads one request, answers it, and waits for the peer to close.
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        let peer = connection.remote_id();
        let (mut send, mut recv) = connection.accept_bi().await?;
        let bytes = recv
            .read_to_end(MAX_REQUEST)
            .await
            .map_err(AcceptError::from_err)?;
        let answer = match Request::decode(&bytes) {
            Ok(request) => self.answer(peer, request).await,
            Err(error) => Err(error.to_string()),
        };
        if let Err(reason) = &answer {
            debug!(%peer, reason, "refused tag request");
        }
        send.write_all(&Answer(answer).encode())
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;
        connection.closed().await;
        Ok(())
    }
}

impl Store {
    /// Makes what `store`, a peer's store, keeps under `prefix` exactly `contents`, which it
    /// fetches from this store: it returns once the peer holds them. This store holds the
    /// contents until then, as the caller's temporary tags or tags hold them.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] if `store` is unreachable, and [`Error::Tag`] if it refuses or fails.
    pub async fn tag_at(
        &self,
        store: EndpointId,
        prefix: &Prefix,
        contents: impl IntoIterator<Item = impl Into<HashAndFormat>>,
    ) -> Result<()> {
        let request = Request {
            prefix: prefix.clone(),
            contents: contents.into_iter().map(Into::into).collect(),
        };
        let failed = |source: Box<dyn std::error::Error + Send + Sync>| Error::Tag {
            store,
            prefix: prefix.clone(),
            source,
        };
        let connection = self.endpoint.connect(store, &TAG).await;
        let connection = connection.map_err(|source| Error::Connect {
            provider: store,
            source,
        })?;
        let (mut send, mut recv) = connection.open_bi().await.map_err(|e| failed(e.into()))?;
        send.write_all(&request.encode())
            .await
            .map_err(|e| failed(e.into()))?;
        send.finish().map_err(|e| failed(e.into()))?;
        let bytes = recv
            .read_to_end(MAX_REQUEST)
            .await
            .map_err(|e| failed(e.into()))?;
        connection.close(0u32.into(), b"answered");
        let Answer(answer) = Answer::decode(&bytes).map_err(|e| failed(e.into()))?;
        answer.map_err(|reason| failed(reason.into()))
    }
}
