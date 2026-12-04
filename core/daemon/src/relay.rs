//! The host's credential held to the relay the newest `Declaration` states ([`follow`]).
//!
//! When the declared relay differs from the one the host's credential holds, the daemon writes
//! the credential again with the declared relay where its service manager loads it at start, and
//! ends, so the service manager starts it again on that relay. The seed, the names and the ids
//! stay: a host or a locket of another name is another host or locket, made anew.

use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use control::Folds;
use identity::{Credential, Host};
use tracing::info;

use crate::supervisor::until;

/// Waits until the newest `Declaration` of `folds` states a relay other than `credential`'s,
/// then writes at `path` the credential on the declared relay, and returns so the daemon ends
/// and its service manager starts it again on that relay.
///
/// # Errors
///
/// The credential failing to write, and a fold ending.
pub(crate) async fn follow(
    folds: &mut Folds,
    credential: &Credential<Host>,
    path: &Path,
) -> Result<()> {
    let held = credential.relay().cloned();
    let mut declared = None;
    until(folds, None, |folds| {
        let newest = folds.declaration();
        let stated = newest.map(|record| record.payload.relay());
        declared = stated
            .filter(|relay| *relay != held.as_ref())
            .map(Option::<&_>::cloned);
        declared.is_some()
    })
    .await?;
    let relay = declared.expect("the wait ends once the declaration states another relay");
    let rewritten = Credential::<Host>::try_from(credential.to_bytes().as_slice())?;
    let rewritten = rewritten.with_relay(relay.clone());
    identity::file::write(path, 0o600, |file| file.write_all(&rewritten.to_bytes()))
        .with_context(|| format!("failed to write the credential `{}`", path.display()))?;
    match &relay {
        Some(relay) => info!(%relay, "wrote credential on declared relay; restarting"),
        None => info!("wrote credential on n0's relays; restarting"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use control::{Declaration, Roles, Topology};
    use identity::{Names, RelayUrl, Root, SecretKey, Seed};
    use log::{Offset, Record};

    use super::*;
    use crate::supervisor::Ended;

    /// Returns the folds holding a declaration of one host, `dev-3`, on `relay`, which never
    /// change: a wait on them ends at once.
    fn folds(relay: Option<RelayUrl>) -> Folds {
        let host: identity::Name = "dev-3".parse().expect("a name");
        let id = Seed::<Root>::generate().child(&host).child(&host).id();
        let roles = Roles::new(vec![host.clone()]).expect("the roles");
        let topology = Topology::new(BTreeMap::from([(host, id)]), roles, Vec::new());
        let topology = topology.expect("a topology");
        let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
        let record = Record {
            offset: Offset::from(0),
            time: "2026-11-01T09:00:00Z".parse().expect("a time"),
            author: SecretKey::from_bytes(&[9; 32]).public(),
            payload: declaration.with_relay(relay),
        };
        Folds::of(
            Some(record),
            Default::default(),
            Default::default(),
            Default::default(),
        )
    }

    // A declaration stating another relay has the daemon write its credential on that relay, the
    // seed and names kept, and end; one stating the credential's relay leaves the credential and
    // waits, here for folds that never change.
    #[tokio::test]
    async fn a_declared_relay_rewrites_the_credential() {
        let root = Seed::<Root>::generate();
        let names = Names {
            locket: "dev".parse().expect("a name"),
            host: "dev-3".parse().expect("a name"),
        };
        let relay: RelayUrl = "https://relay.example.org".parse().expect("a URL");
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join(Credential::<Host>::NAME);
        let credential = || Credential::new(&root, names.clone(), &[], None);

        let waited = follow(&mut folds(None), &credential(), &path).await;
        let waited = waited.expect_err("the folds end");
        assert!(waited.downcast_ref::<Ended>().is_some(), "{waited:#}");
        assert!(!path.exists());

        let moved = follow(&mut folds(Some(relay.clone())), &credential(), &path).await;
        moved.expect("the credential is written");
        let written = Credential::<Host>::read(&path).expect("the credential");
        let minted = Credential::new(&root, names.clone(), &[], Some(relay));
        assert_eq!(written.to_bytes(), minted.to_bytes());
    }
}
