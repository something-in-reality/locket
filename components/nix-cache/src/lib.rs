//! `nix-cache`: nix's binary cache on a port of loopback, served from the container
//! `locket:nar@1` and the topic `locket:narinfo@1`.
//!
//! Run once loaded, it listens on `127.0.0.1` at its setting [`PORT`] and serves each connection
//! as HTTP/1.1 ([`serve`]). Told each declaration of `locket:declaration@1`, it removes the
//! narinfos and NARs no system of the declaration reaches ([`keep`]).

pub mod keep;
pub mod serve;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use bindings::exports::locket::keyvalue::watcher;
use bindings::exports::wasi::cli::run;
use bindings::wasi::config::store;
use locket::declaration::{Declaration, Signed};
use locket::guest::keyvalue::store::Bucket;
use locket::guest::tcp::Listener;
use locket::guest::{Container, Topic};
use locket::nix::{NAR, Narinfo as Published};
use nix_store::cache::PORT;
use nix_store::reconcile::{report, retry};
use nix_store::{Cache, Narinfo, Result};
use serve::Contents;

/// The component: it exports `wasi:cli/run` and `locket:keyvalue/watcher`.
struct NixCache;

impl run::Guest for NixCache {
    async fn run() -> std::result::Result<(), ()> {
        let error: nix_store::Error = match serve().await {
            Ok(()) => locket::Error::Retry("the listener ended".into()).into(),
            Err(error) => error,
        };
        eprintln!("cache stopped: {}", report(&error));
        Err(())
    }
}

impl watcher::Guest for NixCache {
    async fn on_set(_: Bucket, _: String, value: Vec<u8>) {
        if let Err(error) = retry("sweeping the cache", async || sweep(&value).await).await {
            eprintln!("cache not swept: {}", report(&error));
        }
    }

    async fn on_delete(_: Bucket, _: String) {}
}

/// Listens on the cache's address and serves each connection, each as a task of its own, until
/// the listener ends.
async fn serve() -> Result<()> {
    let cache: Cache = setting(PORT)?.parse()?;
    let contents = Rc::new(retry("opening the cache", async || Ok(Contents::open().await?)).await?);
    let mut listener = retry("listening", async || listen(cache)).await?;
    while let Some(tcp) = listener.accept().await {
        let contents = Rc::clone(&contents);
        wit_bindgen::spawn_local(async move {
            if let Err(error) = contents.serve(tcp).await {
                eprintln!("connection ended: {error}");
            }
        });
    }
    Ok(())
}

/// Listens on `cache`'s address. A port the grant does not name is refused for good; any other
/// failure may pass.
fn listen(cache: Cache) -> Result<Listener> {
    Listener::bind(cache.address()).map_err(|error| {
        let message = format!("{} unavailable: {error}", cache.address());
        let error = match error.0 {
            wasip3::sockets::types::ErrorCode::AccessDenied => locket::Error::Reject(message),
            _ => locket::Error::Retry(message),
        };
        error.into()
    })
}

/// Removes what no system of the declaration `value` encodes reaches.
async fn sweep(value: &[u8]) -> Result<()> {
    let signed: Signed = locket::decode(value)?;
    let declaration: Declaration = locket::decode(&signed.declaration)?;
    let systems = declaration
        .hosts
        .values()
        .filter_map(|host| host.system.as_ref());
    let (narinfos, nars) = (
        Topic::<Published>::open().await?,
        Container::open(&NAR).await?,
    );
    let held: BTreeMap<String, Narinfo> = narinfos
        .values()
        .await?
        .into_iter()
        .map(|published| -> Result<(String, Narinfo)> {
            Ok((published.hash, published.text.parse()?))
        })
        .collect::<Result<_>>()?;
    let objects: BTreeSet<String> = nars.names().await?.into_iter().collect();
    let removal = keep::removal(systems, &held, &objects);
    for hash in &removal.narinfos {
        narinfos.delete(hash).await?;
    }
    for nar in &removal.nars {
        nars.delete(nar).await?;
    }
    Ok(())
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

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`NixCache`].
mod bindings {
    #![allow(unsafe_code)]

    use super::NixCache;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nix-cache-component/nix-cache",
        with: {
            "locket:keyvalue/store@0.1.0": ::locket::guest::keyvalue::store,
            "locket:blobstore/types@0.1.0": ::locket::guest::blobstore::types,
            "locket:blobstore/container@0.1.0": ::locket::guest::blobstore::container,
            "locket:blobstore/blobstore@0.1.0": ::locket::guest::blobstore::blobstore,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:sockets/types@0.3.2": ::wasip3::sockets::types,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(NixCache with_types_in self);
}
