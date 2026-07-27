//! The converge role — the pull half of the deploy plane: fold the deploy
//! topic to this host's newest instruction and switch whenever the running
//! generation differs from its closure. No offsets: boot replays to head,
//! and a kill mid-switch re-derives — the generation still differs, so the
//! idempotent switch runs again.

use std::path::Path;

use anyhow::{Context, Result};
use event_log::{Cursor, Event, Log};
use futures_util::future::poll_immediate;
use futures_util::{StreamExt, pin_mut};
use palm::converge::protocol::{self, Deploy, Status};
use palm::converge::{activate, nix};
use tracing::{Instrument, info, info_span, warn};

/// The folded state: the deploy topic reduced to this host's newest
/// instruction.
#[derive(Debug, PartialEq)]
struct State {
    /// This member's roster name — deploys naming anyone else fold to nothing.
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

fn fold(state: &mut State, event: &Event) {
    if event.is::<Deploy>() {
        match event.decode::<Deploy>() {
            Ok(deploy) => state.deploy(deploy, event.offset),
            Err(e) => warn!(
                error = format!("{e:#}"),
                offset = event.offset,
                "skipping undecodable deploy"
            ),
        }
    }
}

/// Fold `host`'s deploys forever, converging after every fold; `host` is
/// this member's roster name.
pub async fn run(log: &Log, host: &str) -> Result<()> {
    let mut state = State::new(host);
    let events = log.replay(protocol::DEPLOY).await?;
    let from = events.last().map_or(0, |e| e.offset + 1);
    for event in &events {
        fold(&mut state, event);
    }
    info!(host = %host, "replayed to head; folding deploys");
    converge(log, &state).await?;
    let stream = log.consume(host, protocol::DEPLOY, Cursor::At(from))?;
    pin_mut!(stream);
    while let Some(event) = stream.next().await {
        fold(&mut state, &event.context("reading the deploy topic")?);
        // Drain what is already at hand before deriving: a batch folds
        // whole, so a Deploy superseded within it never switches.
        while let Some(Some(event)) = poll_immediate(stream.next()).await {
            fold(&mut state, &event.context("reading the deploy topic")?);
        }
        converge(log, &state).await?;
    }
    Ok(())
}

/// Enact the derivation: switch when due, publish the outcome. Nothing due
/// emits nothing — Status marks a switch, not a poll.
async fn converge(log: &Log, state: &State) -> Result<()> {
    let running = activate::current_generation();
    let Some(deploy) = state.due(running.as_deref()) else {
        return Ok(());
    };
    let span = info_span!("deploy", host = %deploy.host, closure = %deploy.closure);
    async {
        let status = switch(deploy);
        if status.ok {
            info!(detail = %status.detail, "converged");
        } else {
            warn!(detail = %status.detail, "converge failed");
        }
        log.publish(protocol::STATUS, &status)
            .await
            .context("publishing status")
    }
    .instrument(span)
    .await
}

fn switch(deploy: &Deploy) -> Status {
    let mut status = Status {
        host: deploy.host.clone(),
        closure: deploy.closure.clone(),
        ok: false,
        detail: String::new(),
    };
    match apply(Path::new(&deploy.closure)) {
        Ok(()) => {
            status.ok = true;
            status.detail = "switched".into();
        }
        Err(e) => status.detail = format!("{e:#}"),
    }
    status
}

/// The one switch: realise the closure, then activate it — a member's newest
/// deploy and an enrolling host's first closure take the same two steps.
pub(crate) fn apply(toplevel: &Path) -> Result<()> {
    nix::realise(toplevel)?;
    activate::activate(toplevel)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deploy(host: &str, n: u8) -> Deploy {
        Deploy {
            host: host.into(),
            closure: format!("/nix/store/{n}-toplevel"),
            rev: format!("rev-{n}"),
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
}
