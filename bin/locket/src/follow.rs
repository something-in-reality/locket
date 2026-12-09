//! Following the hosts to a declaration: what is [`Observed`] of them on the log, each host's
//! [`progress`] toward running the declaration, and the [`verdict`] once each has arrived or
//! failed.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use anyhow::Result;
use kernel::Clock;
use schema::Name;
use schema::declaration::{Declaration, Host};
use schema::kernel::{State, Status};
use schema::nix::Switch;

use crate::Exit;
use crate::render::{self, Line, Mark};
use crate::send::newest;

/// How long the hosts are followed while none of them moves.
pub const QUIET: Duration = Duration::from_secs(600);

/// How often the log is read while the hosts are followed.
const POLL: Duration = Duration::from_millis(250);

/// What the log holds of the hosts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    /// What each host's kernel last published it runs, by host.
    pub statuses: BTreeMap<Name, Status>,
    /// The newest switch of each host.
    pub switches: BTreeMap<Name, Switch>,
}

/// Returns the progress of each host of `declaration` toward running it: [`Mark::Done`] where it
/// runs the declaration's serial, each of its components and its system;
/// [`Mark::Failed`] where its switch reverted; and else what it waits for.
pub fn progress(declaration: &Declaration, observed: &Observed) -> Vec<(Name, Line)> {
    let host = |(name, host): (&Name, &Host)| {
        (name.clone(), self::host(declaration, observed, name, host))
    };
    declaration.hosts.iter().map(host).collect()
}

/// Returns the progress of the host `name`.
fn host(declaration: &Declaration, observed: &Observed, name: &str, host: &Host) -> Line {
    let line = |mark, text: String| Line::new(mark, format!("{name}: {text}"));
    if let Some(system) = &host.system {
        match observed
            .switches
            .get(name)
            .filter(|switch| switch.system == *system)
        {
            None => return line(Mark::Working, format!("waiting to switch to {system}")),
            Some(switch) => match render::switch(switch) {
                (Mark::Done, _) => {}
                (mark, text) => return line(mark, text),
            },
        }
    }
    let serial = declaration.serial;
    let Some(status) = observed.statuses.get(name) else {
        return line(Mark::Working, "waiting for its kernel".into());
    };
    if status.serial != Some(serial) {
        return line(
            Mark::Working,
            format!("waiting for it to apply serial {serial}"),
        );
    }
    let placed = declaration
        .components
        .iter()
        .filter(|(_, component)| component.runs_on(name));
    for (component, _) in placed {
        let waiting = match status.components.get(component) {
            Some(State::Running) => continue,
            None => format!("waiting for `{component}`"),
            Some(State::Waiting(reason)) => format!("`{component}` is waiting: {reason}"),
            Some(State::Restarting(reason)) => format!("`{component}` is restarting: {reason}"),
        };
        return line(Mark::Working, waiting);
    }
    match host.system {
        Some(_) => line(Mark::Done, format!("runs serial {serial} and its system")),
        None => line(Mark::Done, format!("runs serial {serial}")),
    }
}

/// Returns how following ends once no host is on its way: failed where one failed, else
/// converged; `None` while one is on its way.
pub fn verdict(progress: &[(Name, Line)]) -> Option<Exit> {
    let marks = || progress.iter().map(|(_, line)| line.mark);
    if marks().any(|mark| mark == Mark::Working) {
        return None;
    }
    Some(if marks().any(|mark| mark == Mark::Failed) {
        Exit::Failed
    } else {
        Exit::Converged
    })
}

/// Returns what the log holds of each host of `declaration`.
///
/// # Errors
///
/// Returns the log's error.
pub(crate) async fn observe(
    log: &log::Log,
    declaration: &Declaration,
) -> Result<Observed, log::Error> {
    let mut observed = Observed::default();
    for host in declaration.hosts.keys() {
        if let Some((_, status)) = newest::<Status>(log, host).await? {
            observed.statuses.insert(host.clone(), status);
        }
        if let Some((_, switch)) = newest::<Switch>(log, host).await? {
            observed.switches.insert(host.clone(), switch);
        }
    }
    Ok(observed)
}

/// Follows the hosts of `declaration` on the log until each runs it or has failed, writing each
/// host's progress to `out` as it changes; unfinished once [`QUIET`] passes on `clock` with no
/// host moving.
///
/// # Errors
///
/// Returns the error of `out`.
pub(crate) async fn follow(
    log: &log::Log,
    declaration: &Declaration,
    clock: &dyn Clock,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let mut shown: BTreeMap<Name, Line> = BTreeMap::new();
    let mut moved = clock.monotonic();
    loop {
        if let Ok(observed) = observe(log, declaration).await {
            let progress = progress(declaration, &observed);
            for (host, line) in &progress {
                if shown.get(host) != Some(line) {
                    writeln!(out, "{line}")?;
                    shown.insert(host.clone(), line.clone());
                    moved = clock.monotonic();
                }
            }
            if let Some(exit) = verdict(&progress) {
                return Ok(exit);
            }
        }
        if clock.monotonic().saturating_sub(moved) > QUIET {
            return Ok(Exit::Unfinished);
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use schema::Hash;
    use schema::blob::Object;
    use schema::declaration::{Component, Grants, Platform, Source, World};
    use schema::nix::{Stage, StorePath};

    use super::*;

    fn system() -> StorePath {
        StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system".into())
    }

    /// Serial 2 of the host `exeter`, with a system, running `site`.
    fn declaration() -> Declaration {
        let site = Component {
            source: Source::Blob(Object {
                hash: Hash([1; 32]),
                size: 1,
            }),
            world: World::default(),
            hosts: vec![Name::from_static("exeter")],
            names: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        };
        let exeter = Host {
            id: iroh_base::SecretKey::from_bytes(&[1; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::X86_64Linux,
            system: Some(system()),
            machine: None,
            network: BTreeMap::new(),
        };
        Declaration {
            locket: Name::from_static("home"),
            serial: 2,
            hosts: BTreeMap::from([(Name::from_static("exeter"), exeter)]),
            stores: vec![Name::from_static("exeter")],
            edges: Vec::new(),
            components: BTreeMap::from([(Name::from_static("site"), site)]),
            topics: BTreeMap::new(),
        }
    }

    fn switch(stage: Stage) -> Switch {
        Switch {
            host: Name::from_static("exeter"),
            system: system(),
            stage,
        }
    }

    fn status(serial: u64, site: State) -> Status {
        Status {
            host: Name::from_static("exeter"),
            version: "1.0.0".into(),
            serial: Some(serial),
            components: BTreeMap::from([(Name::from_static("site"), site)]),
        }
    }

    // A host goes through its switch to its kernel's status, each step a line; it is done once
    // it runs its system, the declaration's serial and each component, and a reverted switch
    // fails it.
    #[test]
    fn a_host_is_followed_from_its_switch_to_its_components() {
        let declaration = declaration();
        let mut observed = Observed::default();
        let mut seen = String::new();
        let mut verdicts = Vec::new();
        let mut look = |observed: &Observed| {
            let progress = progress(&declaration, observed);
            seen.push_str(&format!(
                "{}\n",
                anstream::adapter::strip_str(&progress[0].1.to_string())
            ));
            verdicts.push(verdict(&progress));
        };
        look(&observed);
        observed
            .switches
            .insert(Name::from_static("exeter"), switch(Stage::Switching));
        look(&observed);
        observed
            .switches
            .insert(Name::from_static("exeter"), switch(Stage::Done(Ok(()))));
        look(&observed);
        observed
            .statuses
            .insert(Name::from_static("exeter"), status(1, State::Running));
        look(&observed);
        observed.statuses.insert(
            Name::from_static("exeter"),
            status(2, State::Waiting("its blob".into())),
        );
        look(&observed);
        observed
            .statuses
            .insert(Name::from_static("exeter"), status(2, State::Running));
        look(&observed);
        observed.switches.insert(
            Name::from_static("exeter"),
            switch(Stage::Done(Err("unit failed".into()))),
        );
        look(&observed);
        expect![[r#"
            … exeter: waiting to switch to /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system
            … exeter: switching to /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system
            … exeter: waiting for its kernel
            … exeter: waiting for it to apply serial 2
            … exeter: `site` is waiting: its blob
            ✓ exeter: runs serial 2 and its system
            ✗ exeter: its switch to /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system reverted: unit failed
        "#]]
        .assert_eq(&seen);
        assert_eq!(
            verdicts,
            [
                None,
                None,
                None,
                None,
                None,
                Some(Exit::Converged),
                Some(Exit::Failed)
            ]
        );
    }
}
