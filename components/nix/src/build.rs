//! A claimed derivation realised: its closure imported from `blob`, built, and its outputs'
//! closure added to `blob`.

use futures::io::{AsyncRead, AsyncWrite};
use locket::Client;
use locket::nix::{Derivation, State};
use nix_store::Daemon;

/// The output whose file [`COMPONENT`] is a component's WebAssembly.
const OUT: &str = "out";

/// The file of [`OUT`] that holds a component's WebAssembly.
const COMPONENT: &str = "component.wasm";

/// The media type of a component's WebAssembly.
const WASM: &str = "application/wasm";

/// Realises `derivation` through `daemon` on the builder `host`, and returns the state its run
/// records: [`State::Built`], or [`State::Failed`] with nix's message where the build, or the
/// content it reads, fails for good.
///
/// # Errors
///
/// Returns a failure that may pass if tried again ([`nix_store::Error::is_transient`]): the
/// daemon's connection failing, or `blob` asking to be asked again.
pub(crate) async fn realise<R, W>(
    client: &impl Client,
    daemon: &mut Daemon<R, W>,
    host: &str,
    derivation: &Derivation,
) -> nix_store::Result<State>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    match built(client, daemon, derivation).await {
        Err(error) if !error.is_transient() => Ok(State::Failed {
            host: host.to_owned(),
            reason: nix_store::reconcile::report(&error),
        }),
        built => built,
    }
}

/// Imports `derivation`'s closure, builds it, and adds its outputs' closure, and the component
/// its output `out` holds, to `blob`.
async fn built<R, W>(
    client: &impl Client,
    daemon: &mut Daemon<R, W>,
    derivation: &Derivation,
) -> nix_store::Result<State>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    nix_store::blob::import(client, daemon, &derivation.closure).await?;
    daemon.build(&derivation.path).await?;
    let outputs = daemon.outputs(&derivation.path).await?;
    let (closure, paths) =
        nix_store::blob::add_closure(client, daemon, outputs.values().cloned()).await?;
    let component = match outputs.get(OUT) {
        Some(out) => nix_store::blob::add_file(client, daemon, out, COMPONENT, WASM).await?,
        None => None,
    };
    let nars = paths.into_iter().map(|path| path.nar).collect();
    Ok(State::Built {
        outputs,
        closure,
        nars,
        component,
    })
}
