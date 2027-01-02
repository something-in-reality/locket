//! The system of the host.
//!
//! [`switch`] publishes what the machine is, performs the step that the app `switch` publishes in
//! return, and begins again. An interruption at any point is therefore a state like any other.

use std::{
    collections::BTreeMap, future::pending, iter, path::Path, path::PathBuf, time::Duration,
};

use anyhow::{Context, Result, ensure};
use locket_core::{
    self as core, Archive, Batch, Encrypted, Entry, Event, FailedUnit, HostName, Log, Record,
    Running, SecretKey, Step, StepKind, System, load_into, publish,
};
use serde_json::{Value, json};
use tokio::{
    io::AsyncSeekExt,
    time::{Instant, sleep, timeout},
};

use super::{launchd, machine::Machine};
use crate::nix::Secret;

const RUNNING: &str = "/run/current-system";
const BOOTED: &str = "/run/booted-system";
const PROFILE: &str = "/nix/var/nix/profiles/system";
/// The profile of the last system that has booted successfully. Each profile in this directory has
/// boot entries.
const KEPT: &str = "/nix/var/nix/profiles/system-profiles/booted";

/// The files that a switch leaves if it ends before it has started all units, or an activation on
/// macOS before it has succeeded.
const INCOMPLETE: &[&str] = &[
    // `switch-to-configuration` removes a list when the units in it have started.
    "/run/nixos/start-list",
    "/run/nixos/restart-list",
    "/run/nixos/reload-list",
    "/var/lib/locket/activating",
];

/// The unit that runs `switch-to-configuration`. It continues if the switch restarts the daemon.
const SWITCH: &str = "locket-switch";

/// The file that the daemon creates every 10 s while it is connected to another machine or a relay.
pub(crate) const CONNECTED: &str = "/run/locket/connected";

/// The directory with the encrypted secrets of each system, in a file with the name of its path.
const SECRETS: &str = "/var/lib/locket/secrets";

/// The directory with the secrets of the system that runs.
const DECRYPTED: &str = "/run/secrets";

/// The bytes that an event has of what a program has printed.
const PRINTED: usize = 64 << 10;

/// The parts of a system that only a boot replaces. The last one is that of a switch, too.
pub(crate) const PARTS: [&str; 4] = ["kernel", "initrd", "kernel-modules", "switch-inhibitors"];

/// Compares the machine with `system`. What can't be read is not the case, and the step that needs it
/// fails with the reason.
async fn observe(machine: &impl Machine, key: &SecretKey, system: &System) -> (Entry, Running) {
    let wanted = &*system.path.to_string_lossy();
    // First, so that the rest is read after the end of a switch that has ended.
    let is_switching = logged(is_switching(machine).await).unwrap_or_default();
    let entries = logged(entries(machine, wanted).await).unwrap_or_default();
    let mut runs = is_target(machine, RUNNING, wanted).await;
    for file in INCOMPLETE {
        runs &= matches!(machine.read(Path::new(file)).await, Ok(None));
    }
    for (name, secret) in &system.secrets {
        let decrypted = machine.read(&Path::new(DECRYPTED).join(name)).await.ok().flatten();
        runs &= secret.decrypt(key).is_ok_and(|secret| decrypted.as_ref() == Some(&*secret));
    }
    let mut fits = is_same(machine, PARTS[3], RUNNING, wanted).await;
    if runs {
        for part in PARTS {
            fits &= is_same(machine, part, BOOTED, wanted).await;
        }
    }
    let stored = machine.read(&secrets(wanted)).await.ok().flatten();
    let is_copied = stored == serde_json::to_vec(&system.secrets).ok()
        && logged(has(machine, wanted).await) == Some(true);
    // The entry of a system that is booting has no attempt left until the boot has succeeded.
    let has_failed = entries.iter().any(|entry| entry["triesLeft"] == 0);
    let entry = if has_failed && !is_target(machine, BOOTED, wanted).await {
        Entry::Failed
    } else if !is_copied {
        Entry::Missing
    } else if entries.iter().any(|entry| entry["isDefault"] == true) {
        Entry::Next
    } else {
        Entry::Stored
    };
    let running = match (is_switching, fits) {
        (true, _) => Running::Switching,
        (_, true) if runs => Running::Wanted,
        (_, true) => Running::Switchable,
        // Last, as a reboot follows from it.
        _ if is_used(machine).await => Running::InUse,
        _ => Running::NeedsReboot,
    };
    (entry, running)
}

/// Returns whether two systems have the same `part`.
async fn is_same(machine: &impl Machine, part: &str, one: &str, other: &str) -> bool {
    let other = logged(target(machine, &format!("{other}/{part}")).await);
    machine.is_mac()
        || is_target(machine, &format!("{one}/{part}"), &other.unwrap_or_default()).await
}

/// Returns whether a link leads to `path`.
async fn is_target(machine: &impl Machine, link: &str, path: &str) -> bool {
    logged(target(machine, link).await).is_some_and(|target| target == path)
}

/// Returns the path to which a link leads.
async fn target(machine: &impl Machine, link: &str) -> Result<String> {
    machine.run("readlink", &["--canonicalize-missing", link]).await
}

/// Returns whether the store has a path and its closure.
async fn has(machine: &impl Machine, path: &str) -> Result<bool> {
    let check = ["--check-validity", "--print-invalid", path];
    Ok(machine.run("nix-store", &check).await?.is_empty())
}

/// Lets a profile lead to a path. The store keeps the paths of its generations.
async fn set_profile(machine: &impl Machine, profile: &str, path: &str) -> Result<()> {
    let (directory, _) = profile.rsplit_once('/').unwrap_or_default();
    machine.run("mkdir", &["-p", directory]).await?;
    machine.run("nix-env", &["--profile", profile, "--set", path]).await.map(drop)
}

/// Returns the boot entries of `system`. On macOS, its profile is one that has started.
async fn entries(machine: &impl Machine, system: &str) -> Result<Vec<Value>> {
    if machine.is_mac() {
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

async fn is_switching(machine: &impl Machine) -> Result<bool> {
    if machine.is_mac() {
        return launchd::is_switching(machine).await;
    }
    let state = ["show", "--property=ActiveState", "--value", SWITCH];
    Ok(!matches!(&*systemctl(machine, &state).await?, "inactive" | "failed"))
}

/// Returns whether a user has a session. One that is closing has ended and left processes behind.
async fn is_used(machine: &impl Machine) -> bool {
    if machine.is_mac() {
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

// r[host.switch]
/// Brings the host to `system`, that of the configuration `number`. It does not return.
///
/// It can be dropped at any point. A step that fails is repeated while no other follows, and its
/// first error is published.
pub(crate) async fn switch(
    machine: &impl Machine,
    key: &SecretKey,
    host: &HostName,
    number: u64,
    system: &System,
    log: &impl Log,
) {
    let keys = [core::Machine::key(host), Step::key(host)];
    let (mut tried, mut error) = (None, None);
    let mut interval = Duration::from_secs(1);
    loop {
        let page = log.read(&keys, None).await;
        let published = page.events.iter().find(|event| event.key == keys[0]);
        let step = page.events.iter().find_map(|event| event.decode::<Step>().ok()?);
        // After the reply of the log, which can take long.
        let (entry, running) = observe(machine, key, system).await;
        if running == Running::Switchable && tried == Some(StepKind::Switch) {
            error = Some(journal(machine, SWITCH).await);
        }
        let reason = error.as_deref().map(end);
        let observed = core::Machine { number, entry, running, tried, error: reason };
        let published = published.filter(|event| event.decode() == Ok(Some(observed.clone())));
        let Some(published) = published else {
            let mut batch = Batch::after(page.position);
            batch.publish(host, Some(&observed));
            // On a conflict, the machine is compared again with what the log has now.
            let _ = log.append(batch).await;
            continue;
        };
        // r[step.current]
        let Some(step) = step.filter(|step| published.position == step.machine.into()) else {
            // The end of a switch or of a session changes the machine without a step.
            let limit = match running {
                Running::Switching => Duration::from_secs(1),
                Running::InUse => Duration::from_secs(10),
                _ => Duration::MAX,
            };
            let _ = timeout(limit, log.read(&keys[1..], Some(page.position))).await;
            continue;
        };
        match perform(machine, system, log, step.kind).await {
            Ok(()) => (tried, error, interval) = (Some(step.kind), None, Duration::from_secs(1)),
            Err(reason) => {
                tracing::warn!("{reason:#}");
                error.get_or_insert(format!("{reason:#}"));
                sleep(interval).await;
                interval = (2 * interval).min(Duration::from_secs(100));
            }
        }
    }
}

// r[step.system]
/// Performs a step to `system`.
async fn perform(
    machine: &impl Machine,
    system: &System,
    log: &impl Log,
    step: StepKind,
) -> Result<()> {
    let wanted = &*system.path.to_string_lossy();
    let activate = &*format!("{wanted}/bin/switch-to-configuration");
    match step {
        StepKind::Copy => copy(machine, system, log).await.context("the system can't be copied"),
        StepKind::Boot => set_next_boot(machine, wanted, activate).await,
        StepKind::Switch => start_switch(machine, activate).await,
        StepKind::Reboot => {
            systemctl(machine, &["reboot"]).await?;
            pending().await
        }
    }
}

/// Makes `wanted` the system of the next boot. `activate` is its program for this.
pub(crate) async fn set_next_boot(
    machine: &impl Machine,
    wanted: &str,
    activate: &str,
) -> Result<()> {
    if machine.is_mac() {
        return set_profile(machine, PROFILE, wanted).await;
    }
    let booted = target(machine, BOOTED).await?;
    let has_booted = has_booted(machine, &booted).await;
    if has_booted {
        set_profile(machine, KEPT, &booted).await?;
    }
    set_profile(machine, PROFILE, wanted).await?;
    // The installer of the boot loader fails if an interrupted run has left it.
    let esp = machine.run("bootctl", &["--print-esp-path"]).await?;
    machine.run("rm", &["--force", &format!("{esp}/loader/loader.tmp")]).await?;
    machine.run(activate, &["boot"]).await?;
    if has_booted {
        // The installer limits the attempts of each new entry, also of a system that has booted.
        for entry in entries(machine, &booted).await? {
            if let (Some(path), Some(id)) = (entry["path"].as_str(), entry["id"].as_str())
                && !entry["triesLeft"].is_null()
            {
                let unlimited = Path::new(path).with_file_name(id);
                machine.run("mv", &[path, &unlimited.to_string_lossy()]).await?;
            }
        }
    }
    Ok(())
}

/// Starts the switch to the system whose program for it is `activate`.
async fn start_switch(machine: &impl Machine, activate: &str) -> Result<()> {
    if machine.is_mac() {
        return launchd::switch(machine).await;
    }
    // The watch starts with the switch, as the switch can end in emergency mode, and
    // is of this release, as the daemon of the next one may not start.
    let watch = "--property=Wants=locket-connected.service";
    let unit = &*format!("--unit={SWITCH}");
    let mut run = vec!["--quiet", "--collect", "--wait", "--setenv=PATH", watch, unit];
    if systemctl(machine, &["is-active", "default.target"]).await.is_err() {
        // A switch starts what the targets want that are active when it begins. During a boot these
        // two are not, and it would wait for the end of the boot if it started them.
        run.push(
            "--property=ExecStopPost=/run/current-system/sw/bin/systemctl start --no-block \
             multi-user.target default.target",
        );
    }
    // `test` is `switch` without the boot loader.
    run.extend([activate, "test"]);
    // It can fail although the system runs, because one of its units has failed.
    logged(machine.run("systemd-run", &run).await);
    Ok(())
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
        // A switch can break the network a while after it has ended.
        if settled.elapsed() < Duration::from_secs(30) {
            logged(machine.run("rm", &["--force", CONNECTED]).await);
            continue;
        }
        let is_booted = logged(target(machine, BOOTED).await).as_ref() == Some(&system);
        if let Ok(Some(_)) = machine.read(Path::new(CONNECTED)).await {
            settled = Instant::now();
            if is_booted {
                logged(set_profile(machine, KEPT, &system).await);
            }
        } else if settled.elapsed() < limit || is_used(machine).await {
            continue;
        } else {
            ensure!(is_booted && has_booted(machine, &system).await, "not connected in {limit:?}");
        }
        // A switch can have ended since this has read the system. What is checked last is whether
        // one runs, as a switch that begins does not start a watch that is running.
        let is_same = is_target(machine, RUNNING, &system).await;
        if is_same && logged(is_switching(machine).await) == Some(false) {
            return Ok(());
        }
    }
}

/// Copies the secrets and the store paths of `system` to this host.
async fn copy(machine: &impl Machine, system: &System, log: &impl Log) -> Result<()> {
    let wanted = &*system.path.to_string_lossy();
    machine.write(&secrets(wanted), &serde_json::to_vec(&system.secrets)?, None).await?;
    if has(machine, wanted).await? {
        return Ok(());
    }
    // Nix copies them and their closures from the public caches.
    let cached = system.cached.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>();
    let realise = iter::once("--realise").chain(cached.iter().map(AsRef::as_ref));
    machine.run("nix-store", &realise.collect::<Vec<_>>()).await?;
    for Archive { path, contents } in &system.archives {
        let missing = || format!("the log has no archive of `{}`", path.display());
        // Nix keeps what it has imported before its input fails, so the archive is loaded first.
        let file = load_into(log, *contents, || machine.temporary()).await?;
        let mut file = file.with_context(missing)?;
        file.rewind().await?;
        machine.import(file).await?;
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
    let missing = || format!("the secrets of `{system}` are missing");
    let encrypted = machine.read(&secrets(&system)).await?.with_context(missing)?;
    let encrypted = serde_json::from_slice::<BTreeMap<String, Encrypted>>(&encrypted)?;
    let declared = machine.read(&Path::new(&system).join("etc/locket/secrets.json")).await?;
    let declared =
        serde_json::from_slice::<BTreeMap<PathBuf, Secret>>(&declared.with_context(missing)?)?;
    for (name, secret) in &encrypted {
        let name = Path::new(name);
        let owner = &declared.get(name).with_context(missing)?.owner;
        machine.write(&Path::new(DECRYPTED).join(name), &secret.decrypt(key)?, Some(owner)).await?;
    }
    // r[secret.declared]
    for file in machine.run("find", &[DECRYPTED, "-type", "f"]).await?.lines() {
        let name = Path::new(file).strip_prefix(DECRYPTED)?;
        if !declared.contains_key(name) {
            machine.run("rm", &["--force", file]).await?;
        }
    }
    Ok(())
}

// r[host.units]
/// Publishes the units that have failed. An event keeps the reason of the first failure.
pub(crate) async fn publish_failed(machine: &impl Machine, host: &HostName, log: &impl Log) {
    loop {
        sleep(Duration::from_secs(10)).await;
        let Some(units) = logged(failed_units(machine).await) else { continue };
        let current = log.read(&[FailedUnit::key(host)], None).await.events;
        let mut failures = BTreeMap::new();
        for unit in units {
            let id = format!("{host}/{unit}");
            let first = current.iter().find(|event| event.key.id() == id);
            let failure = match first.map(Event::decode) {
                Some(Ok(Some(failure))) => failure,
                _ => FailedUnit { reason: end(&journal(machine, &unit).await) },
            };
            failures.insert(id, failure);
        }
        publish(log, &host.to_string(), failures).await;
    }
}

/// Returns the end of what a program has printed, which an event can contain.
fn end(printed: &str) -> String {
    printed[printed.ceil_char_boundary(printed.len().saturating_sub(PRINTED))..].into()
}

async fn failed_units(machine: &impl Machine) -> Result<Vec<String>> {
    if machine.is_mac() {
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
    let lines = async {
        if machine.is_mac() {
            return machine.run("tail", &["-n", "20", &format!("/var/log/{unit}.log")]).await;
        }
        let unit = format!("--unit={unit}");
        // journald stores what a program prints right before its end without the invocation if the
        // unit has ended by then. So the invocation says only when the run began.
        let first = [&unit, "--invocation=0", "--lines=+1", "--output=short-unix"];
        let first = machine.run("journalctl", &first).await?;
        let Some((time, _)) = first.split_once(' ') else { return Ok(String::new()) };
        let since = format!("--since=@{time}");
        machine.run("journalctl", &[&unit, &since, "--lines=20", "--output=cat"]).await
    };
    match lines.await {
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
    use tokio::io::AsyncRead;

    use super::*;

    /// A machine with failed units, whose journal has something new at each call.
    #[derive(Default)]
    struct Failing {
        units: Mutex<BTreeSet<&'static str>>,
        /// What the journal has before the last message.
        messages: String,
        calls: Mutex<u32>,
    }

    #[expect(clippy::unused_async_trait_impl, reason = "the trait has asynchronous functions")]
    impl Machine for Failing {
        async fn run(&self, program: &str, arguments: &[&str]) -> Result<String> {
            if program == "journalctl" && arguments.contains(&"--invocation=0") {
                return Ok("17.5 server systemd[1]: Starting a.service...".into());
            } else if program == "journalctl" {
                assert!(arguments.contains(&"--since=@17.5"), "{arguments:?}");
                let mut calls = self.calls.lock().unwrap();
                *calls += 1;
                return Ok(format!("{}message {calls}", self.messages));
            }
            let units = self.units.lock().unwrap();
            let lines = units.iter().map(|unit| format!("{unit} loaded failed failed"));
            Ok(lines.collect::<Vec<_>>().join("\n"))
        }

        async fn import(&self, _: impl AsyncRead) -> Result<()> {
            unreachable!()
        }

        async fn read(&self, _: &Path) -> io::Result<Option<Vec<u8>>> {
            unreachable!()
        }

        async fn write(&self, _: &Path, _: &[u8], _: Option<&str>) -> io::Result<()> {
            unreachable!()
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test(start_paused = true)]
    async fn the_reason_of_a_failure_is_the_end_of_the_journal() {
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let host = "server".parse::<HostName>().unwrap();
        let log = store.log(Author::Host(host.clone()));
        let messages = "é".repeat(1 << 20);
        let machine =
            Failing { units: Mutex::new(["a.service"].into()), messages, ..Failing::default() };
        let daemon = publish_failed(&machine, &host, &log);
        assert!(timeout(Duration::from_secs(15), daemon).await.is_err());
        let events = log.read(&[FailedUnit::key("")], None).await.events;
        let reason = events[0].decode::<FailedUnit>().unwrap().unwrap().reason;
        assert!(reason.ends_with("émessage 1") && (PRINTED - 1..=PRINTED).contains(&reason.len()));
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
            let events = log.read(&[FailedUnit::key("")], None).await.events;
            let value = |event: &Event| {
                let failure = event.decode::<FailedUnit>().unwrap().unwrap();
                (event.key.id(), (event.position, failure.reason))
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
}
