use std::pin::pin;
use std::time::Duration;

use futures::future::{Either, select};
use locket::schema::declaration::{Builder, System};
use locket::schema::nix::{BUILDER, Kept, PublicKey, StorePath};
use locket::schema::resource::{At, Key, Resource, Stage};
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

/// The bindings of `locket:builder/store`, for a component that imports it.
pub use bindings::locket::builder;

const READ: usize = 64 * 1024;

/// A build that a host needs in its store, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub system: System,
    /// The builder's resource that is the build, or its derivation where the host builds it itself
    /// (`own`).
    pub resource: String,
    pub own: bool,
    pub builder: Builder,
    pub serial: u64,
}

/// How often the builder is asked for a build that it is not known to keep, as the database, which
/// says so, may be away.
const ASK: Duration = Duration::from_secs(60);

/// Puts the path that `need` names in the host's store, unless it is there. What a copy that is cut
/// short has added stays, and the next goes on from it.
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

/// Builds the path of `system` from its derivation, which must be in the store.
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

async fn kept(need: &Need, path: &StorePath) -> Result<()> {
    let key = build(&need.builder.host, &need.resource);
    let mut resources = Topic::<Resource>::new().follow_key(&key).await?;
    loop {
        let newest = resources.table().get(&key.to_string());
        if let Some(resource) = newest.and_then(|event| event.value.as_ref()) {
            let found = resource.found.as_deref().map(serde_json::from_str::<Kept>);
            if matches!(found, Some(Ok(kept)) if kept.path == *path) {
                return Ok(());
            }
            if matches!(resource.stage, Stage::Refused(..)) && resource.serial >= need.serial {
                return Err(Error::Unbuilt(path.clone()));
            }
        }
        resources.changed().await?;
    }
}

fn build(host: &Name, name: &str) -> Key {
    Key {
        host: host.clone(),
        controller: BUILDER,
        resource: Some(At {
            place: host.to_string(),
            name: name.to_owned(),
        }),
    }
}

async fn copy(path: &StorePath, key: &PublicKey) -> Result<()> {
    let fetching = |error: Error| Error::Fetch(Box::new(error));
    let (asks, asked) = wit_stream::new::<u8>();
    let (answered, end) = builder::store::serve(asked).await.map_err(Error::from)?;
    let copied = async {
        let paths = std::slice::from_ref(path);
        let (nix, asking) = store::copy(paths, Some(key), answered).await?;
        let ((), copied) = futures::join!(forward(asking, asks), nix.wait());
        Ok(copied?)
    };
    let Err(error) = copied.await else {
        return Ok(());
    };
    // Where the call was cut short, its end says why, and nix only that the answers ended.
    let ended = end.await.map_err(Error::from);
    Err(fetching(ended.err().unwrap_or(error)))
}

async fn forward(mut from: StreamReader<u8>, mut to: StreamWriter<u8>) {
    loop {
        let (result, chunk) = from.read(Vec::with_capacity(READ)).await;
        let unread = to.write_all(chunk).await;
        if !unread.is_empty() || matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
            return;
        }
    }
}
