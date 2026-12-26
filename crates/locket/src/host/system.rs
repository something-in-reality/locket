//! The system of the host.
//!
//! [`observe`] returns what the machine is, [`next`] decides what follows from it, and [`switch`]
//! does it and begins again. An interruption at any point is therefore a state like any other.

use std::{collections::BTreeMap, future::pending, path::Path, path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use locket_core::{Archive, Encrypted, Failed, HostName, Log, Outcome, SecretKey, System};
use serde_json::Value;
use tokio::time::{Instant, sleep, timeout};

use super::{launchd, machine::Machine, state::publish};

/// Whether launchd and nix-darwin take the place of systemd and NixOS.
const IS_MAC: bool = cfg!(target_os = "macos");

const RUNNING: &str = "/run/current-system";
const BOOTED: &str = if IS_MAC { PROFILE } else { "/run/booted-system" };
/// The system that starts at the next boot.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The profile that is set before a switch. On macOS, the job that activates the system sets
/// [`PROFILE`].
const NEXT: &str = if IS_MAC { "/nix/var/nix/profiles/locket" } else { PROFILE };

/// The unit that runs `switch-to-configuration`. It continues if the switch restarts the daemon.
const SWITCH: &str = "locket-switch";

/// The file that the daemon creates every 10 s while it is connected to another machine or a relay.
pub(crate) const CONNECTED: &str = "/run/locket/connected";

/// The directory with the encrypted secrets of each system, in a file with the name of its path.
const SECRETS: &str = "/var/lib/locket/secrets";

/// The directory with the secrets of the system that runs.
const DECRYPTED: &str = "/run/secrets";

/// What decides how the host comes to the system of its configuration.
#[derive(Clone, Debug)]
#[expect(clippy::struct_excessive_bools, reason = "each is a fact of its own")]
struct State {
    /// The path of the system that runs.
    running: String,
    /// The path of the system that the machine has booted.
    booted: String,
    /// The path of the system that starts at the next boot.
    profile: String,
    /// Whether the machine has booted the kernel, the initrd, the modules and the switch inhibitors
    /// of the profile.
    is_booted: bool,
    /// The attempts that each boot entry of the wanted system has left. A system that has started
    /// has an entry without a limit.
    entries: Vec<Option<u64>>,
    /// Whether the store has the wanted system.
    is_copied: bool,
    /// Whether the machine can switch to the wanted system without a reboot.
    fits: bool,
    /// Whether a switch is running.
    is_switching: bool,
    /// Whether a user has a session.
    is_used: bool,
}

/// What the host does next.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Waits for the end of a switch.
    Wait,
    /// Copies the system.
    Copy,
    /// Switches to the system.
    Switch,
    /// Makes it the system of the next boot.
    Boot,
    /// Publishes `pending`, and waits until nobody is logged in.
    Stay,
    /// Publishes `pending`, and reboots.
    Reboot,
    /// Publishes the messages of the switch, which has failed.
    Fail,
    /// Publishes the outcome.
    End(Outcome),
}

// r[host.switch]
/// Returns the step that follows from `state` for a host whose configuration has the system
/// `wanted`. `has_tried` is whether this configuration has led to a switch already.
fn next(state: &State, wanted: &str, has_tried: bool) -> Step {
    let is_next = state.profile == wanted && !state.entries.is_empty();
    // The entry of a system that is booting has no attempt left until the boot has succeeded.
    let has_failed = state.booted != wanted && state.entries.contains(&Some(0));
    let reboot = if state.is_used { Step::Stay } else { Step::Reboot };
    if state.is_switching {
        Step::Wait
    } else if has_failed && state.running == wanted {
        let reason = "the boot entry of the system has failed: the next start uses another system";
        Step::End(Outcome::Failed(reason.into()))
    } else if has_failed {
        Step::End(Outcome::CameBack("the system did not start".into()))
    } else if state.running == wanted && is_next {
        if state.is_booted { Step::End(Outcome::Switched) } else { reboot }
    } else if !state.is_copied {
        Step::Copy
    } else if is_next && !state.fits {
        reboot
    } else if has_tried {
        Step::Fail
    } else if state.fits {
        Step::Switch
    } else {
        Step::Boot
    }
}

/// Returns the state of the machine in relation to the system `wanted`.
async fn observe(machine: &impl Machine, wanted: &str) -> Result<State> {
    let running = target(machine, RUNNING).await?;
    let mut is_booted = true;
    for part in ["kernel", "initrd", "kernel-modules", "switch-inhibitors"] {
        let booted = target(machine, &format!("{BOOTED}/{part}")).await?;
        is_booted &= booted == target(machine, &format!("{PROFILE}/{part}")).await?;
    }
    let is_copied = machine.run("nix-store", &["--check-validity", wanted]).await.is_ok();
    let fits = is_copied && (running == wanted || fits(machine, wanted).await);
    Ok(State {
        running,
        booted: target(machine, BOOTED).await?,
        profile: target(machine, PROFILE).await?,
        is_booted,
        entries: entries(machine, wanted).await?,
        is_copied,
        fits,
        is_switching: is_switching(machine).await?,
        is_used: is_used(machine).await,
    })
}

/// Returns the path to which a link leads.
async fn target(machine: &impl Machine, link: &str) -> Result<String> {
    machine.run("readlink", &["--canonicalize-missing", link]).await
}

/// Returns whether the machine can switch to `system` without a reboot.
async fn fits(machine: &impl Machine, system: &str) -> bool {
    let activate = format!("{system}/bin/switch-to-configuration");
    IS_MAC || machine.run(&activate, &["check"]).await.is_ok()
}

/// Returns the attempts that each boot entry of `system` has left. On macOS, each system has one
/// without a limit.
async fn entries(machine: &impl Machine, system: &str) -> Result<Vec<Option<u64>>> {
    if IS_MAC {
        return Ok(vec![None]);
    }
    let entries = machine.run("bootctl", &["list", "--json=short"]).await?;
    let entries = serde_json::from_str::<Vec<Value>>(&entries)?.into_iter();
    let init = format!("init={system}/");
    let entries = entries.filter(|it| it["options"].as_str().is_some_and(|it| it.contains(&init)));
    Ok(entries.map(|entry| entry["triesLeft"].as_u64()).collect())
}

async fn is_switching(machine: &impl Machine) -> Result<bool> {
    if IS_MAC {
        return launchd::is_switching(machine).await;
    }
    let state = ["show", "--property=ActiveState", "--value", SWITCH];
    Ok(!matches!(&*systemctl(machine, &state).await?, "inactive" | "failed"))
}

/// Returns whether a user has a session. One that is closing has ended and left processes behind.
async fn is_used(machine: &impl Machine) -> bool {
    // Without `logind`, nobody can log in.
    let list = machine.run("loginctl", &["list-sessions", "--json=short"]).await;
    let list = serde_json::from_str::<Vec<Value>>(&list.unwrap_or_default()).unwrap_or_default();
    for session in list {
        let (id, class) = (session["session"].as_str(), session["class"].as_str());
        let state = ["show-session", "--property=State", "--value", id.unwrap_or_default()];
        if class.is_some_and(|class| class.starts_with("user"))
            && let Ok("active" | "online") = machine.run("loginctl", &state).await.as_deref()
        {
            return true;
        }
    }
    false
}

/// Brings the host to `system`, and passes each outcome to `report`.
///
/// It can be dropped at any point. If a step fails, it reports the first failure, and tries again.
pub(crate) async fn switch(
    machine: &impl Machine,
    system: &System,
    log: &impl Log,
    report: impl AsyncFn(Outcome),
) {
    let wanted = &*system.path.to_string_lossy();
    let activate = &*format!("{wanted}/bin/switch-to-configuration");
    let (mut has_tried, mut interval) = (false, Duration::from_secs(1));
    loop {
        let step = async {
            let secrets_file = serde_json::to_vec(&system.secrets)?;
            machine.write(&secrets(wanted), Some(&secrets_file)).await?;
            let step = next(&observe(machine, wanted).await?, wanted, has_tried);
            if matches!(step, Step::Stay | Step::Reboot) {
                // A host whose log is unavailable reboots nevertheless.
                let _ = timeout(Duration::from_secs(10), report(Outcome::Pending)).await;
            }
            if matches!(step, Step::Switch | Step::Boot) {
                machine.run("nix-env", &["--profile", NEXT, "--set", wanted]).await?;
            }
            match step {
                Step::Wait => sleep(Duration::from_secs(1)).await,
                Step::Copy => {
                    copy(machine, system, log).await.context("the system can't be copied")?;
                }
                Step::Switch => {
                    has_tried = true;
                    start_switch(machine, activate).await?;
                }
                Step::Boot => drop(machine.run(activate, &["boot"]).await?),
                Step::Stay => sleep(Duration::from_secs(10)).await,
                Step::Reboot => {
                    systemctl(machine, &["reboot"]).await?;
                    pending::<()>().await;
                }
                Step::Fail => {
                    let messages = journal(machine, "identifier", SWITCH).await;
                    return Ok(Some(Outcome::Failed(messages)));
                }
                Step::End(outcome) => return Ok(Some(outcome)),
            }
            anyhow::Ok(None)
        };
        match step.await {
            Ok(Some(outcome)) => return report(outcome).await,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!("{error:#}");
                if interval.as_secs() == 1 {
                    report(Outcome::Failed(format!("{error:#}"))).await;
                }
                sleep(interval).await;
                interval = (2 * interval).min(Duration::from_secs(100));
            }
        }
    }
}

/// Starts the switch to a system, whose program for it is `activate`.
async fn start_switch(machine: &impl Machine, activate: &str) -> Result<()> {
    if IS_MAC {
        return launchd::switch(machine).await;
    }
    // The watch starts first, as the switch can end in emergency mode, and with this release, as
    // the daemon of the next one may not start.
    systemctl(machine, &["start", "--no-block", "locket-connected"]).await?;
    let unit = &*format!("--unit={SWITCH}");
    let name = &*format!("--property=SyslogIdentifier={SWITCH}");
    let run = ["--quiet", "--collect", "--wait", "--setenv=PATH", unit, name, activate, "switch"];
    // It can fail although the system runs, because one of its units has failed.
    drop(machine.run("systemd-run", &run).await);
    Ok(())
}

// r[host.connected]
/// Waits until the daemon has been connected after a boot or a switch.
///
/// # Errors
///
/// Returns an error if the host has to reboot: the daemon has not been connected within `limit`,
/// nobody is logged in, and the system has not booted successfully before.
pub(crate) async fn watch(machine: &impl Machine, limit: Duration) -> Result<()> {
    let (mut system, mut changed, mut settled) = (String::new(), Instant::now(), Instant::now());
    loop {
        sleep(Duration::from_secs(1)).await;
        let running = target(machine, RUNNING).await.unwrap_or_default();
        if running != system {
            (system, changed, settled) = (running, Instant::now(), Instant::now());
        }
        let is_switching = is_switching(machine).await.unwrap_or_default();
        // Some switches never end.
        if is_switching && changed.elapsed() < limit {
            settled = Instant::now();
        }
        // The daemon notices after up to 20 s that a switch has broken its connection.
        if settled.elapsed() < Duration::from_secs(30) {
            drop(machine.write(Path::new(CONNECTED), None).await);
        } else if let Ok(Some(_)) = machine.read(Path::new(CONNECTED)).await {
            if !is_switching {
                return Ok(());
            }
            settled = Instant::now();
        } else if settled.elapsed() >= limit && !is_used(machine).await {
            // In emergency mode, `/boot` may not be mounted.
            let entries = entries(machine, &system).await.unwrap_or_default();
            ensure!(entries.contains(&None), "the host has not been connected for {limit:?}");
            return Ok(());
        }
    }
}

/// Copies the store paths of `system` to this host.
async fn copy(machine: &impl Machine, system: &System, log: &impl Log) -> Result<()> {
    let cached = system.cached.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>();
    let cached = cached.iter().map(AsRef::as_ref);
    let realise = ["--realise"].into_iter().chain(cached).collect::<Vec<_>>();
    machine.run("nix-store", &realise).await?;
    for Archive { path, contents } in &system.archives {
        let missing = || format!("the log has no archive of `{}`", path.display());
        let contents = log.load(*contents).await.with_context(missing)?;
        machine.pipe("nix-store", &["--import"], contents).await?;
    }
    Ok(())
}

/// Returns the file with the encrypted secrets of the system `path`.
fn secrets(path: &str) -> PathBuf {
    Path::new(SECRETS).join(path.rsplit('/').next().unwrap_or_default())
}

/// Writes the secrets of the system to which `link` leads into the directory `/run/secrets`.
pub(crate) async fn decrypt_secrets(
    machine: &impl Machine,
    key: &SecretKey,
    link: &str,
) -> Result<()> {
    let system = target(machine, link).await?;
    let file = machine.read(&secrets(&system)).await?;
    let file = file.with_context(|| format!("the secrets of `{system}` are missing"))?;
    for (name, secret) in serde_json::from_slice::<BTreeMap<String, Encrypted>>(&file)? {
        machine.write(&Path::new(DECRYPTED).join(name), Some(&*secret.decrypt(key)?)).await?;
    }
    Ok(())
}

// r[host.units]
/// Publishes the units that have failed.
pub(crate) async fn publish_failed(machine: &impl Machine, host: &HostName, log: &impl Log) {
    let mut published = None;
    loop {
        sleep(Duration::from_secs(10)).await;
        let Ok(units) = failed_units(machine).await.map(Some) else { continue };
        if units != published {
            let mut failures = BTreeMap::new();
            for unit in units.iter().flatten() {
                let reason = journal(machine, "unit", unit).await;
                failures.insert(format!("{host}/{unit}"), Failed { reason, event: None });
            }
            publish(log, &host.to_string(), failures).await;
            published = units;
        }
    }
}

async fn failed_units(machine: &impl Machine) -> Result<Vec<String>> {
    if IS_MAC {
        return launchd::failed(machine).await;
    }
    let list = ["list-units", "--state=failed", "--plain", "--no-legend", "--full"];
    let list = systemctl(machine, &list).await?;
    // The name is the first word of a line.
    Ok(list.lines().filter_map(|line| line.split(' ').next()).map(Into::into).collect())
}

async fn systemctl(machine: &impl Machine, arguments: &[&str]) -> Result<String> {
    machine.run("systemctl", arguments).await
}

/// Returns the last messages of a unit or a program.
async fn journal(machine: &impl Machine, field: &str, name: &str) -> String {
    let (filter, file) = (format!("--{field}={name}"), format!("/var/log/{name}.log"));
    let lines = if IS_MAC {
        machine.run("tail", &["-n", "20", &file]).await
    } else {
        machine.run("journalctl", &[&filter, "--lines=20", "--output=cat"]).await
    };
    lines.unwrap_or_else(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // r[host.switch]
    #[test]
    fn each_state_has_one_step() {
        let new = State {
            running: "old".into(),
            booted: "old".into(),
            profile: "old".into(),
            is_booted: true,
            entries: vec![],
            is_copied: false,
            fits: false,
            is_switching: false,
            is_used: true,
        };
        let copied = State { is_copied: true, fits: true, ..new.clone() };
        let inhibited = State { fits: false, ..copied.clone() };
        // The system runs after a switch, and has not booted yet.
        let runs = State {
            running: "new".into(),
            profile: "new".into(),
            entries: vec![Some(1)],
            ..copied.clone()
        };
        let next = |state: &State| next(state, "new", false);
        let came_back = |step| matches!(step, Step::End(Outcome::CameBack(_)));

        assert_eq!(next(&new), Step::Copy);
        assert_eq!(next(&copied), Step::Switch);
        assert_eq!(super::next(&copied, "new", true), Step::Fail);
        assert_eq!(next(&State { is_switching: true, ..copied.clone() }), Step::Wait);
        assert_eq!(next(&runs), Step::End(Outcome::Switched));

        // Another kernel or switch inhibitor needs a reboot, which waits for the users.
        assert_eq!(next(&inhibited), Step::Boot);
        let waits = State { profile: "new".into(), entries: vec![Some(1)], ..inhibited };
        assert_eq!(next(&waits), Step::Stay);
        assert_eq!(next(&State { is_used: false, ..waits }), Step::Reboot);
        assert_eq!(next(&State { is_booted: false, ..runs.clone() }), Step::Stay);

        // An entry has no attempt left during the first boot, and after it has failed.
        let boots = State { booted: "new".into(), entries: vec![Some(0)], ..runs.clone() };
        assert_eq!(next(&boots), Step::End(Outcome::Switched));
        assert!(came_back(next(&State { entries: vec![None, Some(0)], ..copied.clone() })));
        let failed = State { entries: vec![Some(0)], ..runs.clone() };
        assert!(matches!(next(&failed), Step::End(Outcome::Failed(_))));

        // The next boot has to start the system that runs.
        assert_eq!(next(&State { entries: vec![], ..runs.clone() }), Step::Switch);
        assert_eq!(next(&State { profile: "bad".into(), ..runs }), Step::Switch);
    }
}
