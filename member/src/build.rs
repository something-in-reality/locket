//! The builder fold: the Build topic folds to the fleet's one target, the
//! Deploy topic to the set of deploy facts, and the work set is a derivation
//! — the target's lock names me builder, and a host lacks a Deploy for the
//! target's rev. No offsets: boot replays both topics to head, then folds
//! live; a crash re-derives and rebuilds only what is still missing.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result};
use event_log::{Cursor, Event, Log};
use futures_util::future::poll_immediate;
use futures_util::{StreamExt, pin_mut, stream};
use palm::HostName;
use palm::converge::protocol::{self, Build, Deploy};
use palm::converge::{self, nix};
use palm::lock::Lock;
use palm::repo::remote;
use tracing::{Instrument, info, info_span, warn};

use crate::store::{Store, ingest};

/// The folded state of the deploy plane, as the builder reads it.
#[derive(Debug, Default, PartialEq)]
struct State {
    /// The newest Build by log offset — the fleet's one target. A superseded
    /// Build is simply not the newest.
    target: Option<(u64, Build)>,
    /// Every (host, rev) a Deploy fact exists for — a set union, so any
    /// replay order and any redelivery converge.
    deployed: HashSet<(String, String)>,
}

impl State {
    fn build(&mut self, build: Build, offset: u64) {
        if self
            .target
            .as_ref()
            .is_none_or(|(newest, _)| offset > *newest)
        {
            self.target = Some((offset, build));
        }
    }

    fn deploy(&mut self, host: String, rev: String) {
        self.deployed.insert((host, rev));
    }

    fn target(&self) -> Option<&Build> {
        self.target.as_ref().map(|(_, build)| build)
    }

    /// The derivation: builder `me` owes exactly the hosts of the target's
    /// lock that lack a Deploy for the target's rev. A lock naming another
    /// builder derives nothing — the role is the fact's, never the running
    /// config's.
    fn work<'a>(
        &self,
        me: &str,
        builder: Option<&HostName>,
        hosts: impl IntoIterator<Item = &'a HostName>,
    ) -> Vec<&'a HostName> {
        let Some((_, target)) = &self.target else {
            return Vec::new();
        };
        if builder.map(HostName::as_str) != Some(me) {
            return Vec::new();
        }
        hosts
            .into_iter()
            .filter(|host| {
                !self
                    .deployed
                    .contains(&(host.as_str().to_owned(), target.rev.clone()))
            })
            .collect()
    }
}

fn fold(state: &mut State, event: &Event) {
    if event.is::<Build>() {
        match event.decode::<Build>() {
            Ok(build) => state.build(build, event.offset),
            Err(e) => warn!(
                error = format!("{e:#}"),
                offset = event.offset,
                "skipping undecodable build"
            ),
        }
    } else if event.is::<Deploy>() {
        match event.decode::<Deploy>() {
            Ok(deploy) => state.deploy(deploy.host, deploy.rev),
            Err(e) => warn!(
                error = format!("{e:#}"),
                offset = event.offset,
                "skipping undecodable deploy"
            ),
        }
    }
}

/// Fold the Build and Deploy topics forever, enacting the derived work set
/// after every fold. The builder sees its own Deploys come back and derives
/// an empty set — done is a log query, never a committed position.
pub async fn run(log: Log, host: String, store: Store) -> Result<()> {
    let mut state = State::default();
    // Replay to head before deriving any work: a fresh builder joining an
    // old cluster folds history in seconds and builds only the target.
    let builds = log.replay(protocol::BUILD).await?;
    let deploys = log.replay(protocol::DEPLOY).await?;
    let next = |events: &[Event]| events.last().map_or(0, |e| e.offset + 1);
    let (from_build, from_deploy) = (next(&builds), next(&deploys));
    for event in builds.iter().chain(&deploys) {
        fold(&mut state, event);
    }
    info!("replayed to head; folding live");

    let reader = format!("{host}-builder");
    let live = stream::select(
        log.consume(&reader, protocol::BUILD, Cursor::At(from_build))?,
        log.consume(&reader, protocol::DEPLOY, Cursor::At(from_deploy))?,
    );
    pin_mut!(live);
    loop {
        // A failed pass is reported, never fatal: the hosts stay underived
        // as missing and the next event re-derives them.
        if let Err(e) = enact(&log, &store, &host, &mut state).await {
            warn!(error = format!("{e:#}"), "build failed");
        }
        let event = match live.next().await {
            Some(event) => event.context("reading the build fold")?,
            None => return Ok(()),
        };
        fold(&mut state, &event);
        // Drain what is already at hand before deriving: a batch folds
        // whole, so a Build superseded within it never builds.
        while let Some(Some(event)) = poll_immediate(live.next()).await {
            fold(&mut state, &event.context("reading the build fold")?);
        }
    }
}

/// The builder's signing credential, delivered by palm every push.
const SIGNING_KEY: &str = "/var/lib/secrets/nix-signing.key";

/// Derive the work set from the fold and enact it: fetch the target's rev,
/// read its committed lock, build exactly the missing hosts.
async fn enact(log: &Log, store: &Store, me: &str, state: &mut State) -> Result<()> {
    let Some(build) = state.target().cloned() else {
        return Ok(());
    };
    let span = info_span!("build", rev = %remote::short(&build.rev));
    async {
        let (root, lock) = tokio::task::block_in_place(|| -> Result<_> {
            let root = remote::prefetch(&build.url, &build.rev)?;
            let path = root
                .join("clusters")
                .join(&build.cluster)
                .join("cluster.lock");
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            let lock: Lock = serde_json::from_str(&text).context("parsing the committed lock")?;
            Ok((root, lock))
        })?;

        let missing = state.work(me, lock.builder_host(), lock.hosts.keys());
        if missing.is_empty() {
            return Ok(());
        }
        let lock_path = root
            .join("clusters")
            .join(&build.cluster)
            .join("cluster.lock");
        // The plane's failure policy (converge::converged): each host is caught
        // and reported, the rest keep building, the pass fails naming the
        // casualties.
        let mut failed = Vec::new();
        let mut built = Vec::new();
        for host in missing {
            match enact_host(log, store, &root, &lock_path, &lock, host, &build.rev).await {
                // Fold the published Deploy in directly — its echo off the
                // log lands later and repeats the same fact.
                Ok(()) => built.push(host.as_str().to_owned()),
                Err(e) => {
                    warn!(host = %host, error = format!("{e:#}"), "failed");
                    failed.push(host.to_string());
                }
            }
        }
        for host in built {
            state.deploy(host, build.rev.clone());
        }
        converge::converged(&failed)
    }
    .instrument(span)
    .await
}

/// One host's build-and-publish: build the closure, sign it, ingest it into
/// the blob store, publish its facts, then its deploy instruction — a member
/// substituting through the face finds every fact already on the log.
async fn enact_host(
    log: &Log,
    store: &Store,
    root: &Path,
    lock_path: &Path,
    lock: &Lock,
    host: &HostName,
    rev: &str,
) -> Result<()> {
    let toplevel = tokio::task::block_in_place(|| -> Result<_> {
        let toplevel = nix::build(
            root,
            lock_path,
            host.as_str(),
            "toplevel",
            lock.jobs(),
            lock.cores(),
        )?;
        nix::sign(&toplevel, Path::new(SIGNING_KEY))?;
        Ok(toplevel)
    })?;
    let (facts, fresh) = ingest::closure(store, &toplevel).await?;
    for fact in &facts {
        log.publish(protocol::CLOSURE, fact).await?;
    }
    // The facts are on the log: a sweep's replay now sees them and grace
    // runs from their timestamps — the temp tags' in-flight duty is done.
    drop(fresh);
    if !facts.is_empty() {
        info!(host = %host, paths = facts.len(), "closure ingested, facts published");
    }
    log.publish(
        protocol::DEPLOY,
        &Deploy {
            host: host.as_str().to_string(),
            closure: toplevel.display().to_string(),
            rev: rev.to_string(),
        },
    )
    .await?;
    info!(host = %host, closure = %toplevel.display(), "built, published");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> HostName {
        HostName::try_from(s.to_string()).unwrap()
    }

    fn build(n: u8) -> Build {
        Build {
            cluster: "c".into(),
            url: "https://github.com/o/r".into(),
            rev: format!("rev-{n}"),
        }
    }

    fn deploy(host: &str, n: u8) -> Deploy {
        Deploy {
            host: host.into(),
            closure: format!("/nix/store/{n}-toplevel"),
            rev: format!("rev-{n}"),
        }
    }

    fn work(state: &State, me: &str, builder: &HostName, hosts: &[HostName]) -> Vec<String> {
        state
            .work(me, Some(builder), hosts)
            .into_iter()
            .map(|h| h.as_str().to_owned())
            .collect()
    }

    /// Reversed, rotated, and every event delivered twice: the fold must
    /// not notice.
    #[test]
    fn shuffled_replay_folds_to_the_same_state() {
        enum Ev {
            Build(Build, u64),
            Deploy(Deploy),
        }
        let events = vec![
            Ev::Build(build(1), 0),
            Ev::Deploy(deploy("a", 1)),
            Ev::Build(build(2), 1),
            Ev::Deploy(deploy("b", 1)),
            Ev::Deploy(deploy("a", 2)),
        ];
        let apply = |state: &mut State, ev: &Ev| match ev {
            Ev::Build(b, offset) => state.build(b.clone(), *offset),
            Ev::Deploy(d) => state.deploy(d.host.clone(), d.rev.clone()),
        };

        let mut ordered = State::default();
        for ev in &events {
            apply(&mut ordered, ev);
        }

        let mut disordered: Vec<&Ev> = events.iter().rev().collect();
        disordered.rotate_left(2);
        disordered.extend(events.iter());
        let mut shuffled = State::default();
        for ev in disordered {
            apply(&mut shuffled, ev);
        }

        assert_eq!(ordered, shuffled);
        assert_eq!(ordered.target().unwrap().rev, "rev-2");
    }

    /// Only the newest Build is the target: deploys satisfying it leave
    /// nothing to do, however unbuilt the superseded rev remains.
    #[test]
    fn a_superseded_build_derives_no_work() {
        let hosts = [name("a"), name("b")];
        let mut state = State::default();
        state.build(build(1), 0);
        state.build(build(2), 1);
        state.deploy("a".into(), "rev-2".into());
        state.deploy("b".into(), "rev-2".into());

        assert_eq!(state.target().unwrap().rev, "rev-2");
        assert!(work(&state, "b", &name("b"), &hosts).is_empty());
    }

    /// A lock naming another builder — or none — derives an empty work set.
    #[test]
    fn a_foreign_builder_derives_no_work() {
        let hosts = [name("a")];
        let mut state = State::default();
        state.build(build(1), 0);

        assert!(work(&state, "b", &name("c"), &hosts).is_empty());
        assert!(state.work("b", None, &hosts).is_empty());
        assert_eq!(work(&state, "c", &name("c"), &hosts), ["a"]);
    }

    /// The work set is exactly the unbuilt hosts: a Deploy for another rev
    /// does not count, and each published Deploy shrinks the set to empty.
    #[test]
    fn the_derivation_picks_exactly_the_missing_hosts() {
        let hosts = [name("a"), name("b"), name("c")];
        let mut state = State::default();
        state.build(build(1), 0);
        state.deploy("a".into(), "rev-1".into());
        state.deploy("b".into(), "rev-0".into());
        state.deploy("c".into(), "rev-1".into());

        assert_eq!(work(&state, "b", &name("b"), &hosts), ["b"]);
        state.deploy("b".into(), "rev-1".into());
        assert!(work(&state, "b", &name("b"), &hosts).is_empty());
    }

    /// An empty fold — no Build yet — owes nothing.
    #[test]
    fn no_target_derives_no_work() {
        let hosts = [name("a")];
        let state = State::default();
        assert!(work(&state, "a", &name("a"), &hosts).is_empty());
    }
}
