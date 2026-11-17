//! [`Installer`]: a closure the log names, added to nix's store when the store lacks its root.
//! Converge installs a system, and the builder and the provisioner a declaration.

use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{Bootstrap, EndpointId};
use iroh::Endpoint;
use nix::{Daemon, StorePath};
use object::Closure;
use object::server::Store;
use protocol::{Declaration, Newest};

/// The longest an installation takes.
const INSTALL: Duration = Duration::from_hours(2);

/// What an installation reads from: the host's endpoint, its blob store when it holds one, and
/// the bootstrap topology that names the holders before the log holds a `Declaration`.
#[derive(Debug, Clone)]
pub(crate) struct Installer {
    endpoint: Endpoint,
    store: Option<Store>,
    bootstrap: Bootstrap,
}

impl Installer {
    /// Returns the installer over `endpoint` and the blob store `store`, if the host holds one.
    pub(crate) fn new(endpoint: Endpoint, store: Option<Store>, bootstrap: Bootstrap) -> Self {
        Installer {
            endpoint,
            store,
            bootstrap,
        }
    }

    /// Returns the providers of a closure: the holders `declarations` names, then `author`.
    pub(crate) fn providers(
        &self,
        declarations: &Newest<Declaration>,
        author: Option<EndpointId>,
    ) -> Vec<EndpointId> {
        providers(declarations, &self.bootstrap, author)
    }

    /// Adds `closure`, whose root is `store_path`, to the store `daemon` holds, when it lacks the
    /// root. A host with a blob store fetches the closure into it from `providers`, a no-op when
    /// it holds it, and installs from itself; any other host streams each NAR from `providers`.
    ///
    /// # Errors
    ///
    /// The daemon or the blob store failing, every provider refusing, and the installation
    /// outlasting its bound.
    pub(crate) async fn install(
        &self,
        store_path: &StorePath,
        closure: Closure,
        providers: Vec<EndpointId>,
        daemon: &mut Daemon,
    ) -> Result<()> {
        if daemon.query_path_info(store_path).await?.is_some() {
            return Ok(());
        }
        let installed = async {
            match &self.store {
                Some(store) => {
                    store.fetch(closure, &self.endpoint, providers).await?;
                    store.install(closure, daemon).await
                }
                None => closure.install(&self.endpoint, providers, daemon).await,
            }
        };
        tokio::time::timeout(INSTALL, installed)
            .await
            .with_context(|| format!("installing {store_path} outlasted {INSTALL:?}"))?
            .with_context(|| format!("installing {store_path} from closure {closure}"))
    }
}

/// Returns the providers of a closure: the holders `declarations` names, or `bootstrap`'s before
/// it holds a `Declaration`, then `author`, the endpoint of the record that names the closure.
pub(crate) fn providers(
    declarations: &Newest<Declaration>,
    bootstrap: &Bootstrap,
    author: Option<EndpointId>,
) -> Vec<EndpointId> {
    let holders = declarations.holders(bootstrap).into_iter();
    holders.map(EndpointId::from).chain(author).collect()
}
