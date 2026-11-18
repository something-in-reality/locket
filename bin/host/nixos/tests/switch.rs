//! `belmont-nixos switch` against fake systems in this machine's store: each system's
//! `switch-to-configuration` and `systemctl` are scripts that record their calls and exit as the
//! case needs, the profile is a temporary one that `nix-env` sets, and the running system is a
//! link to a fake system. The test stands for the host process: it records the trial converge
//! records, and its `systemctl` does to the trial what the reloaded process does.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use identity::Format as _;
use nix::{StorePath, System};
use protocol::Status;

/// The failure an unconfirmed trial records, as the host process writes it.
const INCOMPLETE: &str = "the switch did not complete";

/// A temporary directory holding a profile, a state directory, the link to the running system,
/// the fake `systemctl` and the record of every call.
struct Host {
    dir: tempfile::TempDir,
}

/// What the fake `systemctl reload-or-restart` does to the trial on its first call, as the host
/// process does once it is reloaded: record its confirmation, leave it unconfirmed, remove it, or
/// record its confirmation and kill the switch before it commits.
#[derive(Clone, Copy)]
enum Restart {
    Confirms,
    Starts,
    Removes,
    Kills,
}

impl Host {
    /// Returns a host whose `systemctl` behaves as `restart` says, and whose profile and running
    /// system are a system named `old`.
    fn new(restart: Restart) -> (Host, PathBuf) {
        let host = Host {
            dir: tempfile::tempdir().expect("a directory"),
        };
        for dir in ["bin", "state", "profiles"] {
            fs_err::create_dir_all(host.path(dir)).expect("a directory");
        }
        let (trial, confirmation) = (host.path("state/trial"), host.path("confirmation"));
        let confirm = format!(
            "cp {} {trial}.new && mv {trial}.new {trial}",
            confirmation.display(),
            trial = trial.display()
        );
        let first = match restart {
            Restart::Confirms => confirm,
            Restart::Starts => String::from(":"),
            Restart::Removes => format!("rm -f {}", trial.display()),
            Restart::Kills => format!("{confirm} && kill -9 $PPID"),
        };
        let confirm = format!(
            "if [ \"$1\" = reload-or-restart ] && [ ! -e {reloaded} ]; then touch {reloaded}; {first}; fi",
            reloaded = host.path("reloaded").display()
        );
        script(
            &host.path("bin/systemctl"),
            &format!(
                "echo \"systemctl $*\" >> {}\n{confirm}",
                host.path("calls").display()
            ),
        );
        let old = host.system("old", 0);
        let set = Command::new("nix-env")
            .arg("--profile")
            .arg(host.profile())
            .arg("--set")
            .arg(&old)
            .status()
            .expect("nix-env runs");
        assert!(set.success(), "setting the profile: {set}");
        std::os::unix::fs::symlink(&old, host.path("current-system")).expect("a link");
        (host, old)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn profile(&self) -> PathBuf {
        self.path("profiles/system")
    }

    /// Adds a system named `name` to the store, whose `switch-to-configuration` records its call,
    /// whether a trial was recorded, and exits with `code`, and returns its store path.
    fn system(&self, name: &str, code: u8) -> PathBuf {
        self.system_exiting(name, &format!("exit {code}"))
    }

    /// Adds a system named `name` to the store, whose `switch-to-configuration` records its call,
    /// whether a trial was recorded, and ends with the shell commands `exit`, and returns its
    /// store path.
    fn system_exiting(&self, name: &str, exit: &str) -> PathBuf {
        let system = self.path(&format!("systems/{name}"));
        fs_err::create_dir_all(system.join("bin")).expect("a directory");
        fs_err::write(system.join("nixos-version"), "26.11").expect("a file");
        script(
            &system.join("bin/switch-to-configuration"),
            &format!(
                "trial=$(test -e \"$STATE_DIRECTORY/trial\" && echo trial)\n\
                 echo \"{name} $* $NIXOS_INSTALL_BOOTLOADER $trial\" >> {}\n{exit}",
                self.path("calls").display()
            ),
        );
        let added = Command::new("nix-store")
            .arg("--add")
            .arg(&system)
            .output()
            .expect("nix-store runs");
        assert!(added.status.success(), "adding {name}: {}", added.status);
        PathBuf::from(String::from_utf8(added.stdout).expect("utf-8").trim())
    }

    /// Records the unconfirmed trial of `system`, as converge does once it started the switch,
    /// keeps its confirmation for `systemctl` to record, and runs the switch.
    fn switch(&self, system: &Path) -> Output {
        fs_err::write(
            self.path("state/trial"),
            status(system, Err(INCOMPLETE.to_owned())).encode(),
        )
        .expect("a trial");
        fs_err::write(self.path("confirmation"), status(system, Ok(())).encode())
            .expect("a confirmation");
        self.run(system)
    }

    /// Runs `belmont-nixos switch <system>` against this host, confirmed within 2 s.
    fn run(&self, system: &Path) -> Output {
        let path = std::env::var_os("PATH").expect("a PATH");
        let mut paths = vec![self.path("bin")];
        paths.extend(std::env::split_paths(&path));
        Command::new(env!("CARGO_BIN_EXE_belmont-nixos"))
            .arg("switch")
            .arg(system)
            .arg("--profile")
            .arg(self.profile())
            .arg("--current")
            .arg(self.path("current-system"))
            .args(["--confirm", "2"])
            .env("STATE_DIRECTORY", self.path("state"))
            .env("PATH", std::env::join_paths(paths).expect("a PATH"))
            .output()
            .expect("belmont-nixos runs")
    }

    /// Returns the system the profile points at.
    fn profiled(&self) -> PathBuf {
        fs_err::canonicalize(self.profile()).expect("the profile")
    }

    /// Returns each generation of the profile.
    fn generations(&self) -> usize {
        fs_err::read_dir(self.path("profiles"))
            .expect("the profiles")
            .filter(|entry| {
                let name = entry.as_ref().expect("an entry").file_name();
                name.to_string_lossy().ends_with("-link")
            })
            .count()
    }

    /// Returns each call the scripts recorded.
    fn calls(&self) -> Vec<String> {
        fs_err::read_to_string(self.path("calls"))
            .expect("the calls")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Returns the `Status` the trial left, if any.
    fn trial(&self) -> Option<Status> {
        let path = self.path("state/trial");
        path.exists()
            .then(|| Status::decode(&fs_err::read(path).expect("the status")).expect("a status"))
    }
}

/// Returns the `Status` of the system at `path` with `result`.
fn status(path: &Path, result: Result<(), String>) -> Status {
    let store_path: StorePath = path.to_string_lossy().parse().expect("a store path");
    Status::new(System::from(store_path), result)
}

/// Writes an executable shell script of `body` at `path`.
fn script(path: &Path, body: &str) {
    fs_err::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs_err::set_permissions(path, mode).expect("an executable");
}

// A switch reads its trial, tries the system, and once the host process records the trial as
// confirmed, sets the profile, installs the boot entry and reloads the host process, which finds
// the confirmed trial of the system its profile names.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn confirmed_switch_commits_the_new_system() {
    let (host, _) = Host::new(Restart::Confirms);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), new);
    assert_eq!(host.trial(), Some(status(&new, Ok(()))));
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "systemctl reload-or-restart belmont.service",
            "new boot 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A trial removed while the switch waits for its confirmation commits nothing: the switch reads
// no confirmation, returns to the system that was running, and records the failure.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn removed_trial_commits_nothing() {
    let (host, old) = Host::new(Restart::Removes);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    assert_eq!(host.generations(), 1);
    let reason = host
        .trial()
        .expect("a failure")
        .result
        .expect_err("an unconfirmed switch");
    assert!(reason.contains("did not reach the log"), "{reason}");
    assert!(
        reason.contains("expected the unconfirmed trial"),
        "{reason}"
    );
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "systemctl reload-or-restart belmont.service",
            "old test 0 ",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A switch killed once the host process confirmed its trial commits nothing and leaves the
// confirmed trial, which the host process reports as a system the switch did not commit.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn switch_killed_before_its_commit_leaves_the_confirmed_trial() {
    let (host, old) = Host::new(Restart::Kills);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    assert_eq!(host.generations(), 1);
    assert_eq!(host.trial(), Some(status(&new, Ok(()))));
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A switch whose trial converge never records, as when the state directory takes no write,
// activates nothing and changes nothing.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn switch_without_its_trial_activates_nothing() {
    let (host, old) = Host::new(Restart::Confirms);
    let new = host.system("new", 0);
    let output = host.run(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    assert_eq!(host.trial(), None);
    assert!(!host.path("calls").exists(), "{:?}", host.calls());
}

// A switch whose activation fails activates the system that was running, leaves the profile
// alone, and records the failure for the restarted host process to report.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn failed_switch_returns_to_the_running_system() {
    let (host, old) = Host::new(Restart::Starts);
    let new = host.system("new", 1);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    assert_eq!(host.generations(), 1);
    let failure = host.trial().expect("a failure");
    assert_eq!(failure.system.to_string(), new.display().to_string());
    let reason = failure.result.expect_err("a failed switch");
    assert!(reason.contains("switch-to-configuration"), "{reason}");
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A switch the host process never confirms returns to the system that was running and records
// that the system did not reach the log.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn unconfirmed_switch_returns_to_the_running_system() {
    let (host, old) = Host::new(Restart::Starts);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    let reason = host
        .trial()
        .expect("a failure")
        .result
        .expect_err("an unconfirmed switch");
    assert!(reason.contains("did not reach the log"), "{reason}");
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "systemctl reload-or-restart belmont.service",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// Two failed switches in a row each return to the system the host ran before both, and neither
// enters the profile.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn two_failed_switches_return_to_the_first_system() {
    let (host, old) = Host::new(Restart::Starts);
    let (one, two) = (host.system("one", 1), host.system("two", 4));
    for system in [&one, &two] {
        let output = host.switch(system);
        assert!(!output.status.success(), "{output:?}");
        assert_eq!(host.profiled(), old);
    }
    assert_eq!(host.generations(), 1);
    let failure = host.trial().expect("a failure");
    assert_eq!(failure.system.to_string(), two.display().to_string());
    assert_eq!(
        host.calls(),
        [
            "one test 0 trial",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service",
            "two test 0 trial",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A confirmed switch whose boot entry fails to install returns to the system that was running,
// sets the profile back to it, and records the failure for the host process to report.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn failed_commit_returns_to_the_running_system() {
    let (host, old) = Host::new(Restart::Confirms);
    let new = host.system_exiting("new", "if [ \"$1\" = boot ]; then exit 1; fi");
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    let failure = host.trial().expect("a failure");
    assert_eq!(failure.system.to_string(), new.display().to_string());
    let reason = failure.result.expect_err("a failed commit");
    assert!(
        reason.contains("committing the confirmed system"),
        "{reason}"
    );
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "systemctl reload-or-restart belmont.service",
            "new boot 0 trial",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A failed switch whose way back fails too records both failures.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn failed_switch_back_is_recorded() {
    let (host, _) = Host::new(Restart::Starts);
    let stuck = host.system("stuck", 1);
    fs_err::remove_file(host.path("current-system")).expect("the link");
    std::os::unix::fs::symlink(&stuck, host.path("current-system")).expect("a link");
    let new = host.system("new", 1);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    let reason = host
        .trial()
        .expect("a failure")
        .result
        .expect_err("a failed switch");
    assert!(reason.contains("switching back to"), "{reason}");
    assert!(
        reason.contains("-new/bin/switch-to-configuration"),
        "{reason}"
    );
}
