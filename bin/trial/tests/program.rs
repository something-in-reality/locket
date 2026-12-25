//! `locket-trial` itself, with scripts for what the platform does.

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread::sleep;
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// Begins with the system in its argument, runs it a second later, and ends. It leaves a process running that has what
/// it inherits.
const ACTIVATE: &str = r#"#!/bin/sh
cd "${0%/*}"
echo "begins ${1##*-}" >> done
exec 3<&0
sleep 100 &
echo $! >> left
sleep 1
ln -sfn "$1" current
echo "ends ${1##*-}" >> done
"#;

const NOTHING: &str = "#!/bin/sh\n";

/// A host with scripts for what its platform does, which is asked for the system `new`.
struct Host {
    folder: TempDir,
    old: String,
    new: String,
}

impl Drop for Host {
    fn drop(&mut self) {
        let left = self.read("left");
        let _ = Command::new("kill").args(left.lines()).status();
    }
}

impl Host {
    fn asked() -> Host {
        let store = fs::read_dir("/nix/store").expect("a store");
        let names = store.filter_map(|it| it.ok()?.file_name().into_string().ok());
        let mut names = names.filter(|name| name.len() > 33 && !name.starts_with('.'));
        let [old, new] = [(); 2].map(|()| {
            let name = names.next().expect("a path in the store");
            format!("/nix/store/{name}")
        });
        let folder = tempfile::tempdir().expect("a folder");
        let host = Host { folder, old, new };
        symlink(&host.old, host.path("current")).expect("it runs the old system");
        let nothing = ["idle", "keep", "restart"].map(|name| (name, NOTHING));
        for (name, script) in nothing.into_iter().chain([("activate", ACTIVATE)]) {
            host.write(name, script);
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(host.path(name), mode).expect("it is a program");
        }
        host.write(
            "asked",
            &format!("{{\"serial\":1,\"system\":\"{}\"}}", host.new),
        );
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).expect("it is written");
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn waits(&self, name: &str, text: &str) {
        while !self.read(name).contains(text) {
            sleep(Duration::from_millis(10));
        }
    }

    fn runs(&self) -> PathBuf {
        fs::read_link(self.path("current")).expect("a link")
    }

    fn program(&self) -> Child {
        let mut command = Command::new(env!("CARGO_BIN_EXE_locket-trial"));
        let folder = self.folder.path();
        command.arg("--folder").arg(folder).args(["--limit", "60"]);
        for name in ["log", "idle", "activate", "keep", "restart"] {
            command.arg(format!("--{name}")).arg(self.path(name));
        }
        for name in ["current", "profile"] {
            command.arg(format!("--{name}")).arg(self.path("current"));
        }
        command.spawn().expect("it starts")
    }
}

/// An activation goes on where the program alone is killed, as on a Mac. The next program goes back once it has ended.
#[test]
fn the_way_back_waits_for_the_activation_of_a_program_that_was_killed() {
    let host = Host::asked();
    let mut killed = host.program();
    host.waits("done", "begins");
    killed.kill().expect("it is killed");
    killed.wait().expect("it has ended");
    assert!(host.program().wait().expect("it ends").success());

    let last = |path: &str| path.rsplit('-').next().expect("a name").to_owned();
    let expected = [&host.new, &host.old].map(|it| format!("begins {0}\nends {0}\n", last(it)));
    assert_eq!(host.read("done"), expected.concat());
    assert_eq!(host.runs(), Path::new(&host.old));
    let ended = host.read("switch");
    assert!(
        ended.contains("host restarted while it switched"),
        "{ended}"
    );
}

/// What an activation leaves running is the host's, and holds nothing up.
#[test]
fn a_system_is_kept_at_once_while_a_process_of_its_activation_runs_on() {
    let host = Host::asked();
    let mut program = host.program();
    host.waits("switch", "waiting");
    host.write("answered", &format!("\"{}\"", host.new));
    let answered = Instant::now();
    assert!(program.wait().expect("it ends").success());
    assert!(answered.elapsed() < Duration::from_secs(20), "it waited");
    let left = host.read("left");
    let runs = Command::new("kill").arg("-0").arg(left.trim()).status();
    assert!(runs.expect("it is asked").success(), "{left} has ended");
    assert_eq!(host.runs(), Path::new(&host.new));
    assert!(host.read("switch").contains("\"ended\":null"));
}
