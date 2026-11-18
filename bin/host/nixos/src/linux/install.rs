//! [`Installer`]: a closure the log names, added to nix's store when the store lacks its root.
//! Converge installs a system, and the builder a declaration.

use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::EndpointId;
use iroh::Endpoint;
use log::Record;
use nix::{Daemon, StorePath};
use object::Closure;
use object::server::Store;
use protocol::Declaration;

/// The longest an installation takes.
const INSTALL: Duration = Duration::from_hours(2);

/// What an installation reads from: the host's endpoint, and its blob store when it holds one.
#[derive(Debug, Clone)]
pub(crate) struct Installer {
    endpoint: Endpoint,
    store: Option<Store>,
}

impl Installer {
    /// Returns the installer over `endpoint` and the blob store `store`, if the host holds one.
    pub(crate) fn new(endpoint: Endpoint, store: Option<Store>) -> Self {
        Installer { endpoint, store }
    }

    /// Adds `closure`, whose root is `store_path`, to the store `daemon` holds, when it lacks the
    /// root. A host with a blob store installs through it ([`Store::install`]): it fetches the
    /// closure from `providers`, a no-op when it holds it, and installs from itself, and streams
    /// from `providers` what its own store fails to give. Any other host streams each NAR from
    /// `providers`.
    ///
    /// # Errors
    ///
    /// The daemon failing, every provider refusing, and the installation outlasting its bound.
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
                    store
                        .install(closure, &self.endpoint, providers, daemon)
                        .await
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

/// Returns the providers of a closure: the providers of blobs the newest declaration's topology
/// names, then `author`, the endpoint of the record that names the closure.
pub(crate) fn providers(
    declaration: Option<&Record<Declaration>>,
    author: Option<EndpointId>,
) -> Vec<EndpointId> {
    let topology = declaration.map(|declaration| &declaration.payload.topology);
    let providers = topology.into_iter().flat_map(protocol::Topology::providers);
    providers.map(EndpointId::from).chain(author).collect()
}
