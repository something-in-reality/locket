//! [`Installer`]: a closure the log names, added to nix's store when the store lacks its root, and
//! a system built from its derivation's closure. Converge installs a system, the builder a
//! declaration's derivations, which it builds, and a Mac the derivation of its own system, which
//! it builds.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::EndpointId;
use iroh::Endpoint;
use log::Record;
use nix::{Building, Daemon, Derivation, Output, StorePath};
use object::Store;
use protocol::{Closure, Declaration};

use crate::tasks::{self, DAEMON};

/// The longest an installation takes.
const INSTALL: Duration = Duration::from_hours(2);

/// The longest one system takes to build.
const BUILD: Duration = Duration::from_hours(6);

/// What an installation reads from and writes to: the host's endpoint, its blob store when it
/// holds one, and the socket of the nix daemon that holds its store.
#[derive(Debug, Clone)]
pub(crate) struct Installer {
    endpoint: Endpoint,
    store: Option<Store>,
    socket: PathBuf,
}

impl Installer {
    /// Returns the installer over `endpoint` and the blob store `store`, if the host holds one,
    /// into the store of the nix daemon at `socket`.
    pub(crate) fn new(endpoint: Endpoint, store: Option<Store>, socket: &Path) -> Self {
        Installer {
            endpoint,
            store,
            socket: socket.to_owned(),
        }
    }

    /// Connects to the nix daemon that holds the host's store ([`tasks::daemon`]).
    ///
    /// # Errors
    ///
    /// What [`tasks::daemon`] returns.
    pub(crate) async fn daemon(&self) -> Result<Daemon> {
        tasks::daemon(&self.socket).await
    }

    /// Adds `closure`, whose root is `store_path`, to the store `daemon` holds, when it lacks the
    /// root ([`closure::install`]), calling `progress` with the bytes of the closure the store
    /// holds and its size as the installation goes on. A host with a blob store installs through
    /// it: it fetches the closure from `providers`, a no-op when it holds it, and installs from
    /// itself, and streams from `providers` what its own store fails to give. Any other host
    /// streams each NAR from `providers`.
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
        progress: impl FnMut(u64, u64),
    ) -> Result<()> {
        let installed = async {
            if daemon.query_path_info(store_path).await?.is_some() {
                return Ok(());
            }
            let store = self.store.as_ref();
            let installed =
                closure::install(closure, store, &self.endpoint, providers, daemon, progress);
            anyhow::Ok(installed.await?)
        };
        tokio::time::timeout(INSTALL, installed)
            .await
            .with_context(|| format!("timed out installing `{store_path}` after {INSTALL:?}"))?
            .with_context(|| format!("failed to install `{store_path}` from closure `{closure}`"))
    }

    /// Installs `closure`, the closure of `derivation`'s `.drv` file, from `providers` unless the
    /// store holds its output, and builds the output, rooted at `out_link`, calling `building`
    /// with each progress of the build and each build log line ([`Building`]). Returns inside
    /// `Ok` the failure a record holds, a builder's `Deploy` or job result or a Mac's `Status`:
    /// nix reporting the build failed, the build outlasting [`BUILD`], or the derivation's closure
    /// failing to install for good: a failure that is not [`transient`](tasks::transient).
    ///
    /// # Errors
    ///
    /// Any other failure, which fails the reconcile: an installation that is
    /// [`transient`](tasks::transient), the daemon refusing an operation or its connection
    /// breaking, its answer outlasting [`DAEMON`], and the out-link failing to write.
    pub(crate) async fn build<T: Output<Error = nix::Error>>(
        &self,
        derivation: &Derivation<T>,
        closure: Closure,
        providers: &[EndpointId],
        daemon: &mut Daemon,
        out_link: &Path,
        building: impl FnMut(Building),
    ) -> Result<Result<T, String>> {
        let held = daemon.query_path_info(derivation.out_path());
        let held = tokio::time::timeout(DAEMON, held)
            .await
            .with_context(|| format!("timed out waiting for the nix daemon after {DAEMON:?}"))??;
        if held.is_none() {
            let installed = self
                .install(
                    derivation.drv_path(),
                    closure,
                    providers.to_vec(),
                    daemon,
                    |_, _| {},
                )
                .await;
            match installed {
                Ok(()) => {}
                Err(error) if tasks::transient(&error) => return Err(error),
                Err(error) => return Ok(Err(format!("{error:#}"))),
            }
        }
        let built = derivation.build(daemon, out_link, building);
        match tokio::time::timeout(BUILD, built).await {
            Ok(Ok(built)) => Ok(Ok(built)),
            Ok(Err(error @ nix::Error::Build { .. })) => Ok(Err(error.to_string())),
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Ok(Err(format!(
                "timed out building `{}` after {BUILD:?}",
                derivation.out_path()
            ))),
        }
    }
}

/// Returns the providers of the closures `declaration` names: the endpoints of the providers of
/// blobs its topology names, then its author, which serves each closure it names while it
/// publishes.
pub(crate) fn providers(declaration: &Record<Declaration>) -> Vec<EndpointId> {
    let providers = declaration.payload.topology().providers();
    let providers = providers.into_iter().map(EndpointId::from);
    providers.chain([declaration.author]).collect()
}
