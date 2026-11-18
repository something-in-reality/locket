//! `belmont-nixos switch` against fake systems in this machine's store: each system's
//! `switch-to-configuration` and `systemctl` are scripts that record their calls and exit as the
//! case needs, and the profile is a temporary one that `nix-env` sets.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use identity::Format as _;
use protocol::Status;

/// A temporary directory holding a profile, a state directory, the fake `systemctl` and the
/// record of every call.
struct Host {
    dir: tempfile::TempDir,
}

impl Host {
    /// Returns a host whose `systemctl` exits with `confirm`, and whose profile is set to a
    /// system named `old`.
    fn new(confirm: u8) -> (Host, PathBuf) {
        let host = Host {
            dir: tempfile::tempdir().expect("a directory"),
        };
        for dir in ["bin", "state", "profiles"] {
            fs_err::create_dir_all(host.path(dir)).expect("a directory");
        }
        let calls = host.path("calls");
        script(
            &host.path("bin/systemctl"),
            &format!(
                "echo \"systemctl $*\" >> {}\nexit {confirm}",
                calls.display()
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
        (host, old)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn profile(&self) -> PathBuf {
        self.path("profiles/system")
    }

    /// Adds a system named `name` to the store, whose `switch-to-configuration` records its call
    /// and exits with `code`, and returns its store path.
    fn system(&self, name: &str, code: u8) -> PathBuf {
        let system = self.path(&format!("systems/{name}"));
        fs_err::create_dir_all(system.join("bin")).expect("a directory");
        fs_err::write(system.join("nixos-version"), "26.11").expect("a file");
        script(
            &system.join("bin/switch-to-configuration"),
            &format!(
                "echo \"{name} $* $NIXOS_INSTALL_BOOTLOADER\" >> {}\nexit {code}",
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

    /// Runs `belmont-nixos switch <system>` against this host.
    fn switch(&self, system: &Path) -> Output {
        let path = std::env::var_os("PATH").expect("a PATH");
        let mut paths = vec![self.path("bin")];
        paths.extend(std::env::split_paths(&path));
        Command::new(env!("CARGO_BIN_EXE_belmont-nixos"))
            .arg("switch")
            .arg(system)
            .arg("--profile")
            .arg(self.profile())
            .env("STATE_DIRECTORY", self.path("state"))
            .env("PATH", std::env::join_paths(paths).expect("a PATH"))
            .output()
            .expect("belmont-nixos runs")
    }

    /// Returns the system the profile points at.
    fn profiled(&self) -> PathBuf {
        fs_err::canonicalize(self.profile()).expect("the profile")
    }

    /// Returns each call the scripts recorded.
    fn calls(&self) -> Vec<String> {
        fs_err::read_to_string(self.path("calls"))
            .expect("the calls")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Returns the `Status` the switch left, if any.
    fn failure(&self) -> Option<Status> {
        let path = self.path("state/switch-failure");
        path.exists()
            .then(|| Status::decode(&fs_err::read(path).expect("the status")).expect("a status"))
    }
}

/// Writes an executable shell script of `body` at `path`.
fn script(path: &Path, body: &str) {
    fs_err::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs_err::set_permissions(path, mode).expect("an executable");
}

// A switch that activates and is confirmed leaves the profile at the new system and no failure.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn confirmed_switch_keeps_the_new_system() {
    let (host, _) = Host::new(0);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), new);
    assert_eq!(host.failure(), None);
    assert_eq!(
        host.calls(),
        ["new switch 0", "systemctl restart belmont.service"]
    );
}

// A switch whose activation fails switches back to the system before, leaves its failure, and
// restarts the host process to report it.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn failed_switch_returns_to_the_generation_before() {
    let (host, old) = Host::new(0);
    let new = host.system("new", 1);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    let failure = host.failure().expect("a failure");
    assert_eq!(failure.system.to_string(), new.display().to_string());
    let reason = failure.result.expect_err("a failed switch");
    assert!(reason.contains("switch-to-configuration"), "{reason}");
    assert_eq!(
        host.calls(),
        [
            "new switch 0",
            "old switch 0",
            "systemctl restart belmont.service"
        ]
    );
}

// A switch the new process never confirms switches back to the system before and leaves its
// failure.
#[test]
#[ignore = "needs this machine's nix daemon to set a profile"]
fn unconfirmed_switch_returns_to_the_generation_before() {
    let (host, old) = Host::new(1);
    let new = host.system("new", 0);
    let output = host.switch(&new);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(host.profiled(), old);
    let reason = host
        .failure()
        .expect("a failure")
        .result
        .expect_err("an unconfirmed switch");
    assert!(reason.contains("did not confirm"), "{reason}");
    assert_eq!(
        host.calls(),
        [
            "new switch 0",
            "systemctl restart belmont.service",
            "old switch 0",
            "systemctl restart belmont.service"
        ]
    );
}
