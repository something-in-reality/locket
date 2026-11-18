//! `belmont-nixos switch` against fake systems in this machine's store: each system's
//! `switch-to-configuration` and `systemctl` are scripts that record their calls and exit as the
//! case needs, the profile is a temporary one that `nix-env` sets, and the running system is a
//! link to a fake system.

#![cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use identity::Format as _;
use protocol::Status;

/// A temporary directory holding a profile, a state directory, the link to the running system,
/// the fake `systemctl` and the record of every call.
struct Host {
    dir: tempfile::TempDir,
}

/// What the fake `systemctl reload-or-restart` does: confirm the first trial, by removing it as
/// the host process does once the log holds its `Status`, or leave the trial in place.
#[derive(Clone, Copy)]
enum Restart {
    Confirms,
    Starts,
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
        let confirm = match restart {
            Restart::Confirms => format!(
                "if [ \"$1\" = reload-or-restart ] && [ ! -e {confirmed} ]; then rm -f {}; touch {confirmed}; fi",
                host.path("state/trial").display(),
                confirmed = host.path("confirmed").display()
            ),
            Restart::Starts => String::new(),
        };
        script(
            &host.path("bin/systemctl"),
            &format!(
                "echo \"systemctl $*\" >> {}\n{confirm}",
                host.path("calls").display()
            ),
        );
        let old = host.system("old", 0);
        #[expect(
            clippy::disallowed_methods,
            reason = "the test prepares its fixture with nix's own tools"
        )]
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
    /// whether a trial was recorded, and the trial as it stood, and ends with the shell commands
    /// `exit`, and returns its store path.
    fn system_exiting(&self, name: &str, exit: &str) -> PathBuf {
        let system = self.path(&format!("systems/{name}"));
        fs_err::create_dir_all(system.join("bin")).expect("a directory");
        fs_err::write(system.join("nixos-version"), "26.11").expect("a file");
        script(
            &system.join("bin/switch-to-configuration"),
            &format!(
                "trial=$(cp \"$STATE_DIRECTORY/trial\" {} 2> /dev/null && echo trial)\n\
                 echo \"{name} $* $NIXOS_INSTALL_BOOTLOADER $trial\" >> {}\n{exit}",
                self.path(&format!("read-by-{name}")).display(),
                self.path("calls").display()
            ),
        );
        #[expect(
            clippy::disallowed_methods,
            reason = "the test prepares its fixture with nix's own tools"
        )]
        let added = Command::new("nix-store")
            .arg("--add")
            .arg(&system)
            .output()
            .expect("nix-store runs");
        assert!(added.status.success(), "adding {name}: {}", added.status);
        PathBuf::from(String::from_utf8(added.stdout).expect("utf-8").trim())
    }

    /// Runs `belmont-nixos switch <system>` against this host, confirmed within 2 s.
    fn switch(&self, system: &Path) -> Output {
        let path = std::env::var_os("PATH").expect("a PATH");
        let mut paths = vec![self.path("bin")];
        paths.extend(std::env::split_paths(&path));
        #[expect(
            clippy::disallowed_methods,
            reason = "the test runs belmont-nixos, the program it tests"
        )]
        let mut switch = Command::new(env!("CARGO_BIN_EXE_belmont-nixos"));
        switch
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
        status(&self.path("state/trial"))
    }

    /// Returns the trial as the system `name`'s last `switch-to-configuration` read it, if any.
    fn read_by(&self, name: &str) -> Option<Status> {
        status(&self.path(&format!("read-by-{name}")))
    }
}

/// Returns the `Status` the file at `path` holds, if it exists.
fn status(path: &Path) -> Option<Status> {
    path.exists()
        .then(|| Status::decode(&fs_err::read(path).expect("the status")).expect("a status"))
}

/// Writes an executable shell script of `body` at `path`.
fn script(path: &Path, body: &str) {
    fs_err::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs_err::set_permissions(path, mode).expect("an executable");
}

// A switch records its trial, tries the system, and once the host process removes the trial,
// sets the profile and installs the boot entry.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn confirmed_switch_commits_the_new_system() {
    let (host, _) = Host::new(Restart::Confirms);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), new);
    assert_eq!(host.trial(), None);
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "systemctl reload-or-restart belmont.service",
            "new boot 0 "
        ]
    );
}

// A switch whose activation fails activates the system that was running, leaves the profile
// alone, and records the failure for the restarted host process to report. The failure is
// recorded by the time the way back's activation runs, which starts the process that reads it.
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
    let reason = failure.result.clone().expect_err("a failed switch");
    assert!(reason.contains("switch-to-configuration"), "{reason}");
    assert_eq!(host.read_by("old"), Some(failure));
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A failed switch whose failure cannot be recorded, as on a full disk, still activates the
// system that was running and reloads the host process, and says what it could not record. The
// trial stays as the switch recorded it before it activated the system.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn unrecorded_failure_still_returns_to_the_running_system() {
    let (host, old) = Host::new(Restart::Starts);
    let state = host.path("state");
    let new = host.system_exiting("new", &format!("chmod a-w {}\nexit 1", state.display()));
    let output = host.switch(&new);
    let writable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs_err::set_permissions(&state, writable).expect("a writable state directory");
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
    let reason = host
        .trial()
        .expect("the trial")
        .result
        .expect_err("a failed switch");
    assert_eq!(reason, "the switch did not complete");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("recording the failure"), "{said}");
    assert!(said.contains("-new/bin/switch-to-configuration"), "{said}");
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
    assert_eq!(host.read_by("old"), host.trial());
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
    assert_eq!(host.read_by("old"), host.trial());
    assert_eq!(
        host.calls(),
        [
            "new test 0 trial",
            "systemctl reload-or-restart belmont.service",
            "new boot 0 ",
            "old test 0 trial",
            "systemctl reload-or-restart belmont.service"
        ]
    );
}

// A failed switch whose way back fails too leaves the one record of the switch's failure, as
// the way back's activation read it, and says that the way back failed.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn failed_switch_back_leaves_the_one_record() {
    let (host, _) = Host::new(Restart::Starts);
    let stuck = host.system("stuck", 1);
    fs_err::remove_file(host.path("current-system")).expect("the link");
    std::os::unix::fs::symlink(&stuck, host.path("current-system")).expect("a link");
    let new = host.system("new", 1);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    let failure = host.trial().expect("a failure");
    let reason = failure.result.clone().expect_err("a failed switch");
    assert!(
        reason.ends_with("-new/bin/switch-to-configuration\" \"test\" exited with exit status: 1"),
        "{reason}"
    );
    assert_eq!(host.read_by("stuck"), Some(failure));
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("switching back to"), "{said}");
}
