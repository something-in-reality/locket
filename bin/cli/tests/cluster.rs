//! The end-to-end test: two QEMU guests, booted from belmont's own images, form the cluster
//! `tests/cluster/infra` declares, and the `belmont` command drives them through [`CHECKPOINTS`]
//! in order, failing at the first that does not hold.
//!
//! It needs Linux, KVM and nix with flakes, and the network: the guests fetch nixpkgs, substitute
//! from the public cache and reach each other through n0's relays. It is ignored, and runs with
//! the other ignored tests:
//!
//! ```text
//! cargo nextest run --workspace --run-ignored only
//! ```
//!
//! Everything it makes is under `$CARGO_TARGET_TMPDIR/cluster`, emptied at the start: the infra
//! copy and the root seed, `belmont.log` with every command it runs and its output, and per guest
//! `<guest>/disk.raw` and `<guest>/serial.log`. Each guest's serial console is also a socket,
//! `<guest>/serial.sock`, with a root shell (the test's `console` setting).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{File, Permissions};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};

/// One checkpoint: it holds, or returns why not.
type Checkpoint = fn(&mut Cluster) -> Result<()>;

/// The checkpoints, in order.
const CHECKPOINTS: [(&str, Checkpoint); 11] = [
    ("1. build", build),
    ("2. the first host", first_host),
    ("3. publish", publish),
    ("4. the second host", second_host),
    ("5. exec", exec),
    ("6. a change", change),
    ("7. a secret's change", secret),
    ("8. two bad changes", bad_changes),
    ("9. a reboot", reboot),
    ("10. a crash", crash),
    ("11. a fallback", fallback),
];

/// The cluster's guests: name, the last byte of the mesh interface's MAC address, memory in MiB,
/// and processors.
const GUESTS: [(&str, &str, u32, u32); 2] = [("a", "0a", 8192, 8), ("b", "0b", 4096, 4)];

/// The cluster's declared user.
const USER: &str = "tester";

/// The secret `b`'s unit `reader` reads, in the infra directory.
const SECRET: &str = "settings/reader/root/etc/reader/greeting.secret";

/// `b`'s settings, to which each bad change adds one.
const SETTINGS: &str = "[\"console\", \"reader\"]";

/// How long a guest takes to boot and serve.
const BOOT: Duration = Duration::from_mins(5);

/// How long a declaration takes to reach a host: built, installed and switched to.
const CONVERGE: Duration = Duration::from_mins(45);

/// How long one `belmont` command takes, unless its call names another bound.
const COMMAND: Duration = Duration::from_mins(5);

#[test]
#[ignore = "boots two QEMU guests: needs Linux, KVM, nix and the network"]
fn cluster() {
    let mut cluster = Cluster::new().expect("the test's tools and scratch directory");
    for (name, checkpoint) in CHECKPOINTS {
        let start = Instant::now();
        eprintln!("checkpoint {name}");
        if let Err(error) = checkpoint(&mut cluster) {
            panic!(
                "checkpoint {name} does not hold after {:?}: {error:#}\n(commands in {}, serial \
                 consoles in {}/<guest>/serial.log)",
                start.elapsed(),
                cluster.dir.join("belmont.log").display(),
                cluster.dir.display()
            );
        }
        eprintln!("checkpoint {name} holds after {:.0?}", start.elapsed());
    }
}

/// Checkpoint 1: `belmont` and the images, built by the command in a copy of the infra directory:
/// `seed new`, the secret `reader` reads, a `lock` that writes its files and publishes nothing,
/// then each guest's image.
fn build(cluster: &mut Cluster) -> Result<()> {
    cluster.belmont(&["seed", "new"])?.success()?;
    cluster
        .belmont_with(&["secret", SECRET], "first\n", COMMAND, &[])?
        .success()?;
    let locked = cluster.belmont(&["lock"])?;
    ensure!(
        !locked.status.success() && locked.stderr.contains("nothing was published"),
        "expected `lock` to write its files and refuse to publish without hosts, found {locked}"
    );
    ensure!(
        cluster.infra().join("cluster.lock").exists(),
        "expected `lock` to write cluster.lock"
    );
    for (guest, ..) in GUESTS {
        let built = cluster
            .belmont_within(&["build", guest], Duration::from_mins(60))?
            .success()?;
        let kind = if guest == "a" { "own image" } else { "generic" };
        ensure!(
            built.contains(kind),
            "expected `build {guest}` to write the {kind} image, found {built}"
        );
        let dir = cluster.dir.join(guest);
        fs_err::create_dir_all(&dir)?;
        fs_err::rename(
            cluster.dir.join(format!("{guest}.raw")),
            dir.join("disk.raw"),
        )?;
        File::options()
            .write(true)
            .open(dir.join("disk.raw"))?
            .set_len(20 << 30)?;
    }
    Ok(())
}

/// Checkpoint 2: `a` boots its own image to multi-user, with `belmont.service` active, and its log
/// serves this signed process, empty: a host appends its `Status` once a declaration names it.
fn first_host(cluster: &mut Cluster) -> Result<()> {
    cluster.boot("a")?;
    let active = cluster.eventually("a's belmont.service active", BOOT, |cluster| {
        let active = cluster.exec("root@a", &["systemctl", "is-active", "belmont.service"])?;
        Ok(active.status.success().then_some(()))
    });
    active?;
    let target = cluster.exec("root@a", &["systemctl", "is-active", "multi-user.target"])?;
    target.success()?;
    let status = cluster.belmont(&["read", "status"])?.success()?;
    ensure!(
        status.is_empty(),
        "expected no `Status` before a declaration names a, found {status}"
    );
    Ok(())
}

/// Checkpoint 3: `lock` publishes; `a`'s builder appends a `Deploy` for each host without
/// evaluating; the overview shows both deployed and `a` running what is deployed; an unchanged
/// `lock` publishes again; `read` prints each topic's records, `a` named as the author of its
/// `Status`.
fn publish(cluster: &mut Cluster) -> Result<()> {
    let sampler = cluster.sample("a")?;
    let published = cluster.belmont(&["lock"])?.success()?;
    ensure!(
        published.contains("object host `a` holds them"),
        "expected `lock` to publish to `a`, found {published}"
    );
    cluster.eventually("a `Deploy` for each host", CONVERGE, |cluster| {
        let overview = cluster.overview()?;
        Ok(
            (overview["a"].agree && overview["b"].deployed.starts_with("/nix/store/"))
                .then_some(()),
        )
    })?;
    sampler.evaluated_nothing()?;
    let start = Instant::now();
    let again = cluster.belmont(&["lock"])?.success()?;
    ensure!(
        again.contains("object host `a` holds them"),
        "expected an unchanged `lock` to publish to `a`, found {again}"
    );
    eprintln!("an unchanged `lock` publishes in {:.1?}", start.elapsed());
    for topic in ["declaration", "deploy", "status"] {
        let records = cluster.belmont(&["read", topic])?.success()?;
        ensure!(
            !records.is_empty(),
            "expected records in `{topic}`, found none"
        );
    }
    let statuses = cluster.records("status", "a")?;
    ensure!(
        statuses.iter().any(|status| status.contains(" running ")),
        "expected a's `Status` of the system it runs, found {statuses:?}"
    );
    Ok(())
}

/// Checkpoint 4: `b` boots the generic image, installs its closure from `a`, switches, agrees,
/// runs under its declared name, and its unit `reader` reads the secret.
fn second_host(cluster: &mut Cluster) -> Result<()> {
    let start = Instant::now();
    cluster.boot("b")?;
    cluster.converged("b")?;
    eprintln!("b converged {:.0?} after it booted", start.elapsed());
    let read = cluster.read_secret()?;
    ensure!(
        read.last().is_some_and(|line| line == "first"),
        "expected reader to read `first`, found {read:?}"
    );
    let name = cluster
        .exec("root@b", &["cat", "/proc/sys/kernel/hostname"])?
        .success()?;
    ensure!(
        name.trim() == "b",
        "expected the hostname `b`, found {name}"
    );
    Ok(())
}

/// Checkpoint 5: `exec`: a command with its streams and exit status, as the user and as root; a
/// session in a terminal, detached by killing the client, listed, and attached again with its
/// state; then two `belmont` processes holding root's sessions on `b` at once, each under its own
/// endpoint.
fn exec(cluster: &mut Cluster) -> Result<()> {
    let script = "read line; echo \"out:$line\"; echo err >&2; exit 7";
    let ran = cluster.belmont_with(
        &["exec", &format!("{USER}@b"), "--", "sh", "-c", script],
        "hello\n",
        COMMAND,
        &[],
    )?;
    ensure!(
        ran.status.code() == Some(7) && ran.stdout == "out:hello\n" && ran.stderr == "err\n",
        "expected `out:hello`, `err` and status 7, found {ran}"
    );
    for (user, expected) in [(USER, USER), ("root", "root")] {
        let whoami = cluster.exec(&format!("{user}@b"), &["whoami"])?.success()?;
        ensure!(
            whoami.trim() == expected,
            "expected {expected}, found {whoami}"
        );
    }
    for user in [USER, "root"] {
        let target = format!("{user}@b");
        cluster.session(&target, &["export E2E_STATE=kept-$((6 * 7))"])?;
        cluster.attached(&target)?;
    }
    let target = String::from("root@b");
    let (one, two) = (cluster.terminal(&target)?, cluster.terminal(&target)?);
    sleep(Duration::from_secs(10));
    let (one, two) = (
        one.finish(cluster, "echo one-$((1 + 1))\n")?,
        two.finish(cluster, "echo two-$((2 + 2))\n")?,
    );
    ensure!(
        one.contains("one-2") && two.contains("two-4"),
        "expected each of two sessions held at once to answer, found {one:?} and {two:?}"
    );
    Ok(())
}

/// Checkpoint 6: A package added to `b`: `b` converges while a client holds its session, `a`
/// builds it without evaluating, the session survives the switch and is attached again, and `a`
/// keeps its system.
fn change(cluster: &mut Cluster) -> Result<()> {
    let before = cluster.overview()?;
    let held = cluster.terminal(&format!("{USER}@b"))?;
    fs_err::create_dir_all(cluster.infra_root().join("features/hello"))?;
    fs_err::write(cluster.infra_root().join("features/hello/default.nix"), "")?;
    cluster.declare("b", "features", "[\"vm\"]", "[\"vm\", \"hello\"]")?;
    let sampler = cluster.sample("a")?;
    cluster.belmont(&["lock"])?.success()?;
    cluster.eventually("b's new system", CONVERGE, |cluster| {
        let overview = cluster.overview()?;
        let b = &overview["b"];
        Ok((b.agree && b.running != before["b"].running).then_some(()))
    })?;
    held.finish(cluster, "")?;
    sampler.evaluated_nothing()?;
    let hello = cluster.exec(&format!("{USER}@b"), &["hello"])?.success()?;
    ensure!(
        hello.contains("Hello, world!"),
        "expected hello's greeting, found {hello}"
    );
    cluster.attached(&format!("{USER}@b"))?;
    let after = cluster.overview()?;
    ensure!(
        after["a"].running == before["a"].running
            && after["a"].running_at == before["a"].running_at,
        "expected a to keep its system and its `Status`, found {:?} before and {:?} after",
        before["a"],
        after["a"]
    );
    Ok(())
}

/// Checkpoint 7: A change of the secret `b`'s unit `reader` reads, alone: `b` switches, and
/// `reader` reads the secret at every moment from the first time it read it, then the new one.
fn secret(cluster: &mut Cluster) -> Result<()> {
    let before = cluster.overview()?["b"].running.clone();
    cluster
        .belmont_with(&["secret", SECRET], "second\n", COMMAND, &[])?
        .success()?;
    cluster.belmont(&["lock"])?.success()?;
    cluster.eventually("b's system with the new secret", CONVERGE, |cluster| {
        let b = cluster.overview()?.remove("b").context("b's row")?;
        Ok((b.agree && b.running != before).then_some(()))
    })?;
    let read = cluster.read_secret()?;
    let first = read.iter().position(|line| line == "first");
    ensure!(
        first.is_some_and(|first| read[first..] == ["first", "second"]),
        "expected reader to read `first` and then `second`, and never miss the secret between, \
         found {read:?}"
    );
    Ok(())
}

/// Checkpoint 8: Two bad changes in a row, each tried and refused: a system on which
/// `belmont.service` cannot start, then a system that reaches no other machine, whose `Status`
/// never reaches the log. Each time `b` returns to the system it ran, the system profile still
/// names it, and the newest `Status` is the failed switch; no retry follows. The repaired
/// declaration converges.
fn bad_changes(cluster: &mut Cluster) -> Result<()> {
    let good = cluster.overview()?["b"].running.clone();
    for (setting, reason) in [
        ("broken", "switch-to-configuration"),
        ("offline", "did not reach the log"),
    ] {
        let start = Instant::now();
        let failed = cluster.refused(setting, reason)?;
        eprintln!(
            "b refused `{setting}` {:.0?} after the lock",
            start.elapsed()
        );
        cluster.runs("b", &good)?;
        let profile = cluster
            .exec(
                "root@b",
                &["readlink", "-f", "/nix/var/nix/profiles/system"],
            )?
            .success()?;
        ensure!(
            profile.trim() == good,
            "expected b's profile to name {good}, found {profile}"
        );
        sleep(Duration::from_mins(1));
        ensure!(
            cluster.records("status", "b")?.last() == Some(&failed),
            "expected no retry of the failed switch to `{setting}`"
        );
    }
    cluster.belmont(&["lock"])?.success()?;
    cluster.converged("b")?;
    Ok(())
}

/// Checkpoint 9: Each guest reboots into the system it ran, and `a`'s log still holds every record.
/// A `belmont read --follow` that runs across the reboots is admitted again by `a`'s new process
/// and prints the declaration a `lock` appends after them.
fn reboot(cluster: &mut Cluster) -> Result<()> {
    let topics = ["declaration", "deploy", "status"];
    let mut records = BTreeMap::new();
    for topic in topics {
        records.insert(topic, cluster.belmont(&["read", topic])?.success()?);
    }
    let following = cluster.background(&["read", "declaration", "--follow"], "follow")?;
    for (guest, ..) in GUESTS {
        let target = format!("root@{guest}");
        let boot_id = |cluster: &mut Cluster| -> Result<String> {
            let id = cluster.exec(&target, &["cat", "/proc/sys/kernel/random/boot_id"])?;
            Ok(id.success()?.trim().to_owned())
        };
        let system = cluster
            .exec(&target, &["readlink", "/run/current-system"])?
            .success()?;
        let before = boot_id(cluster)?;
        cluster.exec(
            &target,
            &["systemd-run", "--on-active=1", "systemctl", "reboot"],
        )?;
        cluster.eventually(&format!("{guest} rebooted and serving"), BOOT, |cluster| {
            Ok(boot_id(cluster).ok().filter(|id| *id != before))
        })?;
        let after = cluster
            .exec(&target, &["readlink", "/run/current-system"])?
            .success()?;
        ensure!(
            after == system,
            "expected {guest} on {system}, found {after}"
        );
    }
    for topic in topics {
        let after = cluster.belmont(&["read", topic])?.success()?;
        ensure!(
            after.starts_with(&records[topic]),
            "expected the log to hold every `{topic}` record it held before the reboots"
        );
    }
    let declared = records["declaration"].lines().count();
    cluster.belmont(&["lock"])?.success()?;
    cluster.eventually("the follower printing the new declaration", COMMAND, |_| {
        let printed = fs_err::read_to_string(&following.output)?;
        Ok((printed.lines().count() > declared).then_some(()))
    })?;
    Ok(())
}

/// Checkpoint 10: A system whose activation resets the machine: `b` boots the system it ran,
/// appends the failed switch, and tries the system once.
fn crash(cluster: &mut Cluster) -> Result<()> {
    let good = cluster.overview()?["b"].running.clone();
    let failed = cluster.refused("crash", "did not complete")?;
    cluster.runs("b", &good)?;
    sleep(Duration::from_mins(2));
    ensure!(
        cluster.records("status", "b")?.last() == Some(&failed),
        "expected one try of the system that resets the machine"
    );
    cluster.belmont(&["lock"])?.success()?;
    cluster.converged("b")?;
    Ok(())
}

/// Checkpoint 11: A system whose `belmont.service` starts when switched to and cannot start once
/// booted: `b` confirms and commits it, and on its reboot the unit's start limit reboots it until
/// systemd-boot boots the generation before, whose process appends the failed `Status`.
fn fallback(cluster: &mut Cluster) -> Result<()> {
    let good = cluster.overview()?["b"].running.clone();
    let fragile = "[\"console\", \"reader\", \"fragile\"]";
    cluster.declare("b", "settings", SETTINGS, fragile)?;
    cluster.belmont(&["lock"])?.success()?;
    cluster.declare("b", "settings", fragile, SETTINGS)?;
    cluster.eventually("b running the fragile system", CONVERGE, |cluster| {
        let b = cluster.overview()?.remove("b").context("b's row")?;
        Ok((b.agree && b.running != good).then_some(()))
    })?;
    let start = Instant::now();
    cluster.exec(
        "root@b",
        &["systemd-run", "--on-active=1", "systemctl", "reboot"],
    )?;
    cluster.failed("b", "fell back")?;
    eprintln!("b fell back {:.0?} after its reboot", start.elapsed());
    cluster.runs("b", &good)?;
    cluster.belmont(&["lock"])?.success()?;
    cluster.converged("b")?;
    Ok(())
}

/// The test's cluster: its scratch directory, the repository, the programs it runs, and the
/// running guests.
struct Cluster {
    dir: PathBuf,
    belmont: PathBuf,
    qemu: PathBuf,
    firmware: PathBuf,
    log: File,
    guests: BTreeMap<&'static str, Child>,
    terminals: usize,
}

impl Cluster {
    /// Empties the scratch directory, copies the infra directory into it, and builds `belmont`,
    /// QEMU and OVMF from the repository's flake.
    fn new() -> Result<Cluster> {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?;
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cluster");
        if dir.exists() {
            fs_err::remove_dir_all(&dir)?;
        }
        fs_err::create_dir_all(&dir)?;
        copy(&repository.join("tests/cluster/infra"), &dir.join("infra"))?;
        let flake = format!("path:{}", repository.display());
        let build = |installable: &str, extra: &[&str]| -> Result<PathBuf> {
            let output = Command::new("nix")
                .args(["build", "--no-link", "--print-out-paths"])
                .args(extra)
                .arg(installable)
                .stderr(Stdio::inherit())
                .output()
                .with_context(|| format!("running nix build {installable}"))?;
            ensure!(output.status.success(), "nix build {installable} failed");
            Ok(PathBuf::from(String::from_utf8(output.stdout)?.trim()))
        };
        let belmont = build(&format!("{flake}#belmont"), &[])?.join("bin/belmont");
        let pinned = ["--inputs-from", flake.as_str()];
        let qemu = build("nixpkgs#qemu_kvm", &pinned)?.join("bin/qemu-system-x86_64");
        let firmware = build("nixpkgs#OVMF.fd", &pinned)?.join("FV");
        let log = File::create(dir.join("belmont.log"))?;
        Ok(Cluster {
            dir,
            belmont,
            qemu,
            firmware,
            log,
            guests: BTreeMap::new(),
            terminals: 0,
        })
    }

    /// Returns the copy of the infra directory.
    fn infra_root(&self) -> PathBuf {
        self.dir.join("infra")
    }

    /// Returns the cluster's directory in the infra copy.
    fn infra(&self) -> PathBuf {
        self.infra_root().join("clusters/test")
    }

    /// Replaces `from` with `to` in `host`'s line of `key` in cluster.toml.
    fn declare(&self, host: &str, key: &str, from: &str, to: &str) -> Result<()> {
        let path = self.infra().join("cluster.toml");
        let text = fs_err::read_to_string(&path)?;
        let (from, to) = (format!("{key} = {from}"), format!("{key} = {to}"));
        let mut found = false;
        let edited: Vec<String> = text
            .lines()
            .map(|line| {
                if line.starts_with(&format!("{host} = ")) && line.contains(&from) {
                    found = true;
                    line.replacen(&from, &to, 1)
                } else {
                    line.to_owned()
                }
            })
            .collect();
        ensure!(found, "expected {host}'s line to state `{from}`");
        fs_err::write(&path, edited.join("\n") + "\n")?;
        Ok(())
    }

    /// Boots `guest` from its disk, its first interface on user networking and its second on the
    /// mesh it shares with the other guest.
    fn boot(&mut self, guest: &'static str) -> Result<()> {
        let (_, mac, memory, processors) = GUESTS
            .into_iter()
            .find(|(name, ..)| *name == guest)
            .context("a declared guest")?;
        let peer = GUESTS
            .into_iter()
            .map(|(name, ..)| name)
            .find(|name| *name != guest)
            .context("a peer")?;
        let dir = self.dir.join(guest);
        let variables = dir.join("variables.fd");
        if !variables.exists() {
            fs_err::copy(self.firmware.join("OVMF_VARS.fd"), &variables)?;
            fs_err::set_permissions(&variables, Permissions::from_mode(0o644))?;
        }
        let path = |name: &str| dir.join(name).display().to_string();
        let mesh = |name: &str| self.dir.join(format!("{name}.mesh")).display().to_string();
        let child = Command::new(&self.qemu)
            .args([
                "-enable-kvm",
                "-machine",
                "q35",
                "-cpu",
                "host",
                "-display",
                "none",
            ])
            .args(["-m", &memory.to_string(), "-smp", &processors.to_string()])
            .args([
                "-chardev",
                &format!(
                    "socket,id=serial,path={},server=on,wait=off,logfile={}",
                    path("serial.sock"),
                    path("serial.log")
                ),
            ])
            .args(["-serial", "chardev:serial"])
            .args([
                "-drive",
                &format!(
                    "if=pflash,format=raw,readonly=on,file={}",
                    self.firmware.join("OVMF_CODE.fd").display()
                ),
            ])
            .args([
                "-drive",
                &format!("if=pflash,format=raw,file={}", variables.display()),
            ])
            .args([
                "-drive",
                &format!("if=virtio,format=raw,file={}", path("disk.raw")),
            ])
            .args([
                "-netdev",
                "user,id=internet",
                "-device",
                "virtio-net-pci,netdev=internet,romfile=",
            ])
            .args([
                "-netdev",
                &format!(
                    "dgram,id=mesh,local.type=unix,local.path={},remote.type=unix,remote.path={}",
                    mesh(guest),
                    mesh(peer)
                ),
            ])
            .args([
                "-device",
                &format!("virtio-net-pci,netdev=mesh,mac=52:54:00:be:00:{mac},romfile="),
            ])
            .stdin(Stdio::null())
            .stdout(File::create(dir.join("qemu.log"))?)
            .stderr(File::create(dir.join("qemu.err"))?)
            .spawn()
            .context("starting QEMU")?;
        self.guests.insert(guest, child);
        Ok(())
    }

    /// Runs `belmont` with `arguments` within [`COMMAND`].
    fn belmont(&mut self, arguments: &[&str]) -> Result<Output> {
        self.belmont_with(arguments, "", COMMAND, &[])
    }

    /// Runs `belmont` with `arguments` within `deadline`.
    fn belmont_within(&mut self, arguments: &[&str], deadline: Duration) -> Result<Output> {
        self.belmont_with(arguments, "", deadline, &[])
    }

    /// Starts listing each `nix` process on `guest` once a second, as root, into
    /// `<guest>/nix.log`, until the returned [`Sampler`] reads it. The host's daemon runs as
    /// `nix-daemon` and its switch's profile as `nix-env`, so the list holds an evaluation alone.
    fn sample(&mut self, guest: &str) -> Result<Sampler> {
        let path = self.dir.join(guest).join("nix.log");
        let script =
            "command -v pgrep > /dev/null || exit 3; while :; do pgrep -a -x nix; sleep 1; done";
        let mut command = Command::new(&self.belmont);
        command
            .args(["exec", &format!("root@{guest}"), "--", "sh", "-c", script])
            .current_dir(&self.dir)
            .env("BELMONT_INFRA", self.infra_root())
            .env("BELMONT_SEED", self.dir.join("seed"))
            .env("USER", USER)
            .stdin(Stdio::null())
            .stdout(File::create(&path)?)
            .stderr(Stdio::null());
        Ok(Sampler {
            child: command.spawn()?,
            path,
        })
    }

    /// Runs `belmont exec <target> -- <command>` within [`COMMAND`].
    fn exec(&mut self, target: &str, command: &[&str]) -> Result<Output> {
        let arguments: Vec<&str> = ["exec", target, "--"]
            .into_iter()
            .chain(command.iter().copied())
            .collect();
        self.belmont(&arguments)
    }

    /// Runs `belmont` with `arguments`, `input` on its standard input and `environment` beside
    /// the test's settings, in the scratch directory, and kills it after `deadline`.
    fn belmont_with(
        &mut self,
        arguments: &[&str],
        input: &str,
        deadline: Duration,
        environment: &[(&str, &str)],
    ) -> Result<Output> {
        let mut command = Command::new(&self.belmont);
        command.args(arguments);
        let output = self.run(command, input, deadline, environment)?;
        writeln!(self.log, "$ belmont {}\n{output}", arguments.join(" "))?;
        Ok(output)
    }

    /// Runs `command` with the test's settings, as [`Cluster::belmont_with`] describes.
    fn run(
        &self,
        mut command: Command,
        input: &str,
        deadline: Duration,
        environment: &[(&str, &str)],
    ) -> Result<Output> {
        let (stdout, stderr) = (self.dir.join(".stdout"), self.dir.join(".stderr"));
        command
            .current_dir(&self.dir)
            .env("BELMONT_INFRA", self.infra_root())
            .env("BELMONT_SEED", self.dir.join("seed"))
            .env("USER", USER)
            .envs(environment.iter().copied())
            .stdin(Stdio::piped())
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?);
        let mut child = command.spawn()?;
        child
            .stdin
            .take()
            .context("standard input")?
            .write_all(input.as_bytes())?;
        let status = wait(&mut child, deadline)?;
        Ok(Output {
            status,
            stdout: fs_err::read_to_string(&stdout)?,
            stderr: fs_err::read_to_string(&stderr)?,
        })
    }

    /// Opens a session on `target` in a pseudo-terminal, types `lines` into it, and kills the
    /// client, which detaches the session. Returns what the terminal showed.
    fn session(&mut self, target: &str, lines: &[&str]) -> Result<String> {
        let mut input = String::new();
        for line in lines {
            writeln!(input, "{line}")?;
        }
        let terminal = self.terminal(target)?;
        sleep(Duration::from_secs(10));
        terminal.finish(self, &input)
    }

    /// Waits until `belmont exec` lists `target`'s session as detached, attaches to it, and
    /// requires the state an earlier session set.
    fn attached(&mut self, target: &str) -> Result<()> {
        let (user, host) = target.split_once('@').context("a `<user>@<host>` target")?;
        self.eventually(
            &format!("a detached session of {target}"),
            COMMAND,
            |cluster| {
                let listed = cluster.belmont_with(&["exec"], "", COMMAND, &[("USER", user)])?;
                let listed = listed.success()?;
                Ok(listed
                    .lines()
                    .any(|line| {
                        line.starts_with(&format!("{host} ")) && line.ends_with(" detached")
                    })
                    .then_some(()))
            },
        )?;
        let shown = self.session(target, &["echo state=$E2E_STATE"])?;
        ensure!(
            shown.contains("state=kept-42"),
            "expected the attached session to hold E2E_STATE, found {shown}"
        );
        Ok(())
    }

    /// Starts `belmont exec <target>` under `script`, which gives it a pseudo-terminal, and
    /// returns it running, its terminal's output in a file of its own.
    fn terminal(&mut self, target: &str) -> Result<Terminal> {
        let line = format!("{} exec {target}", self.belmont.display());
        let mut command = Command::new("script");
        command.args(["--quiet", "--flush", "--command", &line, "/dev/null"]);
        let index = self.terminals;
        self.terminals += 1;
        let output = self.dir.join(format!(".terminal-{index}"));
        command
            .current_dir(&self.dir)
            .env("BELMONT_INFRA", self.infra_root())
            .env("BELMONT_SEED", self.dir.join("seed"))
            .env("USER", USER)
            .env("TERM", "xterm")
            .stdin(Stdio::piped())
            .stdout(File::create(&output)?)
            .stderr(File::create(
                self.dir.join(format!(".terminal-{index}.err")),
            )?);
        let mut child = command.spawn().context("running script")?;
        let stdin = child.stdin.take().context("standard input")?;
        Ok(Terminal {
            target: target.to_owned(),
            child,
            stdin,
            output,
        })
    }

    /// Starts `belmont` with `arguments` in the background, its standard output in the scratch
    /// directory's `<name>.out`, and returns it running.
    fn background(&self, arguments: &[&str], name: &str) -> Result<Background> {
        let output = self.dir.join(format!("{name}.out"));
        let child = Command::new(&self.belmont)
            .args(arguments)
            .current_dir(&self.dir)
            .env("BELMONT_INFRA", self.infra_root())
            .env("BELMONT_SEED", self.dir.join("seed"))
            .env("USER", USER)
            .stdin(Stdio::null())
            .stdout(File::create(&output)?)
            .stderr(File::create(self.dir.join(format!("{name}.err")))?)
            .spawn()
            .with_context(|| format!("running belmont {}", arguments.join(" ")))?;
        Ok(Background { child, output })
    }

    /// Returns `topic`'s records authored by `host`, as `belmont read` prints them once a
    /// declaration names the author.
    fn records(&mut self, topic: &str, host: &str) -> Result<Vec<String>> {
        let records = self.belmont(&["read", topic])?.success()?;
        Ok(records
            .lines()
            .filter(|line| line.split(' ').nth(2) == Some(host))
            .map(str::to_owned)
            .collect())
    }

    /// Returns each line `b`'s unit `reader` logged, without its time: the secret it read, or
    /// `absent`, each time that changed.
    fn read_secret(&mut self) -> Result<Vec<String>> {
        let log = self
            .exec("root@b", &["cat", "/var/lib/reader/log"])?
            .success()?;
        Ok(log
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, read)| read.to_owned()))
            .collect())
    }

    /// Declares `setting` for `b` beside [`SETTINGS`], locks, and declares [`SETTINGS`] again
    /// for the next lock; returns the line of `b`'s failed switch, which holds `reason`.
    fn refused(&mut self, setting: &str, reason: &str) -> Result<String> {
        let bad = format!("[\"console\", \"reader\", \"{setting}\"]");
        self.declare("b", "settings", SETTINGS, &bad)?;
        self.belmont(&["lock"])?.success()?;
        self.declare("b", "settings", &bad, SETTINGS)?;
        self.failed("b", reason)
    }

    /// Waits until `host`'s newest `Status` is a failed switch whose line holds `reason`, and
    /// returns that line.
    fn failed(&mut self, host: &str, reason: &str) -> Result<String> {
        self.eventually(
            &format!("{host}'s failed switch: {reason}"),
            CONVERGE,
            |cluster| {
                let statuses = cluster.records("status", host)?;
                Ok(statuses
                    .last()
                    .filter(|status| {
                        status.contains(" failed to switch to ") && status.contains(reason)
                    })
                    .cloned())
            },
        )
    }

    /// Requires `host` to run `system`.
    fn runs(&mut self, host: &str, system: &str) -> Result<()> {
        let running = self
            .exec(
                &format!("root@{host}"),
                &["readlink", "/run/current-system"],
            )?
            .success()?;
        ensure!(
            running.trim() == system,
            "expected {host} on {system}, found {running}"
        );
        Ok(())
    }

    /// Returns the overview's rows by host.
    fn overview(&mut self) -> Result<BTreeMap<String, Row>> {
        let table = self.belmont(&[])?.success()?;
        table.lines().skip(1).map(Row::from_line).collect()
    }

    /// Waits until `host`'s newest `Deploy` and newest `Status` agree.
    fn converged(&mut self, host: &str) -> Result<()> {
        self.eventually(
            &format!("{host} running what is declared"),
            CONVERGE,
            |cluster| {
                Ok(cluster
                    .overview()?
                    .get(host)
                    .is_some_and(|row| row.agree)
                    .then_some(()))
            },
        )
    }

    /// Calls `check` every 15 s until it returns a value, and refuses after `deadline` with the
    /// last error `check` returned.
    fn eventually<T>(
        &mut self,
        what: &str,
        deadline: Duration,
        mut check: impl FnMut(&mut Cluster) -> Result<Option<T>>,
    ) -> Result<T> {
        let start = Instant::now();
        let mut last = None;
        loop {
            match check(self) {
                Ok(Some(value)) => return Ok(value),
                Ok(None) => {}
                Err(error) => last = Some(format!("{error:#}")),
            }
            if start.elapsed() > deadline {
                bail!(
                    "expected {what} within {deadline:?}{}",
                    last.map(|error| format!("; the last check failed: {error}"))
                        .unwrap_or_default()
                );
            }
            sleep(Duration::from_secs(15));
        }
    }
}

/// A `belmont exec` listing each `nix` process on a guest once a second into a file.
struct Sampler {
    child: Child,
    path: PathBuf,
}

impl Sampler {
    /// Stops the sampling, and refuses when it saw a `nix` process or ended early.
    fn evaluated_nothing(mut self) -> Result<()> {
        let ended = self.child.try_wait()?;
        self.child.kill().ok();
        self.child.wait()?;
        ensure!(
            ended.is_none(),
            "expected the sampling of `nix` processes to last the checkpoint, found it ending with \
             {ended:?}"
        );
        let seen = fs_err::read_to_string(&self.path)?;
        ensure!(
            seen.is_empty(),
            "expected no `nix` process on the builder, found {seen}"
        );
        Ok(())
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        for guest in self.guests.values_mut() {
            guest.kill().ok();
            guest.wait().ok();
        }
    }
}

/// A `belmont exec` session running in a pseudo-terminal: its target, the `script` process, its
/// input, and the file its terminal's output reaches.
struct Terminal {
    target: String,
    child: Child,
    stdin: std::process::ChildStdin,
    output: PathBuf,
}

impl Terminal {
    /// Types `input`, waits for the terminal to settle, and kills the client, which detaches the
    /// session. Returns what the terminal showed, and logs it to `cluster`'s log.
    fn finish(mut self, cluster: &mut Cluster, input: &str) -> Result<String> {
        self.stdin.write_all(input.as_bytes())?;
        sleep(Duration::from_secs(10));
        self.child.kill()?;
        self.child.wait()?;
        let shown = fs_err::read_to_string(&self.output)?;
        writeln!(
            cluster.log,
            "$ script belmont exec {}\n<<< {input}>>> {shown}",
            self.target
        )?;
        Ok(shown)
    }
}

/// A `belmont` command running in the background, killed on drop, and the file its standard
/// output reaches.
struct Background {
    child: Child,
    output: PathBuf,
}

impl Drop for Background {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// One host's row of the overview.
#[derive(Debug, Clone)]
struct Row {
    host: String,
    deployed: String,
    running: String,
    running_at: String,
    agree: bool,
}

impl Row {
    /// Reads a row of the overview: `HOST DEPLOYED AT RUNNING AT AGREE`, where an error's cell
    /// holds single spaces.
    fn from_line(line: &str) -> Result<(String, Row)> {
        let cells: Vec<&str> = line
            .split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .collect();
        let [host, deployed, _, running, running_at, agree] = cells[..] else {
            bail!("expected six cells in the overview's row, found `{line}`");
        };
        let row = Row {
            host: host.to_owned(),
            deployed: deployed.to_owned(),
            running: running.to_owned(),
            running_at: running_at.to_owned(),
            agree: agree == "yes",
        };
        Ok((row.host.clone(), row))
    }
}

/// A finished command: its exit status and its output.
struct Output {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

impl Output {
    /// Returns standard output when the command succeeded.
    fn success(self) -> Result<String> {
        ensure!(self.status.success(), "expected success, found {self}");
        Ok(self.stdout)
    }
}

impl std::fmt::Display for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}\n--- stdout\n{}--- stderr\n{}",
            self.status, self.stdout, self.stderr
        )
    }
}

/// Waits for `child` to exit, and kills it after `deadline`.
fn wait(child: &mut Child, deadline: Duration) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() > deadline {
            child.kill().ok();
            child.wait().ok();
            bail!("the command outlasted {deadline:?}");
        }
        sleep(Duration::from_millis(100));
    }
}

/// Copies the directory `from` to `to`, writable.
fn copy(from: &Path, to: &Path) -> Result<()> {
    fs_err::create_dir_all(to)?;
    for entry in fs_err::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy(&entry.path(), &target)?;
        } else {
            fs_err::copy(entry.path(), &target)?;
            fs_err::set_permissions(&target, Permissions::from_mode(0o644))?;
        }
    }
    Ok(())
}
