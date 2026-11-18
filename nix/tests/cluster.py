# The cluster test's script, after the prelude cluster.nix writes: INFRA, the test's infra
# directory; COMMITTED, the infra directory as the repository holds it; SEED, the root seed's
# file; QEMU_IMG, qemu-img.
#
# `deployer` runs `belmont` through the driver's shell. `a` and `b` are belmont's own images, with
# no shell for the driver: everything the script knows of them it reads with `belmont`.

import datetime as dt
import os
import pathlib
import re
import shlex
import subprocess
import threading
from collections.abc import Callable

# How long a guest takes to boot and serve.
BOOT = dt.timedelta(minutes=5)

# How long a declaration takes to reach a host: built, installed and switched to.
CONVERGE = dt.timedelta(minutes=20)

# How long one `belmont` command takes, unless its call names another bound.
COMMAND = dt.timedelta(minutes=5)

# The cluster's declared user.
USER = "tester"

# The plaintext of the secret sealed for the user.
TOKEN = "a token for tester"

# The secret `b`'s unit `reader` reads, in the infra directory.
SECRET = "settings/reader/root/etc/reader/greeting.secret"

# `b`'s settings, to which each bad change adds one.
SETTINGS = ["reader"]

# Each failed switch `b` appended, in order: every bad system is tried once.
tried: list[str] = []


def environment(user: str) -> str:
    """Returns the settings `belmont` runs with on the deployer, as `user`."""
    return f"BELMONT_INFRA=/root/infra BELMONT_SEED=/root/seed USER={user}"


def run(
    arguments: str,
    timeout: dt.timedelta = COMMAND,
    user: str = USER,
    stdin: str = "",
) -> tuple[int, str, str]:
    """Runs `belmont` with `arguments` on the deployer, `stdin` on its standard input, and
    returns its exit status, its standard output and its standard error."""
    deployer.succeed(f"printf %s {shlex.quote(stdin)} > /root/stdin")
    status, out = deployer.execute(
        f"cd /root && {environment(user)} belmont {arguments} < /root/stdin 2> /root/stderr",
        timeout=timeout,
    )
    return status, out, deployer.succeed("cat /root/stderr")


def belmont(arguments: str, timeout: dt.timedelta = COMMAND, user: str = USER) -> str:
    """Runs `belmont` with `arguments`, requires it to succeed, and returns its standard
    output."""
    status, out, err = run(arguments, timeout, user)
    assert status == 0, f"expected `belmont {arguments}` to succeed, found {status}: {out}{err}"
    return out


def remote(target: str, command: str) -> str:
    """Runs `belmont exec <target> -- <command>` and returns its standard output."""
    return belmont(f"exec {target} -- {command}")


def eventually(what: str, check: Callable[[], bool], timeout: dt.timedelta) -> None:
    """Waits with the driver's `retry`, which calls once a second, until `check` holds. A check
    that fails an assertion, as when its host restarts, does not hold yet."""

    def holds(last: bool) -> bool:
        try:
            return check()
        except AssertionError:
            if last:
                raise
            return False

    with deployer.nested(f"waiting for {what}"):
        retry(holds, timeout=timeout)


def spawn(name: str, command: str, user: str = USER, stdin: str = "< /dev/null") -> None:
    """Starts `command` on the deployer and leaves it running: its process id in
    /root/<name>.pid, its output in /root/<name>.out and /root/<name>.err, and its exit status,
    once it exits, in /root/<name>.status."""
    script = f'echo $$ > {name}.pid; exec "$@"'
    deployer.succeed(
        f"cd /root; rm -f {name}.status; "
        f"(set +e; {environment(user)} TERM=xterm sh -c {shlex.quote(script)} sh {command} "
        f"{stdin} > {name}.out 2> {name}.err; echo $? > {name}.status) > /dev/null 2>&1 &"
    )
    deployer.wait_for_file(f"/root/{name}.pid", timeout=COMMAND)


def signal(name: str, number: str) -> None:
    """Sends the signal `number` to the command `spawn` started as `name`."""
    deployer.succeed(f"kill -{number} $(cat /root/{name}.pid)")


def ended(name: str) -> int:
    """Waits for the command `spawn` started as `name` to exit, and returns its status."""
    deployer.wait_for_file(f"/root/{name}.status", timeout=COMMAND)
    return int(deployer.succeed(f"cat /root/{name}.status"))


def output(name: str, stream: str = "out") -> str:
    """Returns what the command `spawn` started as `name` has written to `stream`."""
    return deployer.succeed(f"cat /root/{name}.{stream}")


terminals = 0


def terminal(target: str) -> str:
    """Starts `belmont exec <target>` under `script`, which gives it a pseudo-terminal, waits for
    the terminal to show the session, and returns the name `spawn` knows it by. What is written
    to /root/<name>.in is typed into it."""
    global terminals
    name = f"terminal-{terminals}"
    terminals += 1
    client = shlex.quote(f"belmont exec {target}")
    deployer.succeed(f"mkfifo /root/{name}.in")
    spawn(
        name,
        f"script --quiet --flush --command {client} /dev/null",
        user=target.split("@")[0],
        stdin=f"<> {name}.in",
    )
    deployer.wait_until_succeeds(f"test -s /root/{name}.out", timeout=COMMAND)
    return name


def typed(name: str, line: str, shown: str) -> str:
    """Types `line` into the terminal `name`, waits for it to show `shown`, kills the client,
    which detaches the session, and returns what the terminal showed."""
    deployer.succeed(f"printf '%s\\n' {shlex.quote(line)} > /root/{name}.in")
    deployer.wait_until_succeeds(
        f"grep -q -F {shlex.quote(shown)} /root/{name}.out", timeout=COMMAND
    )
    signal(name, "KILL")
    return output(name)


def attached(target: str) -> None:
    """Waits until `belmont exec` lists `target`'s session as detached, attaches to it, and
    requires the state an earlier session set."""
    user, host = target.split("@")

    def detached() -> bool:
        listed = belmont("exec", user=user).splitlines()
        return any(line.startswith(f"{host} ") and line.endswith(" detached") for line in listed)

    eventually(f"a detached session of {target}", detached, COMMAND)
    typed(terminal(target), "echo state=$STATE", "state=kept-42")


def sample(guest: str) -> str:
    """Starts listing each `nix` process on `guest` once a second, as root, and returns the name
    `spawn` knows the listing by. The host's daemon runs as `nix-daemon` and its switch's profile
    as `nix-env`, so the list holds an evaluation alone."""
    listing = "command -v pgrep > /dev/null || exit 3; while :; do pgrep -a -x nix; sleep 1; done"
    spawn(f"nix-{guest}", f"belmont exec root@{guest} -- sh -c {shlex.quote(listing)}")
    return f"nix-{guest}"


def evaluated_nothing(name: str) -> None:
    """Stops the listing `sample` started, and requires that it lasted and saw no `nix`."""
    status = deployer.succeed(f"cat /root/{name}.status 2> /dev/null || true")
    assert status == "", f"expected the listing of `nix` processes to last, found it ended {status}"
    signal(name, "KILL")
    seen = output(name)
    assert seen == "", f"expected no `nix` process on the builder, found {seen}"


def declare(host: str, key: str, value: list[str]) -> None:
    """Sets `key` in `host`'s line of cluster.toml to the list `value`."""
    stated = f"{key} = [" + ", ".join(f'"{item}"' for item in value) + "]"
    path = "/root/infra/clusters/test/cluster.toml"
    deployer.succeed(
        f"sed -i -E '/^{host} = /s|{key} = \\[[^]]*\\]|{stated}|' {path}",
        f"grep -q -F '{stated}' {path}",
    )


def lines(printed: str, *starts: str) -> bool:
    """Returns whether `printed` holds, for each of `starts`, a line whose cells begin with its
    words."""
    cells = [line.split() for line in printed.splitlines()]
    return all(any(row[: len(start.split())] == start.split() for row in cells) for start in starts)


def hosts() -> dict[str, list[str]]:
    """Returns the rows `belmont` prints, by host: HOST, DECLARED, PROGRESS, RUNNING and AT, where
    an error's cell holds single spaces."""
    rows = {}
    for line in belmont("").splitlines()[1:]:
        cells = re.split(r"  +", line.strip())
        assert len(cells) == 5, f"expected five cells in a host's row, found `{line}`"
        rows[cells[0]] = cells
    return rows


def converged(host: str) -> None:
    """Waits until `belmont` shows `host` running its declared system."""
    eventually(
        f"{host} running what is declared",
        lambda: hosts().get(host, [""] * 5)[2] == "running",
        CONVERGE,
    )


def records(topic: str, host: str) -> list[str]:
    """Returns `topic`'s records authored by `host`, as `belmont read` prints them."""
    printed = belmont(f"read {topic}").splitlines()
    return [line for line in printed if line.split(" ")[2:3] == [host]]


def read_secret() -> list[str]:
    """Returns each line `b`'s unit `reader` logged, without its time: the secret it read, or
    `absent`, each time that changed."""
    log = remote("root@b", "cat /var/lib/reader/log").splitlines()
    return [line.split(" ", 1)[1] for line in log]


def failed(host: str, reason: str) -> str:
    """Waits until `host`'s `Status`es end in a failed switch whose line holds `reason`, and any
    `Status` of the system it runs after it, records that failed switch and returns its line."""
    found: list[str] = []

    def ends_in_the_failure() -> bool:
        statuses = records("status", host)
        failures = [
            index
            for index, status in enumerate(statuses)
            if " failed to switch to " in status and reason in status
        ]
        if not failures or any(" running " not in status for status in statuses[failures[-1] + 1 :]):
            return False
        found.append(statuses[failures[-1]])
        return True

    eventually(f"{host}'s failed switch: {reason}", ends_in_the_failure, CONVERGE)
    tried.append(found[-1])
    return found[-1]


def refused(setting: str, reason: str) -> str:
    """Declares `setting` for `b` beside its settings, applies, and declares its settings again
    for the next `apply`; requires `apply` to report `b`'s failed switch, whose error holds
    `reason`, and exit 1. Returns the line of `b`'s failed `Status`."""
    declare("b", "settings", SETTINGS + [setting])
    status, out, err = run("apply", CONVERGE)
    declare("b", "settings", SETTINGS)
    reported = any(
        line.split()[:3] == ["b", "failed", "switch:"] and reason in line
        for line in out.splitlines()
    )
    assert status == 1 and reported, (
        f"expected apply to report b's failed switch ({reason}) and exit 1, "
        f"found {status}: {out}{err}"
    )
    return failed("b", reason)


def runs(host: str, system: str) -> None:
    """Requires `host` to run `system`."""
    running = remote(f"root@{host}", "readlink /run/current-system").strip()
    assert running == system, f"expected {host} on {system}, found {running}"


def diagnosed() -> None:
    """Requires a diagnostic from each guest, and `b`'s diagnostic of a failed switch."""
    diagnostics = [line.split(" ") for line in belmont("read diagnostic").splitlines()]
    for guest in ["a", "b"]:
        assert any(entry[2:3] == [guest] for entry in diagnostics), (
            f"expected a diagnostic from {guest}"
        )
    switched_back = " belmont-switch.service warning: switching back"
    assert any(
        entry[2:3] == ["b"]
        and switched_back in " ".join(entry)
        and "switch-to-configuration" in " ".join(entry)
        for entry in diagnostics
    ), "expected b's diagnostic of the failed switch"


def drain(machine: QemuMachine) -> None:
    """Reads what `machine` writes to its virtio console, which the driver holds open for a
    shell that belmont's images do not run."""
    assert machine.shell is not None
    while machine.shell.recv(65536):
        pass


def boot(machine: QemuMachine, disk: pathlib.Path) -> None:
    """Starts `machine` from a copy-on-write overlay of `disk`, grown to 20 GiB, able to reboot."""
    overlay = machine.state_dir / "disk.qcow2"
    subprocess.run(
        [QEMU_IMG, "create", "-f", "qcow2", "-b", str(disk), "-F", "raw", str(overlay), "20G"],
        check=True,
    )
    os.environ["NIX_DISK_IMAGE"] = str(overlay)
    machine.start(allow_reboot=True)
    threading.Thread(target=drain, args=(machine,), daemon=True).start()


def build() -> None:
    """Checkpoint 1: the root seed, the secrets and the images, made by the command in a copy of
    the infra directory that was never applied. `seed new` writes a root seed and refuses to
    overwrite it. `secret` seals the user's secret and the secret `b`'s unit `reader` reads, to
    the bytes the repository holds. Each guest's `build` stamps its image, with no network; the
    first writes cluster.lock."""
    deployer.succeed(f"cp -r {INFRA} /root/infra && chmod -R u+w /root/infra")
    status, _, err = run("--seed /root/new.seed seed new")
    assert status == 0 and deployer.succeed("wc -c < /root/new.seed").strip() != "0", err
    status, _, err = run("--seed /root/new.seed seed new")
    assert status != 0, "expected `seed new` to refuse to overwrite a root seed"
    deployer.succeed(f"install -m 600 {SEED} /root/seed")
    for path, plaintext in [(SECRET, "first\n"), ("users/tester/home/.token.secret", TOKEN)]:
        deployer.succeed(f"rm /root/infra/{path}")
        status, out, err = run(f"secret {path}", stdin=plaintext)
        assert status == 0, f"{out}{err}"
        deployer.succeed(f"cmp /root/infra/{path} {COMMITTED}/{path}")
    for guest, kind in [("a", "own image"), ("b", "the base")]:
        status, out = deployer.execute(
            f"cd /tmp/shared && {environment(USER)} belmont build {guest} < /dev/null 2> /root/stderr",
            timeout=CONVERGE,
        )
        err = deployer.succeed("cat /root/stderr")
        assert status == 0 and kind in out, (
            f"expected `build {guest}` to write the {kind} image, found {status}: {out}{err}"
        )
        deployer.succeed("test -e /root/infra/clusters/test/cluster.lock")


def first_host() -> None:
    """Checkpoint 2: `a` boots its own image to multi-user, with `belmont.service` active, and its
    log serves this signed process, which reaches it through the relay, empty: a host appends its
    `Status` once a declaration names it."""
    boot(a, deployer.shared_dir / "a.raw")
    eventually(
        "a's belmont.service active",
        lambda: remote("root@a", "systemctl is-active belmont.service").strip() == "active",
        BOOT,
    )
    remote("root@a", "systemctl is-active multi-user.target")
    status = belmont("read status")
    assert status == "", f"expected no `Status` before a declaration names a, found {status}"


def publish() -> None:
    """Checkpoint 3: `apply` plans both hosts as new against no declaration, publishes, and
    reports `a` running its system and `b`'s build, which `a` builds from what the cache serves
    while it evaluates nothing; an interrupt then ends it, exiting 130 and saying the cluster
    keeps converging. `a` reads the secret sealed for it. An unchanged `apply --dry-run` plans
    both hosts unchanged and appends nothing. `read` prints each topic's records, `a` named as
    the author of its `Status`."""
    sampler = sample("a")
    spawn("apply", "belmont apply")

    def reported() -> bool:
        status = deployer.succeed("cat /root/apply.status 2> /dev/null || true")
        printed = output("apply")
        if status != "":
            raise Exception(
                f"expected apply to keep reporting, found it exiting {status} after "
                f"{printed}{output('apply', 'err')}"
            )
        return lines(printed, "a running", "b built")

    eventually("apply reporting a running and b built", reported, CONVERGE)
    signal("apply", "INT")
    status, printed, said = ended("apply"), output("apply"), output("apply", "err")
    assert lines(printed, "a new", "b new", "a running", "b built"), printed
    assert (
        "against no declaration" in said
        and "object host `a` holds" in said
        and "interrupted; the cluster keeps converging" in said
    ), f"expected apply to say what it did and that the cluster keeps converging, found {said}"
    assert status == 130, f"expected an interrupted apply to exit 130, found {status}"
    evaluated_nothing(sampler)
    token = remote(f"{USER}@a", "cat .token")
    assert token == TOKEN, f"expected a to read its secret, found {token}"
    declared = belmont("read declaration")
    plan = belmont("apply --dry-run").splitlines()
    assert len(plan) == 2 and all(line.split()[1] == "unchanged" for line in plan), (
        f"expected an unchanged directory to plan both hosts unchanged, found {plan}"
    )
    assert belmont("read declaration") == declared, "expected `apply --dry-run` to append nothing"
    for topic in ["declaration", "deploy", "status"]:
        assert belmont(f"read {topic}") != "", f"expected records in `{topic}`, found none"
    statuses = records("status", "a")
    assert any(" running " in status for status in statuses), (
        f"expected a's `Status` of the system it runs, found {statuses}"
    )


def second_host() -> None:
    """Checkpoint 4: `b` boots the base image, finds `a` through the relay, installs its closure
    from `a` over a direct path, switches, agrees, runs under its declared name, and its unit
    `reader` reads the secret."""
    boot(b, deployer.shared_dir / "b.raw")
    converged("b")
    for guest in ["a", "b"]:
        count = "ls /proc/$(systemctl show --property=MainPID --value belmont)/fd | wc -l"
        descriptors = remote(f"root@{guest}", f"sh -c {shlex.quote(count)}").strip()
        deployer.log(f"{guest}'s belmont-nixos holds {descriptors} file descriptors")
    address = remote("root@a", "ip -4 -o address show scope global").split()[3].split("/")[0]

    def direct() -> bool:
        flows = remote("root@b", "cat /proc/net/nf_conntrack").splitlines()
        return any(" udp " in flow and f"dst={address} " in flow for flow in flows)

    eventually(f"a direct path from b to a, at {address}", direct, BOOT)
    read = read_secret()
    assert read[-1:] == ["first"], f"expected reader to read `first`, found {read}"
    name = remote("root@b", "cat /proc/sys/kernel/hostname").strip()
    assert name == "b", f"expected the hostname `b`, found {name}"


def commands_and_sessions() -> None:
    """Checkpoint 5: `exec`: a command with its streams and exit status, as the user and as root;
    a session in a terminal, detached by killing the client, listed, and attached again with its
    state; then two `belmont` processes holding root's sessions on `b` at once, each under its
    own endpoint."""
    script = shlex.quote('read line; echo "out:$line"; echo err >&2; exit 7')
    status, out, err = run(f"exec {USER}@b -- sh -c {script}", stdin="hello\n")
    assert (status, out, err) == (7, "out:hello\n", "err\n"), (
        f"expected `out:hello`, `err` and status 7, found {status}, {out!r} and {err!r}"
    )
    for user in [USER, "root"]:
        whoami = remote(f"{user}@b", "whoami").strip()
        assert whoami == user, f"expected {user}, found {whoami}"
    for user in [USER, "root"]:
        kept = "export STATE=kept-$((6 * 7)); echo exported-$STATE"
        typed(terminal(f"{user}@b"), kept, "exported-kept-42")
        attached(f"{user}@b")
    one, two = terminal("root@b"), terminal("root@b")
    typed(one, "echo one-$((1 + 1))", "one-2")
    typed(two, "echo two-$((2 + 2))", "two-4")


def change() -> None:
    """Checkpoint 6: a package added to `b`: `apply --dry-run` plans `b` changed and appends
    nothing; `apply` plans it again, reports `b` built and running, and exits 0, while a client
    holds `b`'s session and `a` builds without evaluating. The held session keeps its state
    across the switch, and when the switch restarted `b`'s process, its client attached it again
    by itself and said so. `a` keeps its system."""
    before = hosts()

    def pid() -> str:
        return remote("root@b", "systemctl show -P MainPID belmont").strip()

    process = pid()
    held = terminal(f"{USER}@b")
    deployer.succeed(
        "mkdir /root/infra/features/hello",
        "touch /root/infra/features/hello/default.nix",
    )
    declare("b", "features", ["vm", "hello"])
    declared = belmont("read declaration")
    plan = belmont("apply --dry-run")
    assert lines(plan, "a unchanged", "b changes"), (
        f"expected the plan to keep a and change b, found {plan}"
    )
    assert belmont("read declaration") == declared, "expected `apply --dry-run` to append nothing"
    sampler = sample("a")
    report = belmont("apply", CONVERGE)
    assert lines(report, "a unchanged", "b changes", "b built", "b running"), report
    restarted = pid() != process
    shown = typed(held, "echo held-$STATE", "held-kept-42")
    assert not restarted or "attaching session `" in shown, (
        "expected the client to attach the session again after b's process restarted, "
        f"found {shown!r}"
    )
    evaluated_nothing(sampler)
    hello = remote(f"{USER}@b", "hello")
    assert "Hello, world!" in hello, f"expected hello's greeting, found {hello}"
    attached(f"{USER}@b")
    after = hosts()
    assert after["a"][3:] == before["a"][3:], (
        f"expected a to keep its system and its `Status`, found {before['a']} before and "
        f"{after['a']} after"
    )


def secret() -> None:
    """Checkpoint 7: a change of the secret `b`'s unit `reader` reads, alone: `apply` reports `b`
    running its new system, and `reader` reads the secret at every moment from the first time it
    read it, then the new one."""
    status, out, err = run(f"secret {SECRET}", stdin="second\n")
    assert status == 0, f"{out}{err}"
    report = belmont("apply", CONVERGE)
    assert lines(report, "a unchanged", "b changes", "b running"), report
    read = read_secret()
    assert "first" in read and read[read.index("first") :] == ["first", "second"], (
        "expected reader to read `first` and then `second`, and never miss the secret between, "
        f"found {read}"
    )


def bad_changes() -> None:
    """Checkpoint 8: two bad changes in a row, each tried and refused: a system on which
    `belmont.service` cannot start, then a system that reaches no other machine, whose `Status`
    never reaches the log. Each time `apply` reports `b`'s failed switch and exits 1, `b` returns
    to the system it ran, and the system profile still names it. The repaired declaration
    converges."""
    good = hosts()["b"][3]
    for setting, reason in [
        ("broken", "switch-to-configuration"),
        ("offline", "did not reach the log"),
    ]:
        refused(setting, reason)
        runs("b", good)
        profile = remote("root@b", "readlink -f /nix/var/nix/profiles/system").strip()
        assert profile == good, f"expected b's profile to name {good}, found {profile}"
    diagnosed()
    repaired = belmont("apply", CONVERGE)
    assert lines(repaired, "b changes"), f"expected the repair to change b back, found {repaired}"
    converged("b")


def reboot() -> None:
    """Checkpoint 9: both guests reboot into the systems they ran, and `a`'s log still holds every
    record. A `belmont read --follow` that runs across the reboots is admitted again by `a`'s new
    process and prints the declaration an `apply` appends after them, which plans and finds every
    host unchanged and running."""
    topics = ["declaration", "deploy", "status"]
    before = {topic: belmont(f"read {topic}") for topic in topics}
    spawn("follow", "belmont read declaration --follow")

    def boot_id(guest: str) -> str:
        return remote(f"root@{guest}", "cat /proc/sys/kernel/random/boot_id").strip()

    boots = {guest: boot_id(guest) for guest in ["a", "b"]}
    systems = {guest: hosts()[guest][3] for guest in ["a", "b"]}
    for guest in ["b", "a"]:
        remote(f"root@{guest}", "systemd-run --on-active=1 systemctl reboot")
    for guest in ["a", "b"]:
        eventually(
            f"{guest} rebooted and serving", lambda: boot_id(guest) != boots[guest], BOOT
        )
        runs(guest, systems[guest])
    for topic in topics:
        assert belmont(f"read {topic}").startswith(before[topic]), (
            f"expected the log to hold every `{topic}` record it held before the reboots"
        )
    status, out, err = run("apply")
    assert (
        status == 0
        and all(line.split()[1] == "unchanged" for line in out.splitlines())
        and "every host that changes runs its system" in err
    ), f"expected an unchanged apply to end at once, found {status}: {out}{err}"
    declared = len(before["declaration"].splitlines())
    eventually(
        "the follower printing the new declaration",
        lambda: len(output("follow").splitlines()) > declared,
        COMMAND,
    )
    signal("follow", "KILL")


def crash() -> None:
    """Checkpoint 10: a system whose activation resets the machine: `b` boots the system it ran
    and appends the failed switch, which `apply` reports. The repaired declaration converges."""
    good = hosts()["b"][3]
    refused("crash", "did not complete")
    runs("b", good)
    belmont("apply", CONVERGE)
    converged("b")


def fallback() -> None:
    """Checkpoint 11: a system whose `belmont.service` starts when switched to and cannot start
    once booted: `apply` reports `b` running it, the switch commits it, and on `b`'s reboot each
    boot that fails its check before `boot-complete.target` reboots it until systemd-boot boots
    the generation before, whose process appends the failed `Status`. The repaired declaration
    finds `b` running."""
    good = hosts()["b"][3]
    declare("b", "settings", SETTINGS + ["fragile"])
    report = belmont("apply", CONVERGE)
    declare("b", "settings", SETTINGS)
    assert lines(report, "b running"), (
        f"expected apply to report b running the fragile system, found {report}"
    )
    committed = hosts()["b"][3]
    eventually(
        "b's profile naming the fragile system",
        lambda: remote("root@b", "readlink -f /nix/var/nix/profiles/system").strip() == committed,
        COMMAND,
    )
    remote("root@b", "systemd-run --on-active=1 systemctl reboot")
    failed("b", "fell back")
    runs("b", good)
    diagnosed()
    repaired = belmont("apply", CONVERGE)
    assert lines(repaired, "b running"), f"expected the repair to find b running, found {repaired}"


def tried_once() -> None:
    """Every bad system was tried once: `b`'s failed switches over the whole run are the four the
    checkpoints waited for, in their order."""
    failures = [status for status in records("status", "b") if " failed to switch to " in status]
    assert failures == tried and len(tried) == 4, (
        f"expected each bad system tried once, {tried}, found {failures}"
    )


relay.start()
cache.start()
deployer.start()
relay.wait_for_unit("iroh-relay.service")
relay.wait_for_open_port(3340)
cache.wait_for_open_port(5000)
deployer.wait_for_unit("multi-user.target")

try:
    for name, checkpoint in [
        ("1. build", build),
        ("2. the first host", first_host),
        ("3. publish", publish),
        ("4. the second host", second_host),
        ("5. exec", commands_and_sessions),
        ("6. a change", change),
        ("7. a secret's change", secret),
        ("8. two bad changes", bad_changes),
        ("9. a reboot", reboot),
        ("10. a crash", crash),
        ("11. a fallback", fallback),
        ("every bad system tried once", tried_once),
    ]:
        with subtest(name):
            checkpoint()
except Exception:
    deployer.execute(
        f"cd /root && export {environment(USER)}; "
        "(timeout 60 belmont; timeout 60 belmont read diagnostic | tail -n 200) >&2 < /dev/null"
    )
    raise
