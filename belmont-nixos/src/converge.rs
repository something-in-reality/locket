//! The converge role — the pull half of the deploy plane: fold the deploy
//! topic to this host's newest instruction and switch whenever the running
//! generation differs from its closure. No offsets: boot replays to head,
//! and a kill mid-switch re-derives — the generation still differs, so the
//! idempotent switch runs again.

use std::path::Path;

use anyhow::{Context, Result};
use belmont_log::{Fold, Log};
use protocol::{DEPLOY, Deploy, Outcome, STATUS, Status, Topology};
use tracing::{Instrument, info, info_span, warn};

use crate::switch;

/// The folded state: the deploy topic reduced to this host's newest
/// instruction.
#[derive(Debug, PartialEq)]
struct State {
    /// This member's name — deploys naming anyone else fold to nothing.
    host: String,
    /// The newest Deploy naming this host, by log offset.
    newest: Option<(u64, Deploy)>,
}

impl State {
    fn new(host: &str) -> Self {
        Self {
            host: host.to_string(),
            newest: None,
        }
    }

    fn deploy(&mut self, deploy: Deploy, offset: u64) {
        if deploy.host == self.host && self.newest.as_ref().is_none_or(|(have, _)| offset > *have) {
            self.newest = Some((offset, deploy));
        }
    }

    /// The derivation: the switch due — the newest instruction whose closure
    /// is not the running generation. Matching, or no instruction: nothing.
    fn due(&self, running: Option<&Path>) -> Option<&Deploy> {
        let (_, deploy) = self.newest.as_ref()?;
        (running != Some(Path::new(&deploy.closure))).then_some(deploy)
    }
}

fn reduce(host: &str) -> Fold<State> {
    Fold::new(State::new(host)).on::<Deploy>(DEPLOY, |state: &mut State, fact| {
        state.deploy(fact.message, fact.offset)
    })
}

/// The address book: the topology the newest Deploy naming `host` carries,
/// derived from the fact by a bounded replay and never persisted. `None` is a
/// host nothing has deployed yet.
pub async fn topology(log: &Log, host: &str) -> Result<Option<Topology>> {
    Ok(reduce(host)
        .replay(log)
        .await?
        .newest
        .and_then(|(_, deploy)| deploy.topology))
}

/// Fold `host`'s deploys forever, converging at the head and after every
/// batch. `publisher` is Status's own connection — one handle serialises its
/// exchanges, and the fold's tail must not queue behind a publish.
pub async fn run(log: &Log, publisher: &Log, host: &str) -> Result<()> {
    info!(host = %host, "folding deploys");
    reduce(host)
        .follow(log, host, None, async |state: &mut State, _| {
            converge(publisher, state).await
        })
        .await
}

/// Enact the derivation: switch when due, publish the outcome. Nothing due
/// emits nothing — Status marks a switch, not a poll.
async fn converge(log: &Log, state: &State) -> Result<()> {
    let running = switch::current_generation();
    let Some(deploy) = state.due(running.as_deref()) else {
        return Ok(());
    };
    let span = info_span!("deploy", host = %deploy.host, closure = %deploy.closure);
    async {
        let status = attempt(deploy);
        match status.outcome() {
            Outcome::Switched => info!(detail = %status.detail, "converged"),
            _ => warn!(detail = %status.detail, "converge failed"),
        }
        log.publish(STATUS, &status)
            .await
            .context("publishing status")
    }
    .instrument(span)
    .await
}

/// One attempt at the instruction, always answered: the outcome — switched or
/// failed — is what rides the log.
fn attempt(deploy: &Deploy) -> Status {
    match switch::apply(Path::new(&deploy.closure)) {
        Ok(()) => Status::of(&deploy.host, &deploy.closure, Outcome::Switched, "switched"),
        Err(e) => Status::of(
            &deploy.host,
            &deploy.closure,
            Outcome::Failed,
            format!("{e:#}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use belmont_log::{At, ROOT_USER, fixture};
    use mesh::EndpointId;

    use super::*;

    fn deploy(host: &str, n: u8) -> Deploy {
        Deploy {
            host: host.into(),
            closure: format!("/nix/store/{n}-toplevel"),
            revision: format!("rev-{n}"),
            topology: None,
        }
    }

    /// Reversed and redelivered, with foreign hosts interleaved: the fold
    /// lands on the newest instruction naming this host.
    #[test]
    fn shuffled_replay_folds_to_the_newest_own_deploy() {
        let events = [
            (deploy("a", 1), 0),
            (deploy("b", 2), 1),
            (deploy("a", 3), 2),
            (deploy("b", 4), 3),
        ];

        let mut ordered = State::new("a");
        for (d, offset) in &events {
            ordered.deploy(d.clone(), *offset);
        }

        let mut shuffled = State::new("a");
        for (d, offset) in events.iter().rev().chain(&events) {
            shuffled.deploy(d.clone(), *offset);
        }

        assert_eq!(ordered, shuffled);
        let (_, newest) = ordered.newest.as_ref().unwrap();
        assert_eq!(newest.closure, "/nix/store/3-toplevel");
    }

    /// The switch derives only on difference: a running generation matching
    /// the newest closure owes nothing — and a kill mid-switch leaves them
    /// differing, so the derivation runs the switch again.
    #[test]
    fn a_switch_derives_only_on_difference() {
        let mut state = State::new("a");
        assert_eq!(state.due(None), None);

        state.deploy(deploy("a", 1), 0);
        assert_eq!(
            state.due(Some(Path::new("/nix/store/0-toplevel"))),
            Some(&deploy("a", 1))
        );
        assert_eq!(state.due(None), Some(&deploy("a", 1)));
        assert_eq!(state.due(Some(Path::new("/nix/store/1-toplevel"))), None);
    }

    /// A foreign host's deploy folds to nothing, whatever its offset.
    #[test]
    fn foreign_deploys_fold_to_nothing() {
        let mut state = State::new("a");
        state.deploy(deploy("b", 1), 7);
        assert_eq!(state.newest, None);
    }

    fn endpoint(n: u8) -> EndpointId {
        mesh::SecretKey::from_bytes(&[n; 32]).public()
    }

    /// The address book is the fact: against a real broker, the topology read
    /// back is the newest own Deploy's — not a foreign host's, not history's.
    #[tokio::test]
    async fn the_topology_is_the_newest_own_deploys() {
        let broker = fixture::Broker::start();
        let log = Log::open(
            At::Local(broker.addr.to_string()),
            ROOT_USER,
            fixture::Broker::CREDENTIAL,
        )
        .await
        .unwrap();

        assert_eq!(topology(&log, "a").await.unwrap(), None);

        for (host, n, object) in [
            ("a", 1, endpoint(2)),
            ("a", 2, endpoint(3)),
            ("b", 3, endpoint(4)),
        ] {
            log.publish(
                DEPLOY,
                &Deploy {
                    topology: Some(Topology::of(&[endpoint(1)], &[object])),
                    ..deploy(host, n)
                },
            )
            .await
            .unwrap();
        }

        let read = topology(&log, "a").await.unwrap().unwrap();
        assert_eq!(read.object_endpoints().unwrap(), vec![endpoint(3)]);
    }
}
