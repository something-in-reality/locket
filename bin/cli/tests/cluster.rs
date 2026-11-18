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
const CHECKPOINTS: [(&str, Checkpoint); 12] = [
    ("1. build", build),
    ("2. the first host", first_host),
    ("3. publish", publish),
    ("4. the second host", second_host),
    ("5. exec", exec),
    ("6. a change", change),
    ("7. a secret's change", secret),
    ("8. two bad changes", bad_changes),
    ("9. a reboot", reboot),
    ("10. a wiped state directory", wipe),
    ("11. a crash", crash),
    ("12. a fallback", fallback),
];

/// The cluster's guests: name, the last byte of the shared link's MAC address and of its IPv4
/// address in [`SHARED`], memory in MiB, and processors.
const GUESTS: [(&str, u8, u32, u32); 2] = [("a", 10, 8192, 8), ("b", 11, 4096, 4)];

/// The private IPv4 network of the link the guests share, a /24.
const SHARED: &str = "10.99.0";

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

/// The plaintext of the secret the test seals for its user.
const TOKEN: &str = "a token for tester";

/// Checkpoint 1: `belmont` and the images, built by the command in a copy of the infra directory
/// that was never applied: `seed new`, a secret sealed for the user and the secret `b`'s unit
/// `reader` reads, then each guest's image, whose first `build` writes cluster.lock.
fn build(cluster: &mut Cluster) -> Result<()> {
    cluster.belmont(&["seed", "new"])?.success()?;
    cluster
        .belmont_with(&["secret", SECRET], "first\n", COMMAND, &[])?
        .success()?;
    cluster
        .belmont_with(
            &["secret", "users/tester/home/.e2e-token.secret"],
            TOKEN,
            COMMAND,
            &[],
        )?
        .success()?;
    for (guest, ..) in GUESTS {
        let built = cluster
            .belmont_within(&["build", guest], Duration::from_mins(60))?
            .success()?;
        let kind = if guest == "a" {
            "own image"
        } else {
            "the base"
        };
        ensure!(
            built.contains(kind),
            "expected `build {guest}` to write the {kind} image, found {built}"
        );
        ensure!(
            cluster.infra().join("cluster.lock").exists(),
            "expected `build` to write cluster.lock"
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

/// Checkpoint 3: `apply` plans both hosts as new against no declaration, publishes, and reports
/// `a` running its system and `b`'s build, while `a`'s builder evaluates nothing; an
/// interrupt then ends it, exiting 130 and saying the cluster keeps converging. `a` reads the
/// secret sealed for it. An unchanged `apply --dry-run` plans both hosts unchanged and appends
/// nothing. `read` prints each topic's records, `a` named as the author of its `Status`.
fn publish(cluster: &mut Cluster) -> Result<()> {
    let sampler = cluster.sample("a")?;
    let mut applying = cluster.background(&["apply"], "apply")?;
    cluster.eventually("apply reporting a running and b built", CONVERGE, |_| {
        let printed = fs_err::read_to_string(&applying.output)?;
        if let Some(status) = applying.child.try_wait()? {
            bail!("expected apply to keep reporting, found it exiting {status} after {printed}");
        }
        Ok(["a  running ", "b  built "]
            .iter()
            .all(|line| printed.contains(line))
            .then_some(()))
    })?;
    let (status, printed, said) = applying.interrupt(cluster)?;
    for line in ["a  new ", "b  new ", "a  running ", "b  built "] {
        ensure!(
            printed.lines().any(|printed| printed.starts_with(line)),
            "expected apply to print `{line}`, found {printed}"
        );
    }
    ensure!(
        said.contains("against no declaration")
            && said.contains("object host `a` holds")
            && said.contains("interrupted; the cluster keeps converging"),
        "expected apply to say what it did and that the cluster keeps converging, found {said}"
    );
    ensure!(
        status.code() == Some(130),
        "expected an interrupted apply to exit 130, found {status}"
    );
    sampler.evaluated_nothing()?;
    let token = cluster
        .exec(&format!("{USER}@a"), &["cat", ".e2e-token"])?
        .success()?;
    ensure!(
        token == TOKEN,
        "expected a to read its secret, found {token:?}"
    );
    let declared = cluster.belmont(&["read", "declaration"])?.success()?;
    let start = Instant::now();
    let planned = cluster.belmont(&["apply", "--dry-run"])?;
    eprintln!(
        "an unchanged `apply --dry-run` plans in {:.1?}",
        start.elapsed()
    );
    let plan = planned.success()?;
    ensure!(
        plan.lines().count() == 2 && plan.lines().all(|line| line.contains("  unchanged  ")),
        "expected an unchanged directory to plan both hosts unchanged, found {plan}"
    );
    ensure!(
        cluster.belmont(&["read", "declaration"])?.success()? == declared,
        "expected `apply --dry-run` to append nothing"
    );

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

/// Checkpoint 4: `b` boots the base image, installs its closure from `a`, switches, agrees,
/// runs under its declared name, and its unit `reader` reads the secret.
fn second_host(cluster: &mut Cluster) -> Result<()> {
    let start = Instant::now();
    cluster.boot("b")?;
    cluster.converged("b")?;
    eprintln!("b converged {:.0?} after it booted", start.elapsed());
    for guest in ["a", "b"] {
        let descriptors = cluster
            .exec(
                &format!("root@{guest}"),
                &[
                    "sh",
                    "-c",
                    "ls /proc/$(systemctl show --property=MainPID --value belmont)/fd | wc -l",
                ],
            )?
            .success()?;
        eprintln!(
            "{guest}'s belmont-nixos holds {} file descriptors",
            descriptors.trim()
        );
    }
    let (_, a, ..) = GUESTS[0];
    let flow = format!("dst={SHARED}.{a} ");
    cluster.eventually("a direct path from b to a", BOOT, |cluster| {
        let flows = cluster
            .exec("root@b", &["cat", "/proc/net/nf_conntrack"])?
            .success()?;
        Ok(flows
            .lines()
            .any(|line| line.contains(" udp ") && line.contains(&flow))
            .then_some(()))
    })?;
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

/// Checkpoint 6: A package added to `b`: `apply --dry-run` plans `b` changed and appends nothing;
/// `apply` plans it again, reports `b` built and running, and exits 0, while a client holds `b`'s
/// session and `a` builds without evaluating. The held session keeps its state across the switch,
/// and when the switch restarted `b`'s process, its client attached it again by itself and said
/// so. `a` keeps its system.
fn change(cluster: &mut Cluster) -> Result<()> {
    let before = cluster.hosts()?;
    let pid = |cluster: &mut Cluster| -> Result<String> {
        let shown = cluster.exec("root@b", &["systemctl", "show", "-P", "MainPID", "belmont"])?;
        Ok(shown.success()?.trim().to_owned())
    };
    let process = pid(cluster)?;
    let held = cluster.terminal(&format!("{USER}@b"))?;
    fs_err::create_dir_all(cluster.infra_root().join("features/hello"))?;
    fs_err::write(cluster.infra_root().join("features/hello/default.nix"), "")?;
    cluster.declare("b", "features", "[\"vm\"]", "[\"vm\", \"hello\"]")?;
    let declared = cluster.belmont(&["read", "declaration"])?.success()?;
    let plan = cluster.belmont(&["apply", "--dry-run"])?.success()?;
    ensure!(
        plan.lines().any(|line| line.starts_with("a  unchanged  "))
            && plan.lines().any(|line| line.starts_with("b  changes  ")),
        "expected the plan to keep a and change b, found {plan}"
    );
    ensure!(
        cluster.belmont(&["read", "declaration"])?.success()? == declared,
        "expected `apply --dry-run` to append nothing"
    );
    let sampler = cluster.sample("a")?;
    let applied = cluster.belmont_within(&["apply"], CONVERGE)?;
    let report = applied.success()?;
    for line in [
        "a  unchanged  ",
        "b  changes  ",
        "b  built  ",
        "b  running  ",
    ] {
        ensure!(
            report.lines().any(|printed| printed.starts_with(line)),
            "expected apply to print `{line}`, found {report}"
        );
    }
    let restarted = pid(cluster)? != process;
    let shown = held.finish(cluster, "echo held-$E2E_STATE\n")?;
    ensure!(
        shown.contains("held-kept-42"),
        "expected the held session to keep its state across the switch, found {shown:?}"
    );
    ensure!(
        !restarted || shown.contains("attaching session `"),
        "expected the client to attach the session again after b's process restarted, found \
         {shown:?}"
    );
    sampler.evaluated_nothing()?;
    let hello = cluster.exec(&format!("{USER}@b"), &["hello"])?.success()?;
    ensure!(
        hello.contains("Hello, world!"),
        "expected hello's greeting, found {hello}"
    );
    cluster.attached(&format!("{USER}@b"))?;
    let after = cluster.hosts()?;
    ensure!(
        after["a"].running == before["a"].running
            && after["a"].running_at == before["a"].running_at,
        "expected a to keep its system and its `Status`, found {:?} before and {:?} after",
        before["a"],
        after["a"]
    );
    Ok(())
}

/// Checkpoint 7: A change of the secret `b`'s unit `reader` reads, alone: `apply` reports `b`
/// running its new system, and `reader` reads the secret at every moment from the first time it
/// read it, then the new one.
fn secret(cluster: &mut Cluster) -> Result<()> {
    cluster
        .belmont_with(&["secret", SECRET], "second\n", COMMAND, &[])?
        .success()?;
    let report = cluster.belmont_within(&["apply"], CONVERGE)?.success()?;
    for line in ["a  unchanged  ", "b  changes  ", "b  running  "] {
        ensure!(
            report.lines().any(|printed| printed.starts_with(line)),
            "expected apply to print `{line}`, found {report}"
        );
    }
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
/// never reaches the log. Each time `apply` reports `b`'s failed switch and exits 1, `b` returns
/// to the system it ran, the system profile still names it, and no retry follows. The repaired
/// declaration converges.
fn bad_changes(cluster: &mut Cluster) -> Result<()> {
    let good = cluster.hosts()?["b"].running.clone();
    for (setting, reason) in [
        ("broken", "switch-to-configuration"),
        ("offline", "did not reach the log"),
    ] {
        let start = Instant::now();
        cluster.refused(setting, reason)?;
        eprintln!(
            "b refused `{setting}` {:.0?} after the apply began",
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
        let statuses = cluster.records("status", "b")?;
        sleep(Duration::from_mins(1));
        ensure!(
            cluster.records("status", "b")? == statuses,
            "expected no retry of the failed switch to `{setting}`"
        );
    }
    let diagnostics = cluster.belmont(&["read", "diagnostic"])?.success()?;
    for (guest, ..) in GUESTS {
        ensure!(
            diagnostics
                .lines()
                .any(|line| line.split(' ').nth(2) == Some(guest)),
            "expected a diagnostic from {guest}, found {diagnostics}"
        );
    }
    ensure!(
        diagnostics.lines().any(|line| {
            line.split(' ').nth(2) == Some("b")
                && line.contains(" belmont-switch.service warning: switching back")
                && line.contains("switch-to-configuration")
        }),
        "expected b's diagnostic of the failed switch, found {diagnostics}"
    );
    let repaired = cluster.belmont_within(&["apply"], CONVERGE)?.success()?;
    ensure!(
        repaired
            .lines()
            .any(|line| line.starts_with("b  changes  ")),
        "expected the repair to change b back, found {repaired}"
    );
    cluster.converged("b")?;
    Ok(())
}

/// Checkpoint 9: Each guest reboots into the system it ran, and `a`'s log still holds every record.
/// A `belmont read --follow` that runs across the reboots is admitted again by `a`'s new process
/// and prints the declaration an `apply` appends after them, which plans and finds every host
/// unchanged and running.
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
    let applied = cluster.belmont(&["apply"])?;
    ensure!(
        applied.status.success()
            && applied
                .stdout
                .lines()
                .all(|line| line.contains("  unchanged  "))
            && applied
                .stderr
                .contains("every host that changes runs its system"),
        "expected an unchanged apply to end at once, found {applied}"
    );
    cluster.eventually("the follower printing the new declaration", COMMAND, |_| {
        let printed = fs_err::read_to_string(&following.output)?;
        Ok((printed.lines().count() > declared).then_some(()))
    })?;
    Ok(())
}

/// Checkpoint 10: each host's state directory is emptied, while its process is stopped, of all
/// but what the cluster holds nowhere else, and the process starts over it. `b`'s holds its
/// journal's cursor, which goes. `a`'s holds the log and the cluster's only blob store, which
/// stay, and the builder's out-links and a cursor, which go.
///
/// Each host serves again and runs its declared system; `b` appends no `Status`; `reader` reads
/// the secret it read; and each forwarder, its cursor gone, saves a new one and appends its
/// journal again from the host's boot on, so the log holds those entries twice. The out-links
/// stay gone until the next `apply`, whose `Declaration` the builder builds each system for
/// again, linking it. The log holds every record it held.
fn wipe(cluster: &mut Cluster) -> Result<()> {
    let topics = ["declaration", "deploy", "status", "diagnostic"];
    let mut records = BTreeMap::new();
    for topic in topics {
        records.insert(topic, cluster.belmont(&["read", topic])?.success()?);
    }
    let statuses = cluster.records("status", "b")?;
    let read = cluster.read_secret()?;
    let held = cluster
        .exec("root@a", &["ls", "/var/lib/belmont"])?
        .success()?;
    for path in ["blobs", "builder", "journal-cursor", "log"] {
        ensure!(
            held.lines().any(|line| line == path),
            "expected a's state directory to hold `{path}`, found {held}"
        );
    }
    let links = |cluster: &mut Cluster| -> Result<usize> {
        let links = cluster.exec("root@a", &["ls", "/var/lib/belmont/builder/systems"])?;
        Ok(links.success()?.lines().count())
    };
    ensure!(links(cluster)? == 2, "expected an out-link for each host");

    // Empties `guest`'s state directory of all but the log and the blob store, and waits for
    // its new process.
    let empty = |cluster: &mut Cluster, guest: &str| -> Result<()> {
        let target = format!("root@{guest}");
        let process = |cluster: &mut Cluster| -> Result<String> {
            let show = ["systemctl", "show", "--property=MainPID", "--value"];
            let id = cluster.exec(&target, &[&show[..], &["belmont.service"]].concat())?;
            Ok(id.success()?.trim().to_owned())
        };
        let before = process(cluster)?;
        let wipe = "export PATH=/run/current-system/sw/bin; systemctl stop belmont.service \
                    && find /var/lib/belmont -mindepth 1 -maxdepth 1 ! -name log ! -name blobs \
                       -exec rm -rf {} + \
                    && systemctl start belmont.service";
        cluster.exec(
            &target,
            &["systemd-run", "--on-active=1", "/bin/sh", "-c", wipe],
        )?;
        let serving = format!("{guest} serving over its emptied state directory");
        cluster.eventually(&serving, BOOT, |cluster| {
            Ok(process(cluster).ok().filter(|id| *id != before))
        })?;
        Ok(())
    };
    // Returns what a line of `belmont read diagnostic` holds of its journal entry: the entry's
    // time, unit, priority and message, past the record's offset, time and author.
    fn entry(line: &str) -> &str {
        line.splitn(4, ' ').nth(3).unwrap_or_default()
    }
    // Waits for `guest`'s forwarder to save a new cursor and append again, after the `forwarded`
    // diagnostics the log held of it, an entry among them: its journal from its boot on.
    let forwards = |cluster: &mut Cluster, guest: &str, forwarded: &[String]| -> Result<()> {
        let target = format!("root@{guest}");
        let saved = format!("{guest}'s forwarder saving a new cursor");
        cluster.eventually(&saved, COMMAND, |cluster| {
            let cursor = ["test", "-s", "/var/lib/belmont/journal-cursor"];
            Ok(cluster
                .exec(&target, &cursor)?
                .status
                .success()
                .then_some(()))
        })?;
        let again = format!("an entry of {guest}'s journal appended again");
        cluster.eventually(&again, COMMAND, |cluster| {
            let held = cluster.records("diagnostic", guest)?;
            ensure!(
                held.starts_with(forwarded),
                "expected the log to hold every diagnostic of {guest} it held"
            );
            let again = held[forwarded.len()..]
                .iter()
                .any(|appended| forwarded.iter().any(|line| entry(line) == entry(appended)));
            Ok(again.then_some(()))
        })?;
        cluster.converged(guest)
    };

    let forwarded = cluster.records("diagnostic", "b")?;
    empty(cluster, "b")?;
    forwards(cluster, "b", &forwarded)?;
    ensure!(
        cluster.records("status", "b")? == statuses,
        "expected b to append no `Status` over its emptied state directory"
    );
    let after = cluster.read_secret()?;
    ensure!(
        after == read,
        "expected reader to read the secret throughout, found {after:?} after {read:?}"
    );

    let forwarded = cluster.records("diagnostic", "a")?;
    empty(cluster, "a")?;
    ensure!(
        links(cluster)? == 0,
        "expected a's out-links to stay gone until the next apply"
    );
    let applied = cluster.belmont_within(&["apply"], CONVERGE)?.success()?;
    ensure!(
        applied.lines().all(|line| line.contains("  unchanged  ")),
        "expected an unchanged apply, found {applied}"
    );
    forwards(cluster, "a", &forwarded)?;
    let declarations = cluster.belmont(&["read", "declaration"])?.success()?;
    let declared = declarations.lines().last().context("a declaration")?;
    let declared = declared.split(' ').next().context("its offset")?.to_owned();
    cluster.eventually(
        "a building and linking each system again",
        CONVERGE,
        |cluster| {
            let deploys = cluster.belmont(&["read", "deploy"])?.success()?;
            let built = format!(" from declaration {declared}: ");
            let built = deploys.lines().filter(|line| line.contains(&built)).count();
            Ok((built == 2 && links(cluster)? == 2).then_some(()))
        },
    )?;
    for topic in topics {
        let after = cluster.belmont(&["read", topic])?.success()?;
        ensure!(
            after.starts_with(&records[topic]),
            "expected the log to hold every `{topic}` record it held before the state \
             directories were emptied"
        );
    }
    Ok(())
}

/// Checkpoint 11: A system whose activation resets the machine: `b` boots the system it ran,
/// appends the failed switch, which `apply` reports, and tries the system once.
fn crash(cluster: &mut Cluster) -> Result<()> {
    let good = cluster.hosts()?["b"].running.clone();
    cluster.refused("crash", "did not complete")?;
    cluster.runs("b", &good)?;
    let statuses = cluster.records("status", "b")?;
    sleep(Duration::from_mins(2));
    ensure!(
        cluster.records("status", "b")? == statuses,
        "expected one try of the system that resets the machine"
    );
    cluster.belmont_within(&["apply"], CONVERGE)?.success()?;
    cluster.converged("b")?;
    Ok(())
}

/// Checkpoint 12: A system whose `belmont.service` starts when switched to and cannot start once
/// booted: `apply` reports `b` running it, the switch commits it, and on `b`'s reboot each boot
/// that fails its check before `boot-complete.target` reboots it until systemd-boot boots the
/// generation before, whose process appends the failed `Status`.
/// The repaired declaration finds `b` running.
fn fallback(cluster: &mut Cluster) -> Result<()> {
    let good = cluster.hosts()?["b"].running.clone();
    let fragile = "[\"console\", \"reader\", \"fragile\"]";
    cluster.declare("b", "settings", SETTINGS, fragile)?;
    let report = cluster.belmont_within(&["apply"], CONVERGE)?.success()?;
    cluster.declare("b", "settings", fragile, SETTINGS)?;
    ensure!(
        report.lines().any(|line| line.starts_with("b  running  ")),
        "expected apply to report b running the fragile system, found {report}"
    );
    let committed = cluster.hosts()?["b"].running.clone();
    cluster.eventually(
        "b's profile naming the fragile system",
        COMMAND,
        |cluster| {
            let profile = cluster
                .exec(
                    "root@b",
                    &["readlink", "-f", "/nix/var/nix/profiles/system"],
                )?
                .success()?;
            Ok((profile.trim() == committed).then_some(()))
        },
    )?;
    let start = Instant::now();
    cluster.exec(
        "root@b",
        &["systemd-run", "--on-active=1", "systemctl", "reboot"],
    )?;
    cluster.failed("b", "fell back")?;
    eprintln!("b fell back {:.0?} after its reboot", start.elapsed());
    cluster.runs("b", &good)?;
    let diagnostics = cluster.belmont(&["read", "diagnostic"])?.success()?;
    for (guest, ..) in GUESTS {
        ensure!(
            diagnostics
                .lines()
                .any(|line| line.split(' ').nth(2) == Some(guest)),
            "expected a diagnostic from {guest}, found {diagnostics}"
        );
    }
    ensure!(
        diagnostics.lines().any(|line| {
            line.split(' ').nth(2) == Some("b")
                && line.contains(" belmont-switch.service warning: switching back")
                && line.contains("switch-to-configuration")
        }),
        "expected b's diagnostic of the failed switch, found {diagnostics}"
    );
    let repaired = cluster.belmont_within(&["apply"], CONVERGE)?.success()?;
    ensure!(
        repaired
            .lines()
            .any(|line| line.starts_with("b  running  ")),
        "expected the repair to find b running, found {repaired}"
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
            #[expect(
                clippy::disallowed_methods,
                reason = "the test builds its tools from the repository's flake with nix"
            )]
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
    /// link it shares with the other guest, with its private address there from first boot.
    ///
    /// The address reaches every system the guest boots, the base image's included, as SMBIOS
    /// credentials systemd reads: a unit that adds the address to the interface of the shared
    /// link's MAC address, and a drop-in by which `multi-user.target` wants it.
    fn boot(&mut self, guest: &'static str) -> Result<()> {
        let (_, byte, memory, processors) = GUESTS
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
        let shared = |name: &str| self.dir.join(format!("{name}.link")).display().to_string();
        let mac = format!("52:54:00:be:00:{byte:02x}");
        let unit = format!(
            "[Unit]\n\
             Description=The address of the link the guests share\n\
             [Service]\n\
             Type=oneshot\n\
             RemainAfterExit=yes\n\
             Restart=on-failure\n\
             RestartSec=1\n\
             ExecStart=/bin/sh -c 'for link in /sys/class/net/*; do \
             if /run/current-system/sw/bin/grep -q {mac} $$link/address; then \
             /run/current-system/sw/bin/ip link set dev $${{link##*/}} up && \
             exec /run/current-system/sw/bin/ip address add {SHARED}.{byte}/24 dev $${{link##*/}}; \
             fi; done; exit 1'\n"
        );
        #[expect(
            clippy::disallowed_methods,
            reason = "the test boots its guests with QEMU"
        )]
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
                    "dgram,id=shared,local.type=unix,local.path={},remote.type=unix,remote.path={}",
                    shared(guest),
                    shared(peer)
                ),
            ])
            .args([
                "-device",
                &format!("virtio-net-pci,netdev=shared,mac={mac},romfile="),
            ])
            .args([
                "-smbios",
                &format!(
                    "type=11,value=io.systemd.credential:systemd.extra-unit.shared-link.service={}",
                    unit.replace(',', ",,")
                ),
                "-smbios",
                "type=11,value=io.systemd.credential:systemd.unit-dropin.multi-user.target=\
                 [Unit]\nWants=shared-link.service\n",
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
        #[expect(
            clippy::disallowed_methods,
            reason = "the test drives the program as the cluster's operator does"
        )]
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
        #[expect(
            clippy::disallowed_methods,
            reason = "the test drives the program as the cluster's operator does"
        )]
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
        #[expect(
            clippy::disallowed_methods,
            reason = "the test gives belmont exec a terminal with script"
        )]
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
        let errors = self.dir.join(format!("{name}.err"));
        #[expect(
            clippy::disallowed_methods,
            reason = "the test drives the program as the cluster's operator does"
        )]
        let child = Command::new(&self.belmont)
            .args(arguments)
            .current_dir(&self.dir)
            .env("BELMONT_INFRA", self.infra_root())
            .env("BELMONT_SEED", self.dir.join("seed"))
            .env("USER", USER)
            .stdin(Stdio::null())
            .stdout(File::create(&output)?)
            .stderr(File::create(&errors)?)
            .spawn()
            .with_context(|| format!("running belmont {}", arguments.join(" ")))?;
        Ok(Background {
            child,
            output,
            errors,
            arguments: arguments.join(" "),
        })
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

    /// Declares `setting` for `b` beside [`SETTINGS`], applies, and declares [`SETTINGS`] again
    /// for the next `apply`; requires `apply` to report `b`'s failed switch, whose error holds
    /// `reason`, and exit 1. Returns the line of `b`'s failed `Status`.
    fn refused(&mut self, setting: &str, reason: &str) -> Result<String> {
        let bad = format!("[\"console\", \"reader\", \"{setting}\"]");
        self.declare("b", "settings", SETTINGS, &bad)?;
        let applied = self.belmont_within(&["apply"], CONVERGE)?;
        self.declare("b", "settings", &bad, SETTINGS)?;
        ensure!(
            applied.status.code() == Some(1)
                && applied.stdout.lines().any(|line| {
                    line.starts_with("b  failed     switch: ") && line.contains(reason)
                }),
            "expected apply to report b's failed switch ({reason}) and exit 1, found {applied}"
        );
        self.failed("b", reason)
    }

    /// Waits until `host`'s `Status`es end in a failed switch whose line holds `reason`, and any
    /// `Status` of the system it runs after it, and returns that failed switch's line.
    fn failed(&mut self, host: &str, reason: &str) -> Result<String> {
        self.eventually(
            &format!("{host}'s failed switch: {reason}"),
            CONVERGE,
            |cluster| {
                let statuses = cluster.records("status", host)?;
                let failed = statuses.iter().rposition(|status| {
                    status.contains(" failed to switch to ") && status.contains(reason)
                });
                Ok(failed
                    .filter(|failed| {
                        statuses[failed + 1..]
                            .iter()
                            .all(|status| status.contains(" running "))
                    })
                    .map(|failed| statuses[failed].clone()))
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

    /// Returns the rows `belmont` prints, by host.
    fn hosts(&mut self) -> Result<BTreeMap<String, Row>> {
        let table = self.belmont(&[])?.success()?;
        table.lines().skip(1).map(Row::from_line).collect()
    }

    /// Waits until `belmont` shows `host` running its declared system.
    fn converged(&mut self, host: &str) -> Result<()> {
        self.eventually(
            &format!("{host} running what is declared"),
            CONVERGE,
            |cluster| {
                Ok(cluster
                    .hosts()?
                    .get(host)
                    .is_some_and(|row| row.progress == "running")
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

/// A `belmont` command running in the background, killed on drop, and the files its standard
/// output and standard error reach.
struct Background {
    child: Child,
    output: PathBuf,
    errors: PathBuf,
    arguments: String,
}

impl Background {
    /// Sends the command `SIGINT`, as a terminal's interrupt does, waits for it to exit, and
    /// returns its status and what it printed, logged to `cluster`'s log.
    fn interrupt(mut self, cluster: &mut Cluster) -> Result<(ExitStatus, String, String)> {
        let pid = self.child.id().to_string();
        #[expect(
            clippy::disallowed_methods,
            reason = "the test interrupts belmont with kill"
        )]
        let sent = Command::new("kill").args(["-INT", &pid]).status()?;
        ensure!(sent.success(), "expected kill -INT {pid} to succeed");
        let status = wait(&mut self.child, COMMAND)?;
        let (printed, said) = (
            fs_err::read_to_string(&self.output)?,
            fs_err::read_to_string(&self.errors)?,
        );
        writeln!(
            cluster.log,
            "$ belmont {}  (interrupted)\n{status}\n--- stdout\n{printed}--- stderr\n{said}",
            self.arguments
        )?;
        Ok((status, printed, said))
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// One host's row of what `belmont` prints.
#[derive(Debug, Clone)]
struct Row {
    host: String,
    progress: String,
    running: String,
    running_at: String,
}

impl Row {
    /// Reads a row of what `belmont` prints: `HOST DECLARED PROGRESS RUNNING AT`, where an
    /// error's cell holds single spaces.
    fn from_line(line: &str) -> Result<(String, Row)> {
        let cells: Vec<&str> = line
            .split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .collect();
        let [host, _, progress, running, running_at] = cells[..] else {
            bail!("expected five cells in a host's row, found `{line}`");
        };
        let row = Row {
            host: host.to_owned(),
            progress: progress.to_owned(),
            running: running.to_owned(),
            running_at: running_at.to_owned(),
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
