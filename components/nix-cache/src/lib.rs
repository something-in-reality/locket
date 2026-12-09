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
use locket::keyvalue::store::Bucket;
use locket::schema::Report;
use locket::schema::nix::{NAR, Narinfo as Published};
use locket::tcp::Listener;
use locket::{Container, Topic, open, setting};
use nix_store::cache::PORT;
use nix_store::reconcile::retry;
use nix_store::{Cache, Narinfo, Result};
use serve::Contents;

/// The component: it exports `wasi:cli/run` and `locket:keyvalue/watcher`.
struct NixCache;

impl run::Guest for NixCache {
    async fn run() -> std::result::Result<(), ()> {
        let error: nix_store::Error = match serve().await {
            Ok(()) => locket::schema::Error::Retry("the listener ended".into()).into(),
            Err(error) => error,
        };
        eprintln!("cache stopped: {}", Report::new(&error));
        Err(())
    }
}

impl watcher::Guest for NixCache {
    async fn on_set(_: Bucket, _: String, value: Vec<u8>) {
        if let Err(error) = retry("sweeping the cache", async || sweep(&value).await).await {
            eprintln!("cache not swept: {}", Report::new(&error));
        }
    }

    async fn on_delete(_: Bucket, _: String) {}
}

/// Listens on the cache's address and serves each connection, each as a task of its own, until
/// the listener ends.
async fn serve() -> Result<()> {
    let cache: Cache = setting(PORT)?;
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
            wasip3::sockets::types::ErrorCode::AccessDenied => {
                locket::schema::Error::Reject(message)
            }
            _ => locket::schema::Error::Retry(message),
        };
        error.into()
    })
}

/// Removes what no system of the declaration `value` encodes reaches, where the locket's key
/// signed it.
async fn sweep(value: &[u8]) -> Result<()> {
    let declaration = open(&locket::schema::decode(value)?)?;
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

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`NixCache`].
mod bindings {
    #![allow(unsafe_code)]

    use super::NixCache;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nix-cache-component/nix-cache",
        with: {
            "locket:keyvalue/store@0.1.0": ::locket::keyvalue::store,
            "locket:blobstore/types@0.1.0": ::locket::blobstore::types,
            "locket:blobstore/container@0.1.0": ::locket::blobstore::container,
            "locket:blobstore/blobstore@0.1.0": ::locket::blobstore::blobstore,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:sockets/types@0.3.2": ::wasip3::sockets::types,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(NixCache with_types_in self);
}
