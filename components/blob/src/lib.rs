//! `blob`: content by hash.
//!
//! Handles `locket:blob@1` and `locket:pin@1` over files in its granted directory, `/state`: each
//! blob beside its post-order bao outboard, against which every range read is verified. Content
//! nothing pins is removed once [`GRACE`](locket::blob::GRACE) has passed, by sweeps that run a
//! few entries at a time on requests.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use locket::{Principal, Result, blob, pin};

use crate::store::{Store, Sweep};

mod outboard;
mod store;

locket::component! {
    "locket:blob/handler" => blobs,
    "locket:pin/handler" => pins,
}

/// The directory the store is in: the grant `state`.
const ROOT: &str = "/state";

thread_local! {
    /// The instance's sweep of the store.
    static SWEEP: RefCell<Sweep> = const { RefCell::new(Sweep::new()) };
}

/// Handles a request of `locket:blob@1`.
async fn blobs(principal: Principal, request: blob::Request) -> Result<blob::Response> {
    let (store, now) = (store()?, now());
    swept(store, now);
    Ok(match request {
        blob::Request::Begin => blob::Response::Upload(store.begin(&principal, now)?),
        blob::Request::Append { upload, offset, bytes } => {
            blob::Response::Size(store.append(&principal, upload, offset, &bytes)?)
        }
        blob::Request::Commit { upload, media_type } => {
            blob::Response::Blob(store.commit(&principal, upload, &media_type, now)?)
        }
        blob::Request::Stat(hash) => blob::Response::Stat(store.stat(hash)?),
        blob::Request::Read { hash, offset, len } => {
            blob::Response::Bytes(store.read(hash, offset, len)?)
        }
    })
}

/// Handles a request of `locket:pin@1`.
async fn pins(_principal: Principal, request: pin::Request) -> Result<()> {
    let (store, now) = (store()?, now());
    swept(store, now);
    match request {
        pin::Request::Pin(hashes) => store.pin(&hashes),
        pin::Request::Unpin(hashes) => store.unpin(&hashes, now),
    }
}

/// Returns the store, opened at the first request that finds it.
fn store() -> Result<&'static Store> {
    static STORE: OnceLock<Store> = OnceLock::new();
    if let Some(store) = STORE.get() {
        return Ok(store);
    }
    let store = Store::open(ROOT)?;
    Ok(STORE.get_or_init(|| store))
}

/// Advances the instance's sweep of `store` at `now`.
fn swept(store: &Store, now: u64) {
    SWEEP.with_borrow_mut(|sweep| store.sweep(sweep, now));
}

/// Returns the time from WASI's clock, in nanoseconds since the Unix epoch.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
}
