use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use locket::controller::Target;
use locket::schema;
use locket::schema::declaration::System;
use locket::schema::nix::{PublicKey, StorePath};
use locket::{Contents, Writer, sleep};
use wit_bindgen::{StreamReader, StreamResult};

use host::store::{self, missing, realise};
use host::{Error, Result};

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

use bindings::locket::builder;

const READ: usize = 64 * 1024;

/// The system that a host needs in its store, as the declaration of `serial` has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Need {
    pub(crate) target: Target,
    pub(crate) serial: u64,
}

/// The longest wait before a builder that does not answer is asked again.
const LONGEST: Duration = Duration::from_secs(30);

/// Puts the path that `need` names in the host's store, unless it is there. What a copy that is cut
/// short has added stays, and the next goes on from it.
pub(crate) async fn fetch(need: &Need) -> Result<()> {
    let target = &need.target;
    let System { path, derivation } = &target.system;
    if missing(std::slice::from_ref(path)).await?.is_empty() {
        return Ok(());
    }
    let copied = if target.own { derivation } else { path };
    let Some(builder) = &target.builder else {
        return Err(Error::Unbuilt(copied.clone()));
    };
    if !missing(std::slice::from_ref(copied)).await?.is_empty() {
        built(need, copied).await?;
        copy(copied, &builder.key).await?;
    }
    if target.own {
        realise(&target.system).await?;
    }
    Ok(())
}

/// Waits until the builder has `path`, the build that `need` names or its derivation.
async fn built(need: &Need, path: &StorePath) -> Result<()> {
    let ask = || {
        let (name, path) = (need.target.resource.clone(), path.to_string());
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
