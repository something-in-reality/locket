use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use locket::controller::Target;
use locket::schema;
use locket::schema::declaration::{Builder, System};
use locket::schema::nix::{PublicKey, StorePath};
use locket::{Contents, Writer, sleep};
use wit_bindgen::{StreamReader, StreamResult};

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

impl Need {
    /// Returns what a host needs for `target`, its system in the declaration of `serial`.
    #[must_use]
    pub fn of(target: &Target, serial: u64) -> Need {
        let Target {
            system,
            own,
            resource,
            builder,
            boots: _,
        } = target.clone();
        Need {
            system,
            resource,
            own,
            builder,
            serial,
        }
    }
}

/// The longest wait before a builder that does not answer is asked again.
const LONGEST: Duration = Duration::from_secs(30);

/// Puts the path that `need` names in the host's store, unless it is there. What a copy that is cut
/// short has added stays, and the next goes on from it.
pub async fn fetch(need: &Need) -> Result<()> {
    let System { path, derivation } = &need.system;
    if missing(std::slice::from_ref(path)).await?.is_empty() {
        return Ok(());
    }
    let copied = if need.own { derivation } else { path };
    if !missing(std::slice::from_ref(copied)).await?.is_empty() {
        built(need, copied).await?;
        copy(copied, &need.builder.key).await?;
    }
    if need.own {
        realise(&need.system).await?;
    }
    Ok(())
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

/// Waits until the builder has `path`, the build that `need` names or its derivation.
async fn built(need: &Need, path: &StorePath) -> Result<()> {
    let ask = || {
        let (name, path) = (need.resource.clone(), path.to_string());
        builder::store::built(name, path, need.serial)
    };
    let waits = ExponentialBuilder::new()
        .with_min_delay(Duration::from_secs(1))
        .with_max_delay(LONGEST)
        .without_max_times();
    let asked = ask.retry(waits).sleep(sleep);
    let built = asked.when(schema::Error::is_transient).await;
    built.map_err(|_| Error::Unbuilt(path.clone()))
}

async fn copy(path: &StorePath, key: &PublicKey) -> Result<()> {
    let fetching = |error: Error| Error::Fetch(Box::new(error));
    let (asked, asks) = Contents::writer();
    let answered = builder::store::serve(asked.into_parts()).await;
    let answered = answered.map_err(Error::from)?;
    let copied = async {
        let paths = std::slice::from_ref(path);
        let (nix, asking) = store::copy(paths, Some(key), answered).await?;
        let ((), copied) = futures::join!(forward(asking, asks), nix.wait());
        Ok(copied?)
    };
    copied.await.map_err(fetching)
}

async fn forward(mut from: StreamReader<u8>, mut to: Writer) {
    loop {
        let (result, chunk) = from.read(Vec::with_capacity(READ)).await;
        if to.write(chunk).await.is_err() {
            return;
        }
        if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
            return to.finish().await;
        }
    }
}
