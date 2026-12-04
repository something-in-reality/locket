//! [`Reach`]: how the operator reaches a locket.

use std::time::Duration;

use anyhow::{Context as _, Result};
use control::Declaration;
use control::admission::{self, Admission};
use identity::{Host, Id, Locket};
use iroh::protocol::Router;
use log::Log;
use net::Endpoint;
use tokio::sync::watch;

/// How long an endpoint waits, once its work is done, for the peers to take what it last sent.
const DRAIN: Duration = Duration::from_millis(100);

/// The operator's place in a locket: its endpoint, which presents the locket's signature on the
/// admission handshake before it connects to a peer; the log of the locket's store hosts; and the
/// blob store in memory it serves its closures from to the principals of the newest
/// `Declaration` it declared ([`Reach::declare`]).
///
/// # Examples
///
/// ```no_run
/// use control::admission;
/// use deploy::Reach;
///
/// # async fn reach(seed: identity::Seed<identity::Locket>, membership: declaration::Membership) -> anyhow::Result<()> {
/// let pinned = membership.locket();
/// let builder = admission::operator(&seed, pinned.relay().cloned());
/// let reach = Reach::bind(builder, seed.id(), pinned.stores().iter().copied()).await?;
/// let newest = control::Folds::fold(reach.log()).await?;
/// reach.close().await;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Reach {
    endpoint: Endpoint,
    log: Log,
    blobs: blob::Store,
    admission: watch::Sender<Admission>,
    _router: Router,
}

impl Reach {
    /// Binds `builder`, an operator's endpoint of [`admission::operator`], admitting the
    /// principals of locket `locket` to its blob store, and returns the reach of the log of
    /// `stores`, the store hosts it knows, the first leading.
    ///
    /// # Errors
    ///
    /// The endpoint failing to bind.
    pub async fn bind(
        builder: net::Builder,
        locket: Id<Locket>,
        stores: impl IntoIterator<Item = Id<Host>>,
    ) -> Result<Reach> {
        let (admission, admitted) = watch::channel(Admission::new(locket));
        let admit = admission::host(admitted, [blob::ALPN]);
        let endpoint = builder
            .admit(admit)
            .bind()
            .await
            .context("failed to bind the operator's endpoint")?;
        let blobs = blob::Store::memory(&endpoint);
        let router = endpoint.router().accept(blob::ALPN, blobs.clone()).spawn();
        Ok(Reach {
            log: Log::new(endpoint.clone(), stores),
            endpoint,
            blobs,
            admission,
            _router: router,
        })
    }

    /// Returns the operator's endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Returns the log.
    #[must_use]
    pub fn log(&self) -> &Log {
        &self.log
    }

    /// Returns the blob store the operator serves.
    #[must_use]
    pub fn blobs(&self) -> &blob::Store {
        &self.blobs
    }

    /// Admits the principals of `declaration` to the blob store: the hosts and units that fetch
    /// the closures it names.
    pub fn declare(&self, declaration: &Declaration) {
        self.admission
            .send_modify(|admission| admission.declare(declaration));
    }

    /// Runs `work`, then gives the peers [`DRAIN`] to take what the endpoint last sent and closes
    /// it, and returns what `work` returned.
    pub async fn close_after<T>(&self, work: impl Future<Output = T>) -> T {
        let done = work.await;
        self.close().await;
        done
    }

    /// Closes the endpoint once the peers have had [`DRAIN`] to take what it last sent.
    pub async fn close(&self) {
        tokio::time::sleep(DRAIN).await;
        self.endpoint.close().await;
    }
}
