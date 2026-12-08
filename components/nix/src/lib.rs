//! `nix`: realises each derivation of its host's platform once among the builders.
//!
//! Told each derivation of `locket:derivation@1`, it reads the newest declaration and the
//! derivation's run on `locket:run@1`, and where it claims the derivation ([`claim::claims`])
//! publishes [`State::Building`] conditional on the run it read, so of builders that race one
//! claims it. It realises the derivation through `proc` against the host's cache, its setting
//! [`PORT`], publishing its progress ([`build`]), and publishes the outcome conditional on its
//! claim. A failure is the outcome; a failure that may pass is tried again, and its own claim
//! taken over.

pub mod build;
pub mod claim;

use bindings::exports::locket::keyvalue::watcher;
use bindings::wasi::config::store;
use build::Held;
use locket::declaration::{Declaration, Signed};
use locket::guest::Topic;
use locket::guest::keyvalue::store::Bucket;
use locket::nix::{Derivation, Run, State};
use nix_store::cache::PORT;
use nix_store::reconcile::{report, retry};
use nix_store::{Cache, Result};

/// The component: it exports `locket:keyvalue/watcher`.
struct Nix;

impl watcher::Guest for Nix {
    async fn on_set(_: Bucket, _: String, value: Vec<u8>) {
        if let Err(error) = retry("realising a derivation", async || told(&value).await).await {
            eprintln!("derivation not realised: {}", report(&error));
        }
    }

    async fn on_delete(_: Bucket, _: String) {}
}

/// Claims and realises the derivation `value` encodes, where this builder claims it.
async fn told(value: &[u8]) -> Result<()> {
    let derivation: Derivation = locket::decode(value)?;
    let host = setting(locket::setting::HOST)?;
    let cache: Cache = setting(PORT)?.parse()?;
    let declaration = declaration().await?;
    let runs = Topic::<Run>::open().await?;
    let cas = runs.cas(&derivation.path).await?;
    if !claim::claims(&declaration, &host, &derivation, cas.current()) {
        return Ok(());
    }
    let claimed = Run {
        derivation: derivation.path.clone(),
        state: State::Building {
            host: host.clone(),
            built: 0,
            line: String::new(),
        },
    };
    if runs.swap(cas, &claimed).await?.is_err() {
        return Ok(());
    }
    let mut held = Held::new(runs, claimed);
    let outcome = build::realise(cache, &host, &derivation.path, &mut held).await?;
    if !held.publish(outcome).await? {
        eprintln!(
            "outcome of `{}` not published: its claim was taken over",
            derivation.path
        );
    }
    Ok(())
}

/// Returns the newest declaration.
///
/// # Errors
///
/// Returns [`locket::Error::Retry`] where none is published yet.
async fn declaration() -> Result<Declaration> {
    let signed = Topic::<Signed>::open().await?.newest().await?;
    let signed =
        signed.ok_or_else(|| locket::Error::Retry("no declaration is published".into()))?;
    Ok(locket::decode(&signed.declaration)?)
}

/// Returns the value of the setting `name`.
fn setting(name: &str) -> Result<String> {
    let value = store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => {
            locket::Error::Retry(message)
        }
    })?;
    Ok(value.ok_or_else(|| locket::Error::Reject(format!("no setting `{name}`")))?)
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Nix`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Nix;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nix-component/nix",
        with: {
            "locket:component/types@1.0.0": ::locket::guest::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::guest::keyvalue::store,
            "locket:keyvalue/atomics@0.1.0": ::locket::guest::keyvalue::atomics,
            "locket:blobstore/types@0.1.0": ::locket::guest::blobstore::types,
            "locket:blobstore/container@0.1.0": ::locket::guest::blobstore::container,
            "locket:blobstore/blobstore@0.1.0": ::locket::guest::blobstore::blobstore,
            "locket:proc/proc@1.0.0": ::locket::guest::proc::proc,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Nix with_types_in self);
}
