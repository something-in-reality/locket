//! [`Operator`]: the cluster as the operator reaches it: its locked declaration, and this
//! process's endpoint under one of the operator's keys.
//!
//! The cluster seed derives a fixed set of operator keys. Each process binds the first key no
//! other process on this machine holds: it holds an exclusive advisory lock on the key's file in
//! the user's runtime directory for its whole life, so several processes run at once.

use std::env;
use std::fmt::Display;
use std::fs::{File, TryLockError};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use identity::{Name, Root, SecretKey, Seed};
use iroh::Endpoint;
use iroh::endpoint::presets;
use iroh_mdns_address_lookup::MdnsAddressLookup;
use log::Log;

use crate::settings::Settings;

/// How long a host has to answer before `belmont` gives up on it.
pub(crate) const ANSWER: Duration = Duration::from_secs(15);

/// The cluster as the operator reaches it: its locked declaration, and this process's endpoint
/// under the operator key it holds.
#[derive(Debug)]
pub(crate) struct Operator {
    pub(crate) declaration: lock::Declaration,
    pub(crate) endpoint: Endpoint,
    /// The locked file that holds the key for this process.
    _held: File,
}

impl Operator {
    /// Opens the declaration `settings` names and reads the root seed, then binds as
    /// [`Operator::new`] binds.
    pub(crate) async fn open(settings: &Settings) -> Result<Operator> {
        let (_, dir) = settings.cluster()?;
        let declaration = lock::Declaration::open(&dir).with_context(|| {
            format!(
                "reading the declaration at {}; run `belmont lock` first",
                dir.display()
            )
        })?;
        Operator::new(declaration, &settings.root()?).await
    }

    /// Binds an endpoint under the first of the operator keys `root` derives for the cluster that
    /// no other process on this machine holds, with n0's relays and discovery and mDNS.
    pub(crate) async fn new(declaration: lock::Declaration, root: &Seed<Root>) -> Result<Operator> {
        let cluster = root.child(declaration.name());
        let (key, held) = hold(cluster.operator_keys(), &runtime())?;
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(key)
            .address_lookup(MdnsAddressLookup::builder())
            .bind()
            .await
            .context("binding the operator's endpoint")?;
        Ok(Operator {
            declaration,
            endpoint,
            _held: held,
        })
    }

    /// Returns the cluster's log, and the name of the host that holds it.
    pub(crate) fn log(&self) -> Result<(Log, Name)> {
        let topology = self.declaration.topology()?;
        let name = topology.roles().log.clone();
        let id = topology.hosts()[&name];
        Ok((Log::new(self.endpoint.clone(), id.into()), name))
    }
}

/// Awaits `future` for [`ANSWER`], and refuses with `host` named when it takes longer.
pub(crate) async fn answer<T>(host: impl Display, future: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(ANSWER, future)
        .await
        .map_err(|_| anyhow!("{host} did not answer within {} s", ANSWER.as_secs()))
}

/// Returns the first of `keys` whose file in `dir` this process locks, and the locked file.
fn hold<const N: usize>(keys: [SecretKey; N], dir: &Path) -> Result<(SecretKey, File)> {
    fs_err::create_dir_all(dir)?;
    for key in keys {
        let path = dir.join(format!("{}.lock", key.public()));
        let file = fs_err::File::create(&path)?.into_parts().0;
        match file.try_lock() {
            Ok(()) => return Ok((key, file)),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
    }
    bail!(
        "all {N} of the operator's endpoints are held by other belmont processes on this machine; \
         wait for one to end"
    )
}

/// Returns the directory of the operator's key files: `belmont` in `$XDG_RUNTIME_DIR`, else in
/// the temporary directory.
fn runtime() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|base| base.is_absolute())
        .unwrap_or_else(env::temp_dir)
        .join("belmont")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two processes' worth of holders: the first holds key 0, the second key 1, a third finds
    // none, and a key returns once its holder drops it.
    #[test]
    fn each_holder_takes_the_first_free_key() {
        let dir = tempfile::tempdir().expect("a directory");
        let keys = || [1, 2].map(|byte| SecretKey::from_bytes(&[byte; 32]));
        let [first, second] = keys().map(|key| key.public());

        let (key, one) = hold(keys(), dir.path()).expect("a free key");
        assert_eq!(key.public(), first);
        let (key, two) = hold(keys(), dir.path()).expect("a free key");
        assert_eq!(key.public(), second);
        let refused = hold(keys(), dir.path()).expect_err("every key held");
        assert!(refused.to_string().contains("all 2"), "{refused}");

        drop(one);
        let (key, _one) = hold(keys(), dir.path()).expect("the released key");
        assert_eq!(key.public(), first);
        drop(two);
    }
}
