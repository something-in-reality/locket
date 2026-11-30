//! `belmont-host switch` on macOS against fake systems in this machine's store: each system's
//! `activate` and the `launchctl` on the switch's `PATH` are scripts that record their calls and
//! exit as the case needs, the profile is a temporary one that `nix-env` sets, and the running
//! system is a link to a fake system. The test stands for the host process: it records the trial
//! converge records. The trial's bytes are framed by hand, as its golden test frames them.

#![cfg(target_os = "macos")]
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The launchd service the switch reloads.
const SERVICE: &str = "system/org.nixos.belmont";

/// A trial's phases, as its format writes them.
const UNCONFIRMED: &[u8] = &[0];
const FAILED: &[u8] = &[2];

/// Returns the trial of the system at `path` in `phase`: version 3, the system, the phase.
fn trial(path: &Path, phase: &[u8]) -> Vec<u8> {
    let path = path.to_string_lossy();
    let length = u8::try_from(path.len()).expect("a store path under 128 bytes");
    [&[2, length][..], path.as_bytes(), phase].concat()
}

/// A temporary directory holding a profile, a state directory, the link to the running system,
/// the fake `launchctl` and the record of every call.
struct Host {
    dir: tempfile::TempDir,
}

impl Host {
    /// Returns a host whose profile and running system are a system named `old`, and whose
    /// `launchctl kill` exits with `kill`.
    fn new(kill: u8) -> (Host, PathBuf) {
        let host = Host {
            dir: tempfile::tempdir().expect("a directory"),
        };
        for dir in ["bin", "state", "profiles"] {
            fs_err::create_dir_all(host.path(dir)).expect("a directory");
        }
        script(
            &host.path("bin/launchctl"),
            &format!(
                "echo \"launchctl $*\" >> {}\nif [ \"$1\" = kill ]; then exit {kill}; fi",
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

    /// Adds a system named `name` to the store, whose `activate` records its call and exits with
    /// `code`, and returns its store path.
    fn system(&self, name: &str, code: u8) -> PathBuf {
        let system = self.path(&format!("systems/{name}"));
        fs_err::create_dir_all(&system).expect("a directory");
        fs_err::write(system.join("darwin-version"), "26.11").expect("a file");
        script(
            &system.join("activate"),
            &format!(
                "echo \"{name} activate\" >> {}\nexit {code}",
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

    /// Records the unconfirmed trial of `system`, as converge does once it started the switch,
    /// and runs `belmont-host switch <system>` against this host.
    fn switch(&self, system: &Path) -> Output {
        fs_err::write(self.path("state/trial"), trial(system, UNCONFIRMED)).expect("a trial");
        self.switch_unrecorded(system)
    }

    /// Runs `belmont-host switch <system>` against this host.
    fn switch_unrecorded(&self, system: &Path) -> Output {
        let path = std::env::var_os("PATH").expect("a PATH");
        let mut paths = vec![self.path("bin")];
        paths.extend(std::env::split_paths(&path));
        #[expect(
            clippy::disallowed_methods,
            reason = "the test runs belmont-host, the program it tests"
        )]
        let mut switch = Command::new(env!("CARGO_BIN_EXE_belmont-host"));
        switch
            .arg("switch")
            .arg(system)
            .arg("--profile")
            .arg(self.profile())
            .arg("--current")
            .arg(self.path("current-system"))
            .arg("--state")
            .arg(self.path("state"))
            .env("PATH", std::env::join_paths(paths).expect("a PATH"))
            .output()
            .expect("belmont-host runs")
    }

    /// Returns the bytes of the trial the switch left, if any.
    fn trial(&self) -> Option<Vec<u8>> {
        fs_err::read(self.path("state/trial")).ok()
    }

    /// Returns the system the profile points at.
    fn profiled(&self) -> PathBuf {
        fs_err::canonicalize(self.profile()).expect("the profile")
    }

    /// Returns each call the scripts recorded.
    fn calls(&self) -> Vec<String> {
        let calls = fs_err::read_to_string(self.path("calls"));
        calls
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// Writes an executable shell script of `body` at `path`.
fn script(path: &Path, body: &str) {
    fs_err::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs_err::set_permissions(path, mode).expect("an executable");
}

// A switch sets the profile, activates the system, removes its trial, and reloads the host
// process.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn switch_sets_the_profile_activates_and_reloads() {
    let (host, _) = Host::new(0);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), new);
    assert_eq!(host.trial(), None);
    assert_eq!(
        host.calls(),
        [
            "new activate".to_owned(),
            format!("launchctl kill SIGHUP {SERVICE}")
        ]
    );
}

// A failed activation records the failure in place of the trial, sets the profile back to the
// system it named, activates the system that was running, reloads the host process, and fails
// with the activation's error.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn failed_activation_switches_back() {
    let (host, old) = Host::new(0);
    let new = host.system("new", 1);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    let left = host.trial().expect("a trial");
    assert!(left.starts_with(&trial(&new, FAILED)), "{left:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("activate"), "{stderr}");
    assert_eq!(
        host.calls(),
        [
            "new activate".to_owned(),
            "old activate".to_owned(),
            format!("launchctl kill SIGHUP {SERVICE}")
        ]
    );
}

// A host process that is stopped is started in place of its reload.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn stopped_host_process_is_started() {
    let (host, _) = Host::new(3);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        host.calls(),
        [
            "new activate".to_owned(),
            format!("launchctl kill SIGHUP {SERVICE}"),
            format!("launchctl kickstart {SERVICE}")
        ]
    );
}

// A switch while another holds the lock activates nothing.
#[test]
#[ignore = "needs this machine's nix daemon to add a system"]
fn switch_while_another_runs_activates_nothing() {
    let (host, old) = Host::new(0);
    let new = host.system("new", 0);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(host.path("state/switch.lock"))
        .expect("the lock's file");
    lock.lock().expect("the lock");
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("another switch runs"), "{stderr}");
    assert_eq!(host.profiled(), old);
    assert_eq!(host.calls(), Vec::<String>::new());
}

// A switch whose trial converge never records activates nothing.
#[test]
#[ignore = "needs this machine's nix daemon to add a system"]
fn switch_without_its_trial_activates_nothing() {
    let (host, old) = Host::new(0);
    let new = host.system("new", 0);
    let output = host.switch_unrecorded(&new);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("nothing was activated"), "{stderr}");
    assert_eq!(host.profiled(), old);
    assert_eq!(host.calls(), Vec::<String>::new());
}
