//! What the tests of a whole locket share: `log` and `blob` on each host, made with its kernel.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kernel::test::{Builder, EPOCH, Paused};
use locket::native;

/// Each host's `log` and `blob`, as the test locket makes them.
#[derive(Debug, Clone)]
pub(crate) struct Natives {
    logs: Arc<Mutex<BTreeMap<String, log::native::Component>>>,
    blobs: Arc<Mutex<BTreeMap<String, blob::Component>>>,
    /// How often each host's collector sweeps.
    collect: Duration,
}

impl Default for Natives {
    fn default() -> Natives {
        Natives::sweeping(blob::COLLECT)
    }
}

impl Natives {
    /// Returns the natives whose collectors sweep each `every`.
    pub(crate) fn sweeping(every: Duration) -> Natives {
        Natives {
            logs: Arc::default(),
            blobs: Arc::default(),
            collect: every,
        }
    }

    /// Returns `builder` with `log` on each of `hosts`, its store under `root`, and `blob` on
    /// every host, its store in memory holding the release.
    pub(crate) fn add(&self, builder: Builder, hosts: &[&str], root: &Path) -> Builder {
        let (logs, blobs, root) = (self.logs.clone(), self.blobs.clone(), root.to_owned());
        let (held, collect) = (self.logs.clone(), self.collect);
        builder
            .handler(hosts, native::log(), move |host, kernel| {
                let log = log::native::Component::new(kernel, root.join(host), now);
                lock(&logs).insert(host.to_owned(), log.clone());
                log
            })
            .blob(move |host, kernel, release| {
                let log = lock(&held)[host].log();
                let (blobs, host) = (blobs.clone(), host.to_owned());
                async move {
                    let (room, clock) = (blob::Room::Memory(u64::MAX), Paused::new(EPOCH));
                    let blob = blob::Component::open(kernel, log, room, clock, collect).await;
                    let blob = blob.expect("the store opens");
                    let released = blob.release(&release).await;
                    released.expect("the release is added");
                    lock(&blobs).insert(host, blob.clone());
                    blob
                }
            })
    }

    /// Returns each host's `log`.
    pub(crate) fn logs(&self) -> BTreeMap<String, log::native::Component> {
        lock(&self.logs).clone()
    }

    /// Returns each host's `blob`.
    #[allow(dead_code, reason = "a test file reads the stores, or does not")]
    pub(crate) fn blobs(&self) -> BTreeMap<String, blob::Component> {
        lock(&self.blobs).clone()
    }
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
