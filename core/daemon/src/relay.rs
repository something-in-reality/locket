//! The host's credential held to the relay the newest `Declaration` states ([`follow`]).
//!
//! A declaration of version 2 states the relay every endpoint of the locket homes on. When it
//! differs from the one the host's credential holds, the process writes the credential again with
//! the declared relay where its service manager loads it at start, and ends, so the service
//! manager starts it again on that relay. The seed, the names and the ids stay: a host or a locket
//! of another name is another host or locket, made anew. A declaration of version 1 states no
//! relay and changes nothing.

use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Credential, RelayUrl};
use protocol::Folds;
use tracing::info;

use crate::tasks::supervisor::{Restart, Task};

/// The task that holds the host's credential, at its path, to the relay the newest `Declaration`
/// states ([`follow`]).
#[derive(Debug)]
pub(crate) struct Follow {
    credential: Credential,
    path: PathBuf,
}

impl Follow {
    /// Returns the task that holds `credential`, which the service manager loads from `path`.
    pub(crate) fn new(credential: Credential, path: PathBuf) -> Self {
        Follow { credential, path }
    }
}

impl Task for Follow {
    const NAME: &'static str = "relay";
    const RESTART: Restart = Restart::No;

    /// Follows the declared relay ([`follow`]), whose end ends the process.
    async fn run(&mut self, folds: &mut Folds) -> Result<()> {
        match follow(folds, &self.credential, &self.path).await? {}
    }
}

/// Waits until the newest `Declaration` of `folds` states a relay other than `credential`'s,
/// then writes at `path` the credential on the declared relay and ends with the reason the
/// process ends, so its service manager starts it again on that relay.
///
/// # Errors
///
/// Always once it ends: the reason above, the credential failing to write, and a fold ending.
pub(crate) async fn follow(
    folds: &mut Folds,
    credential: &Credential,
    path: &Path,
) -> Result<Infallible> {
    let held = credential.relay().cloned();
    let mut declared = None;
    folds
        .wait_for(|folds| {
            let stated = folds
                .declaration()
                .and_then(|record| record.payload.relay());
            declared = stated
                .filter(|relay| *relay != held.as_ref())
                .map(|relay| relay.cloned());
            declared.is_some()
        })
        .await
        .context("declaration fold ended")?;
    let relay = declared.expect("the wait ends once the declaration states another relay");
    let rewritten = Credential::try_from(credential.to_bytes().as_slice())?;
    let rewritten = rewritten.with_relay(relay.clone());
    identity::file::write(path, 0o600, |file| file.write_all(&rewritten.to_bytes()))
        .with_context(|| format!("failed to write the credential `{}`", path.display()))?;
    let relay = Named(relay.as_ref());
    info!(%relay, "wrote credential on declared relay");
    bail!("restarting on the declared relay {relay}")
}

/// A relay as a message names it: its URL in backticks, or n0's relays.
struct Named<'a>(Option<&'a RelayUrl>);

impl std::fmt::Display for Named<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(url) => write!(f, "`{url}`"),
            None => f.write_str("of n0"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use identity::{Names, Root, SecretKey, Seed};
    use log::{Offset, Record};
    use protocol::{Declaration, Roles, Topology};
    use tokio::sync::watch;

    use super::*;

    /// Returns the folds holding a declaration of one host, `dev-3`, stating `relay` when
    /// `Some`, which never change: a wait on them ends at once.
    fn folds(relay: Option<Option<RelayUrl>>) -> Folds {
        let host: identity::Name = "dev-3".parse().expect("a name");
        let id = Seed::<Root>::generate().child(&host).child(&host).id();
        let roles = Roles::new(vec![host.clone()], vec![]).expect("the roles");
        let topology = Topology::new(BTreeMap::from([(host, id)]), roles).expect("a topology");
        let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
        let declaration = match relay {
            Some(relay) => declaration.with_relay(relay),
            None => declaration,
        };
        let record = Record {
            offset: Offset::from(0),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: SecretKey::from_bytes(&[9; 32]).public(),
            payload: declaration,
        };
        let (_, declarations) = watch::channel(Some(record));
        let (_, deploys) = watch::channel(Default::default());
        let (_, statuses) = watch::channel(Default::default());
        Folds::new(declarations, deploys, statuses)
    }

    // A declaration stating another relay has the process write its credential on that relay,
    // the seed and names kept, and end; one stating the credential's relay, or none, as version
    // 1 does, leaves the credential and waits, here for folds that never change.
    #[tokio::test]
    async fn a_declared_relay_rewrites_the_credential_and_ends_the_process() {
        let root = Seed::<Root>::generate();
        let names = Names {
            locket: "dev".parse().expect("a name"),
            host: "dev-3".parse().expect("a name"),
        };
        let relay: RelayUrl = "https://relay.example.org".parse().expect("a URL");
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join(Credential::NAME);
        let credential = || Credential::new(&root, names.clone(), None);

        for unchanged in [None, Some(None)] {
            let waited = follow(&mut folds(unchanged.clone()), &credential(), &path)
                .await
                .expect_err("the folds end");
            assert_eq!(
                waited.to_string(),
                "declaration fold ended",
                "{unchanged:?}"
            );
            assert!(!path.exists());
        }

        let ended = follow(&mut folds(Some(Some(relay.clone()))), &credential(), &path)
            .await
            .expect_err("the process ends");
        assert_eq!(
            ended.to_string(),
            "restarting on the declared relay `https://relay.example.org/`"
        );
        let written = Credential::read(&path).expect("the credential");
        let minted = Credential::new(&root, names.clone(), Some(relay));
        assert_eq!(written.to_bytes(), minted.to_bytes());
    }
}
