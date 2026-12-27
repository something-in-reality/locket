//! The system of the host.
//!
//! [`observe`] returns what the machine is, [`next`] decides what follows from it, and [`switch`]
//! does it and begins again. An interruption at any point is therefore a state like any other.

use std::{collections::BTreeMap, future::pending, path::Path, path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use locket_core::{
    Archive, Encrypted, Event, FailedUnit, HostName, Key, Log, Outcome, SecretKey, System, publish,
};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use super::{launchd, machine::Machine};

/// Whether launchd and nix-darwin take the place of systemd and NixOS.
const IS_MAC: bool = cfg!(target_os = "macos");

const RUNNING: &str = "/run/current-system";
const BOOTED: &str = "/run/booted-system";
const PROFILE: &str = "/nix/var/nix/profiles/system";
/// The profile of the last system that has booted successfully. Each profile in this directory has
/// boot entries.
const KEPT: &str = "/nix/var/nix/profiles/system-profiles/booted";

/// The files that a switch leaves if it ends before it has started all units, or an activation on
/// macOS before it has succeeded.
const INCOMPLETE: &[&str] = if IS_MAC {
    &["/var/lib/locket/activating"]
} else {
    // `switch-to-configuration` removes a list when the units in it have started.
    &["/run/nixos/start-list", "/run/nixos/restart-list", "/run/nixos/reload-list"]
};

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
    /// Whether the machine has booted the kernel, the initrd, the modules and the switch inhibitors
    /// of the wanted system.
    is_booted: bool,
    /// Whether the boot loader starts the wanted system next.
    is_next: bool,
    /// The attempts that each boot entry of the wanted system has left. A system that has started
    /// has an entry without a limit.
    entries: Vec<Option<u64>>,
    /// Whether the store has the wanted system.
    is_copied: bool,
    /// Whether the switch inhibitors of the running and the wanted system are the same.
    fits: bool,
    /// Whether no switch has ended before it had started all units.
    is_complete: bool,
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
    /// Makes it the system of the next boot.
    Boot,
    /// Switches to the system.
    Switch,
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
/// `wanted`. `last` is the last of the steps `Boot` and `Switch` that this configuration has led to.
fn next(state: &State, wanted: &str, last: &Step) -> Step {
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
    } else if state.running == wanted && state.is_next && state.is_complete {
        if state.is_booted { Step::End(Outcome::Switched) } else { reboot }
    } else if !state.is_copied {
        Step::Copy
    } else if !state.is_next && *last == Step::Boot {
        let reason = "the EFI variables name another boot entry: remove it with \
                      `bootctl set-preferred \"\"` and `bootctl set-default \"\"`";
        Step::End(Outcome::Failed(reason.into()))
    } else if !state.is_next {
        Step::Boot
    } else if !state.fits {
        reboot
    } else if *last == Step::Switch {
        Step::Fail
    } else {
        Step::Switch
    }
}

/// Returns the state of the machine in relation to the system `wanted`.
async fn observe(machine: &impl Machine, wanted: &str) -> Result<State> {
    // First, so that the rest is read after the end of a switch that has ended.
    let is_switching = is_switching(machine).await?;
    let mut is_booted = true;
    for part in ["kernel", "initrd", "kernel-modules", "switch-inhibitors"] {
        is_booted &= is_same(machine, part, BOOTED, wanted).await?;
    }
    let mut is_complete = true;
    for file in INCOMPLETE {
        is_complete &= machine.read(Path::new(file)).await?.is_none();
    }
    let entries = entries(machine, wanted).await?;
    Ok(State {
        running: target(machine, RUNNING).await?,
        booted: target(machine, BOOTED).await?,
        is_booted,
        is_next: entries.iter().any(|entry| entry["isDefault"] == true),
        entries: entries.iter().map(|entry| entry["triesLeft"].as_u64()).collect(),
        is_copied: machine.run("nix-store", &["--check-validity", wanted]).await.is_ok(),
        fits: is_same(machine, "switch-inhibitors", RUNNING, wanted).await?,
        is_complete,
        is_switching,
        is_used: is_used(machine).await,
    })
}

/// Returns whether two systems have the same `part`.
async fn is_same(machine: &impl Machine, part: &str, one: &str, other: &str) -> Result<bool> {
    if IS_MAC {
        return Ok(true);
    }
    let one = target(machine, &format!("{one}/{part}")).await?;
    Ok(one == target(machine, &format!("{other}/{part}")).await?)
}

/// Returns the path to which a link leads.
async fn target(machine: &impl Machine, link: &str) -> Result<String> {
    machine.run("readlink", &["--canonicalize-missing", link]).await
}

/// Returns the boot entries of `system`. On macOS, its profile is one that has started.
async fn entries(machine: &impl Machine, system: &str) -> Result<Vec<Value>> {
    if IS_MAC {
        return Ok(vec![json!({ "isDefault": target(machine, PROFILE).await? == system })]);
    }
    let entries = machine.run("bootctl", &["list", "--json=short"]).await?;
    let entries = serde_json::from_str::<Vec<Value>>(&entries)?.into_iter();
    let init = format!("init={system}/");
    let entries = entries.filter(|it| it["options"].as_str().is_some_and(|it| it.contains(&init)));
    Ok(entries.collect())
}

/// Returns whether `system` has booted successfully: then an entry of it has no limit.
async fn has_booted(machine: &impl Machine, system: &str) -> bool {
    // In emergency mode, `/boot` may not be mounted.
    let entries = logged(entries(machine, system).await).unwrap_or_default();
    entries.iter().any(|entry| entry["triesLeft"].is_null())
}

/// Keeps `system` in the store and among the boot entries until another one has booted successfully.
async fn keep(machine: &impl Machine, system: &str) -> Result<()> {
    machine.run("mkdir", &["--parents", "/nix/var/nix/profiles/system-profiles"]).await?;
    machine.run("nix-env", &["--profile", KEPT, "--set", system]).await?;
    Ok(())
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
    if IS_MAC {
        return false;
    }
    // Without `logind`, nobody can log in.
    let list = logged(machine.run("loginctl", &["list-sessions", "--json=short"]).await);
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
    let (mut last, mut is_announced) = (Step::Wait, false);
    let mut interval = Duration::from_secs(1);
    loop {
        let step = async {
            machine.write(&secrets(wanted), &serde_json::to_vec(&system.secrets)?).await?;
            let step = next(&observe(machine, wanted).await?, wanted, &last);
            match step {
                Step::Wait => sleep(Duration::from_secs(1)).await,
                Step::Copy => {
                    copy(machine, system, log).await.context("the system can't be copied")?;
                }
                Step::Boot => {
                    set_next_boot(machine, wanted, activate).await?;
                    last = Step::Boot;
                }
                Step::Switch => {
                    last = Step::Switch;
                    start_switch(machine, activate).await?;
                }
                // A host whose log is unavailable reboots nevertheless. The state is observed again
                // before the reboot, as a user can log in in the meantime.
                Step::Stay | Step::Reboot if !is_announced => {
                    let _ = timeout(Duration::from_secs(10), report(Outcome::Pending)).await;
                    is_announced = true;
                }
                Step::Stay => {
                    sleep(Duration::from_secs(10)).await;
                    is_announced = false;
                }
                Step::Reboot => {
                    systemctl(machine, &["reboot"]).await?;
                    pending::<()>().await;
                }
                Step::Fail => {
                    let messages = journal(machine, SWITCH).await;
                    return Ok(Some(Outcome::Failed(messages)));
                }
                Step::End(outcome) => {
                    start_secrets(machine, system).await;
                    return Ok(Some(outcome));
                }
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

/// Makes `wanted` the system of the next boot. `activate` is its program for this.
async fn set_next_boot(machine: &impl Machine, wanted: &str, activate: &str) -> Result<()> {
    if IS_MAC {
        return machine.run("nix-env", &["--profile", PROFILE, "--set", wanted]).await.map(drop);
    }
    let booted = target(machine, BOOTED).await?;
    if has_booted(machine, &booted).await {
        keep(machine, &booted).await?;
    }
    machine.run("nix-env", &["--profile", PROFILE, "--set", wanted]).await?;
    // The installer of the boot loader fails if an interrupted run has left it.
    let esp = machine.run("bootctl", &["--print-esp-path"]).await?;
    machine.run("rm", &["--force", &format!("{esp}/loader/loader.tmp")]).await?;
    machine.run(activate, &["boot"]).await?;
    Ok(())
}

/// Starts the switch to the system whose program for it is `activate`.
async fn start_switch(machine: &impl Machine, activate: &str) -> Result<()> {
    if IS_MAC {
        return launchd::switch(machine).await;
    }
    // The watch starts with the switch, as the switch can end in emergency mode, and
    // is of this release, as the daemon of the next one may not start.
    let watch = "--property=Wants=locket-connected.service";
    let unit = &*format!("--unit={SWITCH}");
    let run = ["--quiet", "--collect", "--wait", "--setenv=PATH", watch, unit];
    // `test` is `switch` without the boot loader.
    let run = [&run[..], &[activate, "test"]].concat();
    // It can fail although the system runs, because one of its units has failed.
    logged(machine.run("systemd-run", &run).await);
    Ok(())
}

/// Decrypts the secrets if the system ran before the host received them: then the unit has failed,
/// and the services that need it have not started.
async fn start_secrets(machine: &impl Machine, system: &System) {
    // On macOS, the activation decrypts them.
    if IS_MAC || system.secrets.is_empty() {
        return;
    }
    if systemctl(machine, &["is-active", "locket-secrets"]).await.is_err() {
        // The target is active, and its start starts each unit of it that is not, as in a switch.
        let start = "systemctl start locket-secrets && systemctl start --no-block default.target";
        // It continues if the daemon ends.
        let run = ["--quiet", "--collect", "--wait", "--setenv=PATH", "/bin/sh", "-c", start];
        logged(machine.run("systemd-run", &run).await);
    }
}

// r[host.connected]
/// Waits until the daemon has been connected after a boot or a switch, and keeps the system if the
/// machine has booted it.
///
/// # Errors
///
/// Returns an error if the host has to reboot: the daemon has not been connected within `limit`,
/// nobody is logged in, and the system has not booted successfully before or runs after a switch.
pub(crate) async fn watch(machine: &impl Machine, limit: Duration) -> Result<()> {
    let (mut system, mut changed, mut settled) = (String::new(), Instant::now(), Instant::now());
    loop {
        sleep(Duration::from_secs(1)).await;
        let running = logged(target(machine, RUNNING).await).unwrap_or_default();
        if running != system {
            (system, changed, settled) = (running, Instant::now(), Instant::now());
        }
        // Some switches never end.
        if changed.elapsed() < limit && logged(is_switching(machine).await) == Some(true) {
            settled = Instant::now();
        }
        // The daemon notices after up to 20 s that a switch has broken its connection.
        if settled.elapsed() < Duration::from_secs(30) {
            logged(machine.run("rm", &["--force", CONNECTED]).await);
            continue;
        }
        let is_booted = logged(target(machine, BOOTED).await).as_ref() == Some(&system);
        if let Ok(Some(_)) = machine.read(Path::new(CONNECTED)).await {
            settled = Instant::now();
            if is_booted {
                logged(keep(machine, &system).await);
            }
        } else if settled.elapsed() < limit || is_used(machine).await {
            continue;
        } else {
            ensure!(is_booted && has_booted(machine, &system).await, "not connected in {limit:?}");
        }
        // This is last, as a switch that begins does not start a watch that is running.
        if logged(is_switching(machine).await) == Some(false) {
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
        machine.write(&Path::new(DECRYPTED).join(name), &secret.decrypt(key)?).await?;
    }
    Ok(())
}

// r[host.units]
/// Publishes the units that have failed. An event keeps the reason of the first failure.
pub(crate) async fn publish_failed(machine: &impl Machine, host: &HostName, log: &impl Log) {
    let mut published = None;
    loop {
        sleep(Duration::from_secs(10)).await;
        let Some(units) = logged(failed_units(machine).await) else { continue };
        let units = Some(units);
        if units != published {
            let current = log.read(&[Key::of::<FailedUnit>(host)], None).await.events;
            let mut failures = BTreeMap::new();
            for unit in units.iter().flatten() {
                let id = format!("{host}/{unit}");
                let first = current.iter().find(|event| event.key.id() == id);
                let failure = match first.map(Event::decode) {
                    Some(Ok(Some(failure))) => failure,
                    _ => FailedUnit { reason: journal(machine, unit).await },
                };
                failures.insert(id, failure);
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

/// Returns the value, or logs the error.
fn logged<T>(result: Result<T>) -> Option<T> {
    result.inspect_err(|error| tracing::warn!("{error:#}")).ok()
}

async fn systemctl(machine: &impl Machine, arguments: &[&str]) -> Result<String> {
    machine.run("systemctl", arguments).await
}

/// Returns the last messages of the last run of a unit.
async fn journal(machine: &impl Machine, unit: &str) -> String {
    let (filter, file) = (format!("--unit={unit}"), format!("/var/log/{unit}.log"));
    let lines = if IS_MAC {
        machine.run("tail", &["-n", "20", &file]).await
    } else {
        let filter = [&filter, "--invocation=0", "--lines=20", "--output=cat"];
        machine.run("journalctl", &filter).await
    };
    match lines {
        Ok(lines) if lines.is_empty() => "no output".into(),
        Ok(lines) => lines,
        Err(error) => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, io, sync::Mutex};

    use locket_core::{Author, Position};
    use locket_log::{Store, storage};
    use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};

    use super::*;

    /// A machine with failed units, whose journal has something new at each call.
    #[derive(Default)]
    struct Failing {
        units: Mutex<BTreeSet<&'static str>>,
        calls: Mutex<u32>,
    }

    #[expect(clippy::unused_async_trait_impl, reason = "the trait has asynchronous functions")]
    impl Machine for Failing {
        async fn pipe(&self, program: &str, _: &[&str], _: impl AsyncRead) -> Result<String> {
            if program == "journalctl" {
                let mut calls = self.calls.lock().unwrap();
                *calls += 1;
                return Ok(format!("message {calls}"));
            }
            let units = self.units.lock().unwrap();
            let lines = units.iter().map(|unit| format!("{unit} loaded failed failed"));
            Ok(lines.collect::<Vec<_>>().join("\n"))
        }

        async fn read(&self, _: &Path) -> io::Result<Option<Vec<u8>>> {
            unreachable!()
        }

        async fn write(&self, _: &Path, _: &[u8]) -> io::Result<()> {
            unreachable!()
        }

        async fn connect(&self, _: &str) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
            Err::<DuplexStream, _>(io::ErrorKind::Unsupported.into())
        }
    }

    // r[host.units]
    #[cfg(not(target_os = "macos"))]
    #[tokio::test(start_paused = true)]
    async fn a_failed_unit_keeps_its_first_reason() {
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let host = "server".parse::<HostName>().unwrap();
        let log = store.log(Author::Host(host.clone()));
        let machine = Failing::default();
        // Each run is a daemon that has started again.
        let run = async |units: [&'static str; 2]| {
            *machine.units.lock().unwrap() = units.into();
            let daemon = publish_failed(&machine, &host, &log);
            assert!(timeout(Duration::from_secs(35), daemon).await.is_err());
        };
        let events = async || {
            let events = log.read(&[Key::of::<FailedUnit>("")], None).await.events;
            let value = |event: &Event| {
                let failure = event.decode::<FailedUnit>().unwrap().unwrap();
                (event.key.id().to_owned(), (event.position, failure.reason))
            };
            events.iter().map(value).collect::<BTreeMap<String, (Position, String)>>()
        };

        run(["a.service", "a.service"]).await;
        let first = events().await;
        assert_eq!(first["server/a.service"].1, "message 1");
        // While the daemon runs, another unit fails.
        let daemon = publish_failed(&machine, &host, &log);
        let fails = async {
            sleep(Duration::from_secs(15)).await;
            machine.units.lock().unwrap().insert("b.service");
            sleep(Duration::from_secs(15)).await;
        };
        tokio::select! { () = daemon => {}, () = fails => {} }
        let second = events().await;
        assert_eq!(second["server/a.service"], first["server/a.service"]);
        assert_eq!(second["server/b.service"].1, "message 2");

        run(["a.service", "b.service"]).await;
        assert_eq!(events().await, second);

        // A unit that has started in the meantime fails for the first time again.
        run(["b.service", "b.service"]).await;
        assert_eq!(events().await.len(), 1);
        run(["a.service", "b.service"]).await;
        assert_eq!(events().await["server/a.service"].1, "message 3");
        assert_eq!(events().await["server/b.service"], second["server/b.service"]);
    }

    // r[host.switch]
    #[test]
    fn each_state_has_one_step() {
        let new = State {
            running: "old".into(),
            booted: "old".into(),
            is_booted: true,
            is_next: false,
            entries: vec![],
            is_copied: false,
            fits: false,
            is_complete: true,
            is_switching: false,
            is_used: true,
        };
        let copied = State { is_copied: true, fits: true, ..new.clone() };
        let installed = State { is_next: true, entries: vec![Some(3)], ..copied.clone() };
        // The system runs after a switch, and has not booted yet.
        let runs = State { running: "new".into(), ..installed.clone() };
        let after = |last, state: &State| next(state, "new", &last);
        let next = |state: &State| after(Step::Wait, state);
        let came_back = |step| matches!(step, Step::End(Outcome::CameBack(_)));
        let failed = |step| matches!(step, Step::End(Outcome::Failed(_)));

        assert_eq!(next(&new), Step::Copy);
        assert_eq!(next(&copied), Step::Boot);
        assert_eq!(next(&installed), Step::Switch);
        assert_eq!(after(Step::Boot, &installed), Step::Switch);
        assert_eq!(after(Step::Switch, &installed), Step::Fail);
        assert_eq!(next(&State { is_switching: true, ..installed.clone() }), Step::Wait);
        assert_eq!(after(Step::Switch, &runs), Step::End(Outcome::Switched));

        // Another kernel or switch inhibitor needs a reboot, which waits for the users.
        let waits = State { fits: false, ..installed.clone() };
        assert_eq!(next(&waits), Step::Stay);
        assert_eq!(next(&State { is_used: false, ..waits }), Step::Reboot);
        assert_eq!(next(&State { is_booted: false, ..runs.clone() }), Step::Stay);

        // The boot loader starts another system, although this one has an entry or runs: an
        // interruption has kept `loader.conf`, or the user prefers another entry.
        for state in [&installed, &runs] {
            let other = State { is_next: false, ..state.clone() };
            assert_eq!(next(&other), Step::Boot);
            assert!(failed(after(Step::Boot, &other)));
        }

        // A switch has been interrupted before it had started all units.
        assert_eq!(next(&State { is_complete: false, ..runs.clone() }), Step::Switch);

        // An entry has no attempt left during the last attempt, and after it has failed.
        let boots = State { booted: "new".into(), entries: vec![Some(0)], ..runs.clone() };
        assert_eq!(next(&boots), Step::End(Outcome::Switched));
        assert_eq!(next(&State { entries: vec![Some(1)], ..installed.clone() }), Step::Switch);
        assert!(came_back(next(&State { entries: vec![None, Some(0)], ..installed })));
        assert!(failed(next(&State { entries: vec![Some(0)], ..runs })));
    }
}
