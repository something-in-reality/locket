//! [`fetch`]: putting a build in a host's store, from the builder's. [`realise`]: building it.

use std::pin::pin;
use std::time::Duration;

use futures::future::{Either, select};
use locket::schema::declaration::{Builder, System};
use locket::schema::nix::{BUILDER, Kept, PublicKey, StorePath};
use locket::schema::thing::{At, Key, Stage, Thing};
use locket::schema::{Name, Transient as _};
use locket::{Topic, sleep};
use wasip3::wit_stream;
use wit_bindgen::{StreamReader, StreamResult, StreamWriter};

use crate::log::{nix, output};
use crate::store::{self, missing, paths};
use crate::{Error, Result};

#[expect(
    missing_docs,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:fetch;

            world fetch {
                import locket:builder/store@3.0.0;
            }
        "#,
        path: ["../../core/locket/wit"],
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:builder/store@3.0.0": generate,
        },
    });
}

/// The wit-bindgen bindings for calling `locket:builder/store` from a component that imports it.
pub use bindings::locket::builder;

/// The number of bytes requested by each read of what nix asks.
const READ: usize = 64 * 1024;

/// A build that a host needs in its store, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// The build.
    pub system: System,
    /// The builder's thing that is the build, or its derivation where the host builds it itself.
    pub thing: String,
    /// Whether the host builds it itself.
    pub own: bool,
    /// The builder.
    pub builder: Builder,
    /// The serial of the declaration that names the build.
    pub serial: u64,
}

/// The time between two attempts to copy from the builder what it has not published that it keeps.
const ASK: Duration = Duration::from_secs(60);

/// Puts the path that `need` names in the host's store, unless it is there. It copies the path with
/// its closure once the builder has published that it keeps it, and as the database may be away, it
/// also asks the builder's store every `ASK`. A host that builds the path itself copies the
/// derivation that way instead.
///
/// # Errors
///
/// Returns [`Error::Unbuilt`] if the builder refused to build the path, the errors of [`realise`],
/// and [`Error::Locket`] if the database refuses the call or cannot answer now. Returns
/// [`Error::Fetch`], which is transient, if a copy fails or is cut short. What was added until then
/// stays, so the next copy continues from it.
pub async fn fetch(need: &Need) -> Result<()> {
    let System { path, derivation } = &need.system;
    if missing(std::slice::from_ref(path)).await?.is_empty() {
        return Ok(());
    }
    let copied = if need.own { derivation } else { path };
    if !missing(std::slice::from_ref(copied)).await?.is_empty() {
        copy_once_kept(need, copied).await?;
    }
    if need.own {
        realise(&need.system).await?;
    }
    Ok(())
}

/// Copies `path` once the builder keeps it as the thing that `need` names ([`fetch`]).
async fn copy_once_kept(need: &Need, path: &StorePath) -> Result<()> {
    let key = &need.builder.key;
    let mut kept = pin!(kept(need, path));
    loop {
        match select(kept.as_mut(), pin!(sleep(ASK))).await {
            Either::Left((Err(error), _)) if !error.is_transient() => return Err(error),
            Either::Left(_) => return copy(path, key).await,
            Either::Right(_) if copy(path, key).await.is_ok() => return Ok(()),
            Either::Right(_) => {}
        }
    }
}

/// Realises every output of the derivation of `system`, one of which is its path. nix builds what
/// the store lacks, and fetches the dependencies from its own substituters.
///
/// # Errors
///
/// Returns [`Error::Uncopied`] if the derivation is not in the store, [`Error::Exited`] with nix's
/// last lines if the build fails, and [`Error::Unnamed`] if no output is the path.
pub async fn realise(system: &System) -> Result<()> {
    let System { path, derivation } = system;
    if !missing(std::slice::from_ref(derivation)).await?.is_empty() {
        return Err(Error::Uncopied(derivation.clone()));
    }
    let outputs = format!("{derivation}^*");
    let command = ["build", "--no-link", "--print-out-paths", &outputs];
    let printed = output(nix(command)).await?;
    if !paths(&printed)?.contains(path) {
        return Err(Error::Unnamed(path.clone()));
    }
    Ok(())
}

/// Waits until the builder keeps `path` as the thing that `need` names.
///
/// # Errors
///
/// Returns [`Error::Unbuilt`] if it refused to for the declaration that `need` is of, or a newer
/// one, and the errors of the database.
async fn kept(need: &Need, path: &StorePath) -> Result<()> {
    let key = build(&need.builder.host, &need.thing);
    let mut things = Topic::<Thing>::new().follow_key(&key).await?;
    loop {
        let newest = things.table().get(&key.to_string());
        if let Some(thing) = newest.and_then(|event| event.value.as_ref()) {
            let found = thing.found.as_deref().map(serde_json::from_str::<Kept>);
            if matches!(found, Some(Ok(kept)) if kept.path == *path) {
                return Ok(());
            }
            if matches!(thing.stage, Stage::Refused(..)) && thing.serial >= need.serial {
                return Err(Error::Unbuilt(path.clone()));
            }
        }
        things.changed().await?;
    }
}

/// Returns the key of the thing `name` of the builder on `host`.
fn build(host: &Name, name: &str) -> Key {
    Key {
        host: host.clone(),
        controller: BUILDER,
        thing: Some(At {
            place: host.to_string(),
            name: name.to_owned(),
        }),
    }
}

/// Copies `path`, with its closure, from the builder's store. `key` signs each path whose contents
/// do not determine it.
async fn copy(path: &StorePath, key: &PublicKey) -> Result<()> {
    let fetching = |error: Error| Error::Fetch(Box::new(error));
    let (asks, asked) = wit_stream::new::<u8>();
    let (answered, end) = builder::store::serve(asked).await.map_err(Error::from)?;
    let copied = async {
        let paths = std::slice::from_ref(path);
        let (nix, asking) = store::copy(paths, Some(key), answered).await?;
        let ((), copied) = futures::join!(forward(asking, asks), nix.wait());
        copied
    };
    let Err(error) = copied.await else {
        return Ok(());
    };
    // Where the call was cut short, its end says why, and nix only that the answers ended.
    let ended = end.await.map_err(Error::from);
    Err(fetching(ended.err().unwrap_or(error)))
}

/// Writes what `from` yields to `to`, until either ends.
async fn forward(mut from: StreamReader<u8>, mut to: StreamWriter<u8>) {
    loop {
        let (result, chunk) = from.read(Vec::with_capacity(READ)).await;
        let unread = to.write_all(chunk).await;
        if !unread.is_empty() || matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
            return;
        }
    }
}
