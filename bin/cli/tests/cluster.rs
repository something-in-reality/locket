//! The end-to-end test: two QEMU guests, booted from belmont's own images, form the cluster
//! `tests/cluster/infra` declares, and the `belmont` command drives them through [`CHECKPOINTS`]
//! in order, failing at the first that does not hold.
//!
//! It needs Linux, KVM and nix with flakes, and the network: the guests fetch nixpkgs, substitute
//! from the public cache and reach each other through n0's relays. It is ignored by default:
//!
//! ```text
//! cargo test -p belmont --test cluster -- --ignored --nocapture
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
const CHECKPOINTS: [(&str, Checkpoint); 10] = [
    ("1. build", build),
    ("2. the first host", first_host),
    ("3. publish", publish),
    ("4. the second host", second_host),
    ("5. exec", exec),
    ("6. a change", change),
    ("7. a bad change", bad_change),
    ("8. a reboot", reboot),
    ("9. home sync", home),
    ("11. apps", apps),
];

/// The cluster's guests: name, the last byte of the mesh interface's MAC address, memory in MiB,
/// and processors.
const GUESTS: [(&str, &str, u32, u32); 2] = [("a", "0a", 8192, 8), ("b", "0b", 4096, 4)];

/// The cluster's declared user.
const USER: &str = "tester";

/// How long a guest takes to boot and serve.
const BOOT: Duration = Duration::from_mins(5);

/// How long a declaration takes to reach a host: built, installed and switched to.
const CONVERGE: Duration = Duration::from_mins(45);

/// The number of home edits made on each host in checkpoint 9.
const EDITS: u32 = 10;

/// How long a home edit takes to reach the other host, from the start of the command that makes
/// it to the end of the command that sees it.
const EDIT: Duration = Duration::from_secs(20);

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
/// `seed new`, a `lock` that writes its files and publishes nothing, then each guest's image.
fn build(cluster: &mut Cluster) -> Result<()> {
    cluster.belmont(&["seed", "new"])?.success()?;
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
/// serves.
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
        status.contains(" running "),
        "expected a's `Status` of the system it runs, found {status}"
    );
    Ok(())
}

/// Checkpoint 3: `lock` publishes; `a`'s builder appends a `Deploy` for each host; the overview
/// shows both declared and `a` running what is declared; `read` prints each topic's records.
fn publish(cluster: &mut Cluster) -> Result<()> {
    let published = cluster.belmont(&["lock"])?.success()?;
    ensure!(
        published.contains("object host `a` holds it"),
        "expected `lock` to publish to `a`, found {published}"
    );
    cluster.eventually("a `Deploy` for each host", CONVERGE, |cluster| {
        let overview = cluster.overview()?;
        Ok(
            (overview["a"].agree && overview["b"].declared.starts_with("/nix/store/"))
                .then_some(()),
        )
    })?;
    for topic in ["declaration", "deploy", "status"] {
        let records = cluster.belmont(&["read", topic])?.success()?;
        ensure!(
            !records.is_empty(),
            "expected records in `{topic}`, found none"
        );
    }
    Ok(())
}

/// Checkpoint 4: `b` boots the generic image, installs its closure from `a`, switches, agrees,
/// and runs under its declared name.
fn second_host(cluster: &mut Cluster) -> Result<()> {
    cluster.boot("b")?;
    cluster.converged("b")?;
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
/// state.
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
    Ok(())
}

/// Checkpoint 6: A package added to `b`: `b` converges while its session survives, and `a` keeps
/// its system.
fn change(cluster: &mut Cluster) -> Result<()> {
    let before = cluster.overview()?;
    fs_err::create_dir_all(cluster.infra_root().join("features/hello"))?;
    fs_err::write(cluster.infra_root().join("features/hello/default.nix"), "")?;
    cluster.declare(
        "b",
        "features",
        "[\"vm\", \"curl\"]",
        "[\"vm\", \"curl\", \"hello\"]",
    )?;
    cluster.belmont(&["lock"])?.success()?;
    cluster.eventually("b's new system", CONVERGE, |cluster| {
        let overview = cluster.overview()?;
        let b = &overview["b"];
        Ok((b.agree && b.running != before["b"].running).then_some(()))
    })?;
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

/// Checkpoint 7: A system on which `belmont.service` cannot start: `b` switches back and appends a
/// failed `Status`, exec still answers, and no retry follows; the repaired declaration converges.
fn bad_change(cluster: &mut Cluster) -> Result<()> {
    let good = cluster.overview()?["b"].running.clone();
    let broken = cluster.infra_root().join("settings/broken");
    fs_err::create_dir_all(&broken)?;
    fs_err::write(
        broken.join("default.nix"),
        "# A belmont.service that cannot start.\n{ nixos.systemd.services.belmont.serviceConfig.\
         ExecStartPre = \"/run/current-system/sw/bin/false\"; }\n",
    )?;
    cluster.declare(
        "b",
        "settings",
        "[\"console\"]",
        "[\"console\", \"broken\"]",
    )?;
    cluster.belmont(&["lock"])?.success()?;
    let failed = cluster.eventually("b's failed switch", CONVERGE, |cluster| {
        let b = cluster.overview()?.remove("b").context("b's row")?;
        Ok(b.agreement.starts_with("no: switch failed").then_some(b))
    })?;
    let running = cluster
        .exec("root@b", &["readlink", "/run/current-system"])?
        .success()?;
    ensure!(
        running.trim() == good,
        "expected b back on {good}, found {running}"
    );
    let statuses = cluster.records("status", "b")?;
    ensure!(
        statuses
            .last()
            .is_some_and(|status| status.contains(" failed to switch to ")),
        "expected b's newest `Status` to be the failed switch, found {statuses:?}"
    );
    sleep(Duration::from_mins(3));
    ensure!(
        cluster.records("status", "b")? == statuses,
        "expected no retry of the failed switch ({})",
        failed.agreement
    );

    cluster.declare(
        "b",
        "settings",
        "[\"console\", \"broken\"]",
        "[\"console\"]",
    )?;
    cluster.belmont(&["lock"])?.success()?;
    cluster.converged("b")?;
    Ok(())
}

/// Checkpoint 8: Each guest reboots into the system it ran, and `a`'s log still holds every record.
fn reboot(cluster: &mut Cluster) -> Result<()> {
    let topics = ["declaration", "deploy", "status"];
    let mut records = BTreeMap::new();
    for topic in topics {
        records.insert(topic, cluster.belmont(&["read", topic])?.success()?);
    }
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
    Ok(())
}

/// Checkpoint 9: with a `.belmontignore` admitting `code`, a file written in the user's home on
/// `a` reaches `b` with its mode, [`EDITS`] edits in each direction, alternating, each reach the
/// other host within [`EDIT`] of the command that makes it, and a file outside `code` stays.
fn home(cluster: &mut Cluster) -> Result<()> {
    let (on_a, on_b) = (format!("{USER}@a"), format!("{USER}@b"));
    let write = "printf '/*\\n!/.belmontignore\\n!/code\\n' > ~/.belmontignore && mkdir -p ~/code \
                 && printf 'written on a\\n' > ~/code/note && chmod 750 ~/code/note \
                 && printf 'stays on a\\n' > ~/outside";
    cluster.exec(&on_a, &["sh", "-c", write])?.success()?;
    let shown = "stat -c %a ~/code/note && cat ~/code/note";
    cluster.eventually("a's note on b", Duration::from_mins(10), |cluster| {
        let note = cluster.exec(&on_b, &["sh", "-c", shown])?;
        Ok((note.status.success() && note.stdout == "750\nwritten on a\n").then_some(()))
    })?;
    for round in 1..=EDITS {
        for (from, to) in [(&on_b, &on_a), (&on_a, &on_b)] {
            let line = format!("edit {round} from {from}");
            let edit = format!("printf '{line}\\n' >> ~/code/note");
            let arrived = format!(
                "timeout {} sh -c 'until [ \"$(tail -n 1 ~/code/note)\" = \"{line}\" ]; do sleep \
                 0.1; done'",
                EDIT.as_secs()
            );
            let start = Instant::now();
            cluster.exec(from, &["sh", "-c", &edit])?.success()?;
            let waited = cluster.exec(to, &["sh", "-c", &arrived])?;
            let elapsed = start.elapsed();
            ensure!(
                waited.status.success() && elapsed <= EDIT,
                "expected `{line}` on {to} within {EDIT:?}, found it after {elapsed:?} ({waited})"
            );
            writeln!(cluster.log, "`{line}` reached {to} after {elapsed:?}")?;
        }
    }
    let outside = cluster.exec(&on_b, &["sh", "-c", "test -e ~/outside"])?;
    ensure!(
        !outside.status.success(),
        "expected ~/outside to stay on a, found it on b"
    );
    Ok(())
}

/// Checkpoint 11: the `status` app of the belmont under test, declared on `a`, answers
/// `status.localhost` on `a` with both hosts, and on `b` through `a`; an unknown name is a 404.
/// `a` switches itself, which restarts its builder mid-pass, and the log holds no failed `Deploy`.
fn apps(cluster: &mut Cluster) -> Result<()> {
    let before = cluster.overview()?;
    let lock = fs_err::read_to_string(cluster.infra().join("cluster.lock"))?;
    let source = lock
        .lines()
        .find_map(|line| line.strip_prefix("locked = \"path:"))
        .and_then(|rest| rest.split('?').next())
        .context("the belmont pin's source in cluster.lock")?
        .to_owned();
    let path = cluster.infra().join("cluster.toml");
    let declaration = fs_err::read_to_string(&path)?;
    fs_err::write(
        &path,
        format!(
            "{declaration}\n[apps.status]\nsource = \"path:{source}#status\"\nhosts  = [\"a\"]\n"
        ),
    )?;
    cluster.belmont(&["lock"])?.success()?;
    cluster.eventually("a's system with the app", CONVERGE, |cluster| {
        let a = cluster.overview()?.remove("a").context("a's row")?;
        Ok((a.agree && a.running != before["a"].running).then_some(()))
    })?;
    for guest in ["a", "b"] {
        let page = cluster.exec(
            &format!("root@{guest}"),
            &["curl", "--silent", "--fail", "http://status.localhost/"],
        )?;
        let page = page.success()?;
        ensure!(
            page.contains("<tr><td>a</td>") && page.contains("<tr><td>b</td>"),
            "expected the status page on {guest} to name both hosts, found {page}"
        );
    }
    let deploys = cluster.belmont(&["read", "deploy"])?.success()?;
    let failed: Vec<&str> = deploys
        .lines()
        .filter(|line| line.contains(" failed: "))
        .collect();
    ensure!(
        failed.is_empty(),
        "expected a's switch of itself to leave no failed `Deploy`, found {failed:?}"
    );
    let unknown = cluster.exec(
        "root@b",
        &[
            "curl",
            "--silent",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
            "http://unknown.localhost/",
        ],
    )?;
    let code = unknown.success()?;
    ensure!(
        code == "404",
        "expected 404 for an unknown app, found {code}"
    );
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
                "virtio-net-pci,netdev=internet",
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
                &format!("virtio-net-pci,netdev=mesh,mac=52:54:00:be:00:{mac}"),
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
        self.terminal(target, &input)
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
        let shown = self.terminal(target, "echo state=$E2E_STATE\n")?;
        ensure!(
            shown.contains("state=kept-42"),
            "expected the attached session to hold E2E_STATE, found {shown}"
        );
        Ok(())
    }

    /// Runs `belmont exec <target>` under `script`, which gives it a pseudo-terminal, types
    /// `input`, waits for the terminal to settle, and kills the client.
    fn terminal(&mut self, target: &str, input: &str) -> Result<String> {
        let line = format!("{} exec {target}", self.belmont.display());
        let mut command = Command::new("script");
        command.args(["--quiet", "--flush", "--command", &line, "/dev/null"]);
        let (stdout, stderr) = (self.dir.join(".terminal"), self.dir.join(".terminal.err"));
        command
            .current_dir(&self.dir)
            .env("BELMONT_INFRA", self.infra_root())
            .env("BELMONT_SEED", self.dir.join("seed"))
            .env("USER", USER)
            .env("TERM", "xterm")
            .stdin(Stdio::piped())
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?);
        let mut child = command.spawn().context("running script")?;
        let mut stdin = child.stdin.take().context("standard input")?;
        sleep(Duration::from_secs(10));
        stdin.write_all(input.as_bytes())?;
        sleep(Duration::from_secs(10));
        child.kill()?;
        child.wait()?;
        drop(stdin);
        let shown = fs_err::read_to_string(&stdout)?;
        writeln!(
            self.log,
            "$ script belmont exec {target}\n<<< {input}>>> {shown}"
        )?;
        Ok(shown)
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

impl Drop for Cluster {
    fn drop(&mut self) {
        for guest in self.guests.values_mut() {
            guest.kill().ok();
            guest.wait().ok();
        }
    }
}

/// One host's row of the overview.
#[derive(Debug, Clone)]
struct Row {
    host: String,
    declared: String,
    running: String,
    running_at: String,
    agree: bool,
    agreement: String,
}

impl Row {
    /// Reads a row of the overview: `HOST DECLARED AT RUNNING AT AGREE`, where an error's cell
    /// holds single spaces.
    fn from_line(line: &str) -> Result<(String, Row)> {
        let cells: Vec<&str> = line
            .split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .collect();
        let [host, declared, _, running, running_at, agree] = cells[..] else {
            bail!("expected six cells in the overview's row, found `{line}`");
        };
        let row = Row {
            host: host.to_owned(),
            declared: declared.to_owned(),
            running: running.to_owned(),
            running_at: running_at.to_owned(),
            agree: agree == "yes",
            agreement: agree.to_owned(),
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
