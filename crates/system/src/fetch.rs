//! [`fetch`]: putting what a declaration assigns to a host in its store, from the builder's.

use locket::schema::Name;
use locket::schema::declaration::System;
use locket::schema::nix::{Build, PublicKey, StorePath};
use locket::{Declared, Topic};
use wasip3::wit_stream;
use wit_bindgen::{StreamReader, StreamResult, StreamWriter};

use crate::store::{self, missing};
use crate::{Error, Result, build, holds};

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
        path: ["../locket/wit"],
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

/// Puts what `declared` assigns to `host` ([`holds`]) in the host's store. A host that builds its own
/// system does so here ([`build`]), once it has copied the derivation from the builder. The rest it
/// copies from the builder, once the builder has published that each is ready.
///
/// # Errors
///
/// Returns [`Error::Unbuilt`] once the build of one failed for the declaration's serial, and
/// [`Error::Locket`] if the database refuses the call or cannot answer now. Returns
/// [`Error::Fetch`], which is transient, if a program of nix fails or a copy is cut short. What was
/// added until then stays, so the next copy continues from it.
pub async fn fetch(declared: &Declared, host: &Name) -> Result<()> {
    let serial = declared.envelope.serial;
    let declaration = &declared.declaration;
    let lacking = lacking(&holds(declared, host)).await?;
    let own = declared.envelope.systems.get(host);
    let own = own.filter(|_| declaration.builds_own(host));
    let (own, copied): (Vec<System>, Vec<System>) =
        lacking.into_iter().partition(|system| Some(system) == own);
    let key = &declaration.builder.key;
    for system in &own {
        let newest = Topic::<Build>::new().get(&system.derivation).await?;
        let newest = newest.and_then(|event| event.value);
        if newest.is_some_and(|build| failed(serial, &build)) {
            return Err(Error::Unbuilt(system.path.clone()));
        }
        copy(std::slice::from_ref(&system.derivation), key).await?;
        build(serial, system, async |_| Ok(())).await?;
    }
    for system in &copied {
        ready(serial, system).await?;
    }
    let paths: Vec<StorePath> = copied.into_iter().map(|system| system.path).collect();
    copy(&paths, key).await
}

/// Returns each of `needed` whose path the host's store lacks.
async fn lacking(needed: &[System]) -> Result<Vec<System>> {
    let paths: Vec<StorePath> = needed.iter().map(|system| system.path.clone()).collect();
    let missing = missing(&paths).await.map_err(fetching)?;
    let lacking = needed
        .iter()
        .filter(|system| missing.contains(&system.path));
    Ok(lacking.cloned().collect())
}

/// Returns `error` as the error of a fetch, which is attempted again.
fn fetching(error: Error) -> Error {
    Error::Fetch(Box::new(error))
}

/// Copies each of `paths` that the host's store lacks, with its closure, from the builder's store.
/// `key` signs each path whose contents do not determine it.
async fn copy(paths: &[StorePath], key: &PublicKey) -> Result<()> {
    let paths = missing(paths).await.map_err(fetching)?;
    if paths.is_empty() {
        return Ok(());
    }
    let (asks, asked) = wit_stream::new::<u8>();
    let (answered, end) = builder::store::serve(asked).await.map_err(Error::from)?;
    let copied = async {
        let (nix, asking) = store::copy(&paths, Some(key), answered).await?;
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

/// Returns whether `build` failed for the declaration of `serial` or a newer one.
fn failed(serial: u64, build: &Build) -> bool {
    build.outcome.is_err() && build.serial >= serial
}

/// Waits until the newest build of `system`'s derivation is ready.
///
/// # Errors
///
/// Returns [`Error::Unbuilt`] if it [`failed`], and the errors of the database.
async fn ready(serial: u64, system: &System) -> Result<()> {
    let mut builds = Topic::<Build>::new().follow_key(&system.derivation).await?;
    loop {
        let newest = builds.table().get(system.derivation.as_str());
        match newest.and_then(|event| event.value.as_ref()) {
            Some(build) if build.outcome.is_ok() => return Ok(()),
            Some(build) if failed(serial, build) => {
                return Err(Error::Unbuilt(system.path.clone()));
            }
            Some(_) | None => builds.changed().await?,
        }
    }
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
