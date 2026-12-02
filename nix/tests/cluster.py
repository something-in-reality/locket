# The cluster test's script, after the prelude cluster.nix writes: INFRASTRUCTURE, the test's declaration
# directory; COMMITTED, the declaration as the repository holds it; SEED, the root seed's
# file; QEMU_IMG, qemu-img.
#
# `belmont` runs on `deployer` as the ordinary user who holds the seed, started through the
# driver's shell. `a` and `b` are belmont's own images, with no shell for the driver: everything
# the script knows of them it reads with `belmont`.

import datetime as dt
import os
import pathlib
import re
import shlex
import subprocess
import threading
from collections.abc import Callable

# The factor by which every bound below grows when the guests run under QEMU's software
# emulation, as the driver's machines do without /dev/kvm and as `EMULATED` has them do.
SLOWDOWN = 8 if EMULATED or not os.access("/dev/kvm", os.R_OK | os.W_OK) else 1

# How long a guest takes to boot and serve.
BOOT = SLOWDOWN * dt.timedelta(minutes=5)

# How long a declaration takes to reach a host: built, installed and switched to.
CONVERGE = SLOWDOWN * dt.timedelta(minutes=20)

# How long one `belmont` command takes, unless its call names another bound.
COMMAND = SLOWDOWN * dt.timedelta(minutes=5)

# How long a switch gives a system's process to serve, belmont's own bound: what a unit of the
# system takes at most to see what the switch brought, once the host reports the system.
SERVE = dt.timedelta(seconds=90)

# The cluster's declared user.
USER = "tester"

# The plaintext of the secret sealed for the user.
TOKEN = "a token for tester"

# The secret `b`'s unit `reader` reads, in the declaration.
SECRET = "modules/reader/home/greeting.secret"

# The least a direct path carries when `b` installs its first closure from `a`: more than the
# datagrams that open and keep a path, and less than a NixOS system.
CLOSURE = 16 << 20

# `b`'s modules, to which each bad change adds one.
MODULES = ["reader"]

# The spans of the log's offsets over which `b` tried a bad system: each checkpoint that
# declares one.
bad: list[tuple[int, int]] = []

# The spans of the log's offsets over which `a`, the log's host, restarted: each checkpoint that
# reboots it or stops its process.
away: list[tuple[int, int]] = []

# Each failed switch `b` appended, in order.
tried: list[str] = []


# `belmont` run in the deployer's declaration.
BELMONT = "belmont -C /home/tester/infrastructure"


def operator(user: str) -> str:
    """Returns the prefix of a command the deployer's ordinary user runs, in the environment
    `belmont` reads there, named `user` to the hosts."""
    return (
        "runuser --user tester -- env HOME=/home/tester "
        f"BELMONT_SEED=/home/tester/seed USER={user}"
    )


def run(
    arguments: str,
    timeout: dt.timedelta = COMMAND,
    user: str = USER,
    stdin: str = "",
) -> tuple[int, str, str]:
    """Runs `belmont` with `arguments` on the deployer, `stdin` on its standard input, and
    returns its exit status, its standard output and its standard error."""
    deployer.succeed(f"printf %s {shlex.quote(stdin)} > /home/tester/stdin")
    status, out = deployer.execute(
        f"cd /home/tester && {operator(user)} {BELMONT} {arguments} "
        "< /home/tester/stdin 2> /home/tester/stderr",
        timeout=timeout,
    )
    return status, out, deployer.succeed("cat /home/tester/stderr")


def belmont(arguments: str, timeout: dt.timedelta = COMMAND, user: str = USER) -> str:
    """Runs `belmont` with `arguments`, requires it to succeed, and returns its standard
    output."""
    status, out, err = run(arguments, timeout, user)
    assert status == 0, f"expected `belmont {arguments}` to succeed, found {status}: {out}{err}"
    return out


def remote(target: str, command: str) -> str:
    """Runs `belmont ssh <target> -- <command>` and returns its standard output."""
    return belmont(f"ssh {target} -- {command}")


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
    """Starts `command` on the deployer as its ordinary user and leaves it running, with, in
    /home/tester, its process id in <name>.pid, its output in <name>.out and <name>.err, and its
    exit status, once it exits, in <name>.status."""
    script = f'echo $$ > {name}.pid; exec "$@"'
    deployer.succeed(
        f"cd /home/tester; rm -f {name}.status; "
        f"(set +e; {operator(user)} TERM=xterm sh -c {shlex.quote(script)} sh {command} "
        f"{stdin} > {name}.out 2> {name}.err; echo $? > {name}.status) > /dev/null 2>&1 &"
    )
    deployer.wait_for_file(f"/home/tester/{name}.pid", timeout=COMMAND)


def signal(name: str, number: str) -> None:
    """Sends the signal `number` to the command `spawn` started as `name`."""
    deployer.succeed(f"kill -{number} $(cat /home/tester/{name}.pid)")


def ended(name: str) -> int:
    """Waits for the command `spawn` started as `name` to exit, and returns its status."""
    deployer.wait_for_file(f"/home/tester/{name}.status", timeout=COMMAND)
    return int(deployer.succeed(f"cat /home/tester/{name}.status"))


def output(name: str, stream: str = "out") -> str:
    """Returns what the command `spawn` started as `name` has written to `stream`."""
    return deployer.succeed(f"cat /home/tester/{name}.{stream}")


terminals = 0


def terminal(target: str) -> str:
    """Starts `belmont ssh <target>` under `script`, which gives it a pseudo-terminal, waits for
    the terminal to show the login shell, and returns the name `spawn` knows it by. What is
    written to /home/tester/<name>.in is typed into it."""
    global terminals
    name = f"terminal-{terminals}"
    terminals += 1
    client = shlex.quote(f"{BELMONT} ssh {target}")
    deployer.succeed(f"mkfifo /home/tester/{name}.in")
    spawn(
        name,
        f"script --quiet --flush --command {client} /dev/null",
        user=target.split("@")[0],
        stdin=f"<> {name}.in",
    )
    deployer.wait_until_succeeds(f"test -s /home/tester/{name}.out", timeout=COMMAND)
    return name


def typed(name: str, line: str, shown: str) -> str:
    """Types `line` into the terminal `name`, waits for it to show `shown`, kills the client, and
    returns what the terminal showed."""
    deployer.succeed(f"printf '%s\\n' {shlex.quote(line)} > /home/tester/{name}.in")
    deployer.wait_until_succeeds(
        f"grep -q -F {shlex.quote(shown)} /home/tester/{name}.out", timeout=COMMAND
    )
    signal(name, "KILL")
    return output(name)


def sample(guest: str) -> str:
    """Starts listing each `nix` process on `guest` once a second, as root, and returns the name
    `spawn` knows the listing by. The host's daemon runs as `nix-daemon`, its switch's profile as
    `nix-env`, and the daemon's build hook as `nix __build-remote`, which the listing leaves out,
    so the list holds an evaluation alone."""
    listing = (
        "command -v pgrep > /dev/null || exit 3; "
        "while :; do pgrep -a -x nix | grep -v -F ' __build-remote '; sleep 1; done"
    )
    spawn(f"nix-{guest}", f"{BELMONT} ssh root@{guest} -- sh -c {shlex.quote(listing)}")
    return f"nix-{guest}"


def evaluated_nothing(name: str) -> None:
    """Stops the listing `sample` started, and requires that it lasted and saw no `nix`."""
    status = deployer.succeed(f"cat /home/tester/{name}.status 2> /dev/null || true")
    assert status == "", (
        f"expected the listing of `nix` processes to last, found it ended {status}: "
        f"{output(name, 'err')}"
    )
    signal(name, "KILL")
    seen = output(name)
    assert seen == "", f"expected no `nix` process on the builder, found {seen}"


def declare(host: str, key: str, value: list[str]) -> None:
    """Sets `key` in `host`'s line of the cluster's file to the list `value`."""
    stated = f"{key} = [" + ", ".join(f'"{item}"' for item in value) + "]"
    path = "/home/tester/infrastructure/clusters/test.toml"
    deployer.succeed(
        f"sed -i -E '/^{host} = /s|{key} = \\[[^]]*\\]|{stated}|' {path}",
        f"grep -q -F '{stated}' {path}",
    )


def lines(printed: str, *starts: str) -> bool:
    """Returns whether `printed` holds, for each of `starts`, a line whose words begin with its
    words, as `✓ a` or `… b switching`."""
    cells = [line.split() for line in printed.splitlines()]
    return all(any(row[: len(start.split())] == start.split() for row in cells) for start in starts)


def short(path: str, host: str) -> str:
    """Returns `host`'s system at the store path `path` as `belmont status` and `belmont plan`
    print it: its name without `nixos-system-<host>-`, and the first eight characters of its
    digest."""
    digest, name = path.removeprefix("/nix/store/").split("-", 1)
    return f"{name.removeprefix(f'nixos-system-{host}-')} ({digest[:8]})"


def host_lines(printed: str) -> list[str]:
    """Returns the lines of `plan` or `apply` output whose subject is a host, as `= a  26.11 (…)`:
    those but the sections' headings, counts and questions."""
    return [line for line in printed.splitlines() if line.split()[1:2] in (["a"], ["b"])]


def unchanged(printed: str) -> bool:
    """Returns whether `plan` or `apply` output marks each host it names unchanged."""
    return all(line.split()[0] == "=" for line in host_lines(printed))


def hosts() -> dict[str, tuple[str, str, str]]:
    """Returns each host's lines of `belmont status`, by host: its mark, the system it runs by its
    short store path, and since when, each `` when it runs none."""
    rows: dict[str, tuple[str, str, str]] = {}
    host = ""
    for line in belmont("status").splitlines()[1:]:
        first = re.match(r"^  (\S) (\S+)(?:  +(.*))?$", line)
        if first:
            mark, host, detail = first.groups()
            rows[host] = (mark, "", "")
        else:
            detail = line.strip()
        running = re.match(r"^(.*) since (\S+)$", detail or "")
        if running:
            system, since = running.groups()
            rows[host] = (rows[host][0], system, since)
    return rows


def converged(host: str) -> None:
    """Waits until `belmont status` shows `host` running its declared system."""
    eventually(
        f"{host} running what is declared",
        lambda: hosts().get(host, ("", "", ""))[0] == "✓",
        CONVERGE,
    )


def records(topic: str, host: str) -> list[str]:
    """Returns `topic`'s records authored by `host`, as `belmont log` prints them."""
    printed = belmont(f"log {topic}").splitlines()
    return [line for line in printed if line.split(" ")[2:3] == [host]]


def read_secret(newest: str) -> list[str]:
    """Waits until `b`'s unit `reader`, which reads the secret ten times a second, last read
    `newest`, and returns each line it logged, without its time: the secret it read, or `absent`,
    each time that changed."""
    read: list[str] = []

    def reads_the_newest() -> bool:
        log = remote("root@b", "cat /var/lib/reader/log").splitlines()
        read[:] = [line.split(" ", 1)[1] for line in log]
        return read[-1:] == [newest]

    eventually(f"b's reader reading `{newest}`", reads_the_newest, SERVE)
    return read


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
        after = statuses[failures[-1] + 1 :] if failures else []
        if not failures or any(" running " not in status for status in after):
            return False
        found.append(statuses[failures[-1]])
        return True

    eventually(f"{host}'s failed switch: {reason}", ends_in_the_failure, CONVERGE)
    tried.append(found[-1])
    return found[-1]


def refused(setting: str, reason: str) -> str:
    """Adds the module `setting` to `b`'s modules, applies, and declares its modules again
    for the next `apply`; requires `apply` to report `b`'s failed switch, whose error holds
    `reason`, and exit 1. Returns the line of `b`'s failed `Status`."""
    declare("b", "modules", MODULES + [setting])
    status, out, err = run("apply", CONVERGE)
    declare("b", "modules", MODULES)
    reported = any(
        line.split()[:3] == ["✗", "b", "switch:"] and reason in line
        for line in out.splitlines()
    )
    assert status == 1 and reported, (
        f"expected apply to report b's failed switch ({reason}) and exit 1, "
        f"found {status}: {out}{err}"
    )
    return failed("b", reason)


def runs(host: str, system: str) -> None:
    """Requires `host` to run `system`, a short store path."""
    running = short(remote(f"root@{host}", "readlink /run/current-system").strip(), host)
    assert running == system, f"expected {host} on {system}, found {running}"


def newest_diagnostic() -> int:
    """Returns the offset of the newest diagnostic the log holds."""
    return int(belmont("log diagnostic").splitlines()[-1].split(" ")[0])


def diagnosed(since: int, *words: str) -> None:
    """Waits until the diagnostics after the offset `since`, a checkpoint's own, hold one from
    each guest, and one of `b`'s that holds each of `words`."""

    def forwarded() -> bool:
        diagnostics = [line.split(" ") for line in belmont("log diagnostic").splitlines()]
        own = [entry for entry in diagnostics if int(entry[0]) > since]
        return all(any(entry[2:3] == [guest] for entry in own) for guest in ["a", "b"]) and any(
            entry[2:3] == ["b"] and all(word in " ".join(entry) for word in words) for entry in own
        )

    eventually(f"a diagnostic from each guest, and b's of {words}", forwarded, COMMAND)


def boot_id(guest: str) -> str:
    """Returns the id of `guest`'s boot."""
    return remote(f"root@{guest}", "cat /proc/sys/kernel/random/boot_id").strip()


def address(guest: str) -> str:
    """Returns the address `guest` leased on the LAN."""
    return remote(f"root@{guest}", "ip -4 -o address show scope global").split()[3].split("/")[0]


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
    the declaration that was never applied. `seed` writes a root seed and refuses to
    overwrite it. `seal` seals the user's secret and the secret `b`'s unit `reader` reads, to
    the bytes the repository holds. Each guest's `build` stamps its image, with no network; the
    first writes the cluster's lock."""
    deployer.succeed(
        f"cp -r {INFRASTRUCTURE} /home/tester/infrastructure",
        "chmod -R u+w /home/tester/infrastructure",
        "chown -R tester /home/tester/infrastructure",
    )
    status, _, err = run("--seed /home/tester/new.seed seed")
    assert status == 0 and deployer.succeed("wc -c < /home/tester/new.seed").strip() != "0", err
    status, _, err = run("--seed /home/tester/new.seed seed")
    assert status != 0, "expected `seed` to refuse to overwrite a root seed"
    deployer.succeed(f"install -o tester -m 600 {SEED} /home/tester/seed")
    for path, plaintext in [(SECRET, "first\n"), ("users/tester/home/.token.secret", TOKEN)]:
        deployer.succeed(f"rm /home/tester/infrastructure/{path}")
        status, out, err = run(f"seal {path}", stdin=plaintext)
        assert status == 0, f"{out}{err}"
        deployer.succeed(f"cmp /home/tester/infrastructure/{path} {COMMITTED}/{path}")
    for guest, kind in [("a", "own image"), ("b", "the base")]:
        status, out, err = run(f"build {guest}", CONVERGE)
        assert status == 0 and kind in out, (
            f"expected `build {guest}` to write the {kind} image, found {status}: {out}{err}"
        )
        deployer.succeed(
            "test -e /home/tester/infrastructure/clusters/test.lock",
            f"mv /home/tester/{guest}.raw /tmp/shared/{guest}.raw",
        )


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
    status = belmont("log status")
    assert status == "", f"expected no `Status` before a declaration names a, found {status}"


def observe_fetches() -> None:
    """Restarts `a`'s process with its blob store's fetches and the downloader's connections
    logged at `debug`, until `a` next boots, so the first publish's fetches show in its journal."""

    def pid() -> str:
        return remote("root@a", "systemctl show -P MainPID belmont").strip()

    process = pid()
    events = (
        "info,noq_proto=error,iroh::protocol=error,object=debug,"
        "iroh_util::connection_pool=debug,daemon::tasks::blobs=debug"
    )
    drop_in = (
        "export PATH=/run/current-system/sw/bin; mkdir -p /run/systemd/system/belmont.service.d"
        f" && printf '[Service]\\nEnvironment=RUST_LOG={events}\\n'"
        " > /run/systemd/system/belmont.service.d/debug.conf"
        " && systemctl daemon-reload && systemctl restart belmont.service"
    )
    remote("root@a", f"systemd-run --on-active=1 sh -c {shlex.quote(drop_in)}")
    eventually("a serving with its fetches logged", lambda: pid() != process, BOOT)


def fetches() -> str:
    """Returns what `a`'s journal holds of its fetches' providers and connections."""
    found = (
        "journalctl --no-pager -u belmont.service -o short-monotonic"
        " | grep -E 'a provider failed|connect failed|no provider has served|failed to fetch a tagged'"
        " || true"
    )
    return remote("root@a", f"sh -c {shlex.quote(found)}")


def publish() -> None:
    """Checkpoint 3: `apply` plans both hosts as new against no declaration, publishes, and
    reports `a` running its system and `b`'s build, which `a` builds from what the cache serves
    while it evaluates nothing; an interrupt then ends it, exiting 130 and saying the hosts
    continue. `a` reads the secret sealed for it. An unchanged `plan` plans both hosts
    unchanged and appends nothing. `log` prints each topic's records, `a` named as
    the author of its `Status`."""
    observe_fetches()
    sampler = sample("a")
    spawn("apply", f"{BELMONT} apply")

    def reported() -> bool:
        status = deployer.succeed("cat /home/tester/apply.status 2> /dev/null || true")
        printed = output("apply")
        if status != "":
            raise Exception(
                f"expected apply to keep reporting, found it exiting {status} after "
                f"{printed}{output('apply', 'err')}"
            )
        return lines(printed, "✓ a", "… b switching")

    eventually("apply reporting a running and b built", reported, CONVERGE)
    signal("apply", "INT")
    status, printed, said = ended("apply"), output("apply"), output("apply", "err")
    assert lines(printed, "+ a", "+ b", "✓ a", "… b switching"), printed
    assert printed.startswith("machines  test"), printed
    assert "interrupted; hosts continue in the background" in said, (
        f"expected apply to say the hosts continue, found {said}"
    )
    assert status == 130, f"expected an interrupted apply to exit 130, found {status}"
    evaluated_nothing(sampler)
    print("a's fetches during the first publish:\n" + fetches())
    token = remote(f"{USER}@a", "cat .token")
    assert token == TOKEN, f"expected a to read its secret, found {token}"
    declared = belmont("log declaration")
    plan = belmont("plan")
    assert len(host_lines(plan)) == 2 and unchanged(plan), (
        f"expected an unchanged directory to plan both hosts unchanged, found {plan}"
    )
    assert "\n  2 hosts unchanged\n" in plan, plan
    assert belmont("log declaration") == declared, "expected `plan` to append nothing"
    for topic in ["declaration", "deploy", "status"]:
        assert belmont(f"log {topic}") != "", f"expected records in `{topic}`, found none"
    statuses = records("status", "a")
    assert any(" running " in status for status in statuses), (
        f"expected a's `Status` of the system it runs, found {statuses}"
    )


def second_host() -> None:
    """Checkpoint 4: `b` boots the base image, finds `a` through the relay, installs its closure
    from `a` over a direct path, switches, agrees, runs under its declared name, and its unit
    `reader` reads the secret.

    The direct path is read from `a`'s connection tracking, which counts bytes from here on: the
    UDP flows between the two hosts' addresses that both ends answered carried the closure. A
    flow one end alone sent on is hole punching, and a closure that came through the relay
    arrived over TCP from the relay's address."""
    remote("root@a", "sysctl --quiet --write net.netfilter.nf_conntrack_acct=1")
    boot(b, deployer.shared_dir / "b.raw")
    converged("b")
    for guest in ["a", "b"]:
        count = "ls /proc/$(systemctl show --property=MainPID --value belmont)/fd | wc -l"
        descriptors = remote(f"root@{guest}", f"sh -c {shlex.quote(count)}").strip()
        deployer.log(f"{guest}'s belmont daemon holds {descriptors} file descriptors")
    ends = [f"={address('a')} ", f"={address('b')} "]

    def direct() -> bool:
        flows = [
            flow
            for flow in remote("root@a", "cat /proc/net/nf_conntrack").splitlines()
            if " udp " in flow and all(end in flow for end in ends) and "[UNREPLIED]" not in flow
        ]
        carried = sum(int(count) for flow in flows for count in re.findall(r"bytes=(\d+)", flow))
        deployer.log(f"{len(flows)} answered UDP flows between a and b carried {carried} bytes")
        return carried >= CLOSURE

    eventually("b's closure carried over a direct path between a and b", direct, BOOT)
    read_secret("first")
    name = remote("root@b", "cat /proc/sys/kernel/hostname").strip()
    assert name == "b", f"expected the hostname `b`, found {name}"


def commands_and_sessions() -> None:
    """Checkpoint 5: `ssh`, OpenSSH through iroh: a command with its streams, its words as given and
    its exit status, as the user and as root, each in a logind session; and the user's login
    shell in a terminal."""
    script = shlex.quote('read line; echo "out:$line"; echo err >&2; exit 7')
    status, out, err = run(f"ssh {USER}@b -- sh -c {script}", stdin="hello\n")
    assert (status, out, err) == (7, "out:hello\n", "err\n"), (
        f"expected `out:hello`, `err` and status 7, found {status}, {out!r} and {err!r}"
    )
    for user in [USER, "root"]:
        whoami = remote(f"{user}@b", "whoami").strip()
        assert whoami == user, f"expected {user}, found {whoami}"
        uid = remote(f"{user}@b", "id -u").strip()
        runtime = remote(f"{user}@b", "sh -c 'echo $XDG_RUNTIME_DIR'").strip()
        assert runtime == f"/run/user/{uid}", f"expected a logind session, found {runtime!r}"
    typed(terminal(f"{USER}@b"), "echo shell-$((6 * 7))", "shell-42")


def change() -> None:
    """Checkpoint 6: a package added to `b`: `plan` plans `b` changed and appends
    nothing; `apply` plans it again, reports `b` built and running, and exits 0, while `a` builds
    without evaluating. `a` keeps its system."""
    before = hosts()
    deployer.succeed(
        "mkdir /home/tester/infrastructure/modules/hello",
        "echo '{ nixos = { pkgs, ... }: { environment.systemPackages = [ pkgs.hello ]; }; }'"
        " > /home/tester/infrastructure/modules/hello/default.nix",
    )
    declare("b", "modules", MODULES + ["hello"])
    declared = belmont("log declaration")
    plan = belmont("plan")
    assert lines(plan, "= a", "~ b"), (
        f"expected the plan to keep a and change b, found {plan}"
    )
    assert belmont("log declaration") == declared, "expected `plan` to append nothing"
    sampler = sample("a")
    report = belmont("apply", CONVERGE)
    assert lines(report, "= a", "~ b", "… b switching", "✓ b"), report
    evaluated_nothing(sampler)
    hello = remote(f"{USER}@b", "hello")
    assert "Hello, world!" in hello, f"expected hello's greeting, found {hello}"
    after = hosts()
    assert after["a"][1:] == before["a"][1:], (
        f"expected a to keep its system and its `Status`, found {before['a']} before and "
        f"{after['a']} after"
    )


def secret() -> None:
    """Checkpoint 7: a change of the secret `b`'s unit `reader` reads, alone: `apply` reports `b`
    running its new system, and once `reader` has read the new secret, it has read the secret at
    every moment from the first time it read it."""
    status, out, err = run(f"seal {SECRET}", stdin="second\n")
    assert status == 0, f"{out}{err}"
    report = belmont("apply", CONVERGE)
    assert lines(report, "= a", "~ b", "✓ b"), report
    read = read_secret("second")
    assert "first" in read and read[read.index("first") :] == ["first", "second"], (
        "expected reader to read `first` and then `second`, and never miss the secret between, "
        f"found {read}"
    )


def bad_changes() -> None:
    """Checkpoint 8: two bad changes in a row, each tried and refused: a system on which
    `belmont.service` cannot start, then a system that reaches no other machine, whose `Status`
    never reaches the log. Each time `apply` reports `b`'s failed switch and exits 1, `b` returns
    to the system it ran, and the system profile still names it. The checkpoint's own
    diagnostics hold the switch going back. The repaired declaration converges."""
    good = hosts()["b"][1]
    since = newest_diagnostic()
    for setting, reason in [
        ("broken", "switch-to-configuration"),
        ("offline", "not confirmed in the log"),
    ]:
        refused(setting, reason)
        runs("b", good)
        profile = remote("root@b", "readlink -f /nix/var/nix/profiles/system").strip()
        assert short(profile, "b") == good, f"expected b's profile to name {good}, found {profile}"
    diagnosed(
        since, "belmont-switch.service warning: switching back", "switch-to-configuration"
    )
    repaired = belmont("apply", CONVERGE)
    assert lines(repaired, "~ b"), f"expected the repair to change b back, found {repaired}"
    converged("b")


def reboot() -> None:
    """Checkpoint 9: `a`'s process stops for longer than the log's bound, and `b` says in its
    journal that its log has not answered, and that it answers again once `a` serves. Then each
    guest reboots into the system it ran while the other stays up, and `a`'s log still holds every
    record. A `belmont log --follow` that runs across the reboots is admitted again by `a`'s new
    process and prints the declaration an `apply` appends after them, which plans and finds every
    host unchanged and running."""
    topics = ["declaration", "deploy", "status"]
    before = {topic: belmont(f"log {topic}") for topic in topics}

    def said(words: str) -> int:
        return remote("root@b", "journalctl -u belmont.service -o cat").count(words)

    # The outage lasts 45 s, past the log's bound of 30 s; the unit runs on its own, since
    # `belmont ssh` runs in the process it stops.
    away_for = (
        "export PATH=/run/current-system/sw/bin; systemctl stop belmont.service"
        " && sleep 45 && systemctl start belmont.service"
    )
    away, answers = said("has not answered for"), said("answers again")
    remote("root@a", f"systemd-run --on-active=1 sh -c {shlex.quote(away_for)}")
    eventually(
        "b saying its log has not answered",
        lambda: said("has not answered for") > away,
        BOOT,
    )
    eventually("b saying its log answers again", lambda: said("answers again") > answers, BOOT)
    spawn("follow", f"{BELMONT} log declaration --follow")
    for guest in ["a", "b"]:
        booted, system = boot_id(guest), hosts()[guest][1]
        remote(f"root@{guest}", "systemd-run --on-active=1 systemctl reboot")
        eventually(f"{guest} rebooted and serving", lambda: boot_id(guest) != booted, BOOT)
        runs(guest, system)
    for topic in topics:
        assert belmont(f"log {topic}").startswith(before[topic]), (
            f"expected the log to hold every `{topic}` record it held before the reboots"
        )
    status, out, err = run("apply")
    assert (
        status == 0
        and unchanged(out)
        and out.endswith("✓ no changes\n")
    ), f"expected an unchanged apply to end at once, found {status}: {out}{err}"
    declared = len(before["declaration"].splitlines())
    eventually(
        "the follower printing the new declaration",
        lambda: len(output("follow").splitlines()) > declared,
        COMMAND,
    )
    signal("follow", "KILL")


def state(guest: str) -> list[str]:
    """Returns what `guest`'s state directory holds."""
    return remote(f"root@{guest}", "ls /var/lib/belmont").split()


def links() -> list[str]:
    """Returns the builder's out-links on `a`, each named for the host whose system it roots."""
    return remote("root@a", "ls /var/lib/belmont/builder/systems").split()


def entry(line: str) -> str:
    """Returns what a line of `belmont log diagnostic` holds of its journal entry: the entry's
    time, unit, priority and message, past the record's offset, time and author."""
    return line.split(" ", 3)[-1]


def empty(guest: str) -> None:
    """Empties `guest`'s state directory of all but the log and the blob store while its process
    is stopped, and waits for the process that starts over it. The command runs as a unit of its
    own, since `belmont ssh` runs in the unit it stops."""

    def pid() -> str:
        return remote(f"root@{guest}", "systemctl show -P MainPID belmont").strip()

    process = pid()
    emptied = (
        "export PATH=/run/current-system/sw/bin; systemctl stop belmont.service"
        " && find /var/lib/belmont -mindepth 1 -maxdepth 1 ! -name log ! -name blobs"
        " -exec rm -rf {} + && systemctl start belmont.service"
    )
    remote(f"root@{guest}", f"systemd-run --on-active=1 sh -c {shlex.quote(emptied)}")
    eventually(
        f"{guest} serving over its emptied state directory", lambda: pid() != process, BOOT
    )


def forwards_again(guest: str, held: list[str]) -> None:
    """Waits until `guest`'s forwarder, its cursor gone, has saved a new one and appended its
    journal again from the host's boot on: the log holds every diagnostic of `guest` in `held`,
    and after them an entry among them a second time."""
    eventually(
        f"{guest}'s forwarder saving a new cursor",
        lambda: "journal-cursor" in state(guest),
        COMMAND,
    )
    entries = {entry(line) for line in held}

    def again() -> bool:
        now = records("diagnostic", guest)
        assert now[: len(held)] == held, (
            f"expected the log to hold every diagnostic of {guest} it held"
        )
        return any(entry(line) in entries for line in now[len(held) :])

    eventually(f"an entry of {guest}'s journal appended again", again, COMMAND)
    converged(guest)


def wipe() -> None:
    """Checkpoint 10: each host's state directory is emptied, while its process is stopped, of
    all but what the cluster holds nowhere else, and the process starts over it. `b`'s holds its
    journal's cursor, which goes. `a`'s holds the log and the cluster's only blob store, which
    stay, and the builder's out-links and a cursor, which go.

    Each host serves again and runs its declared system; `b` appends no `Status`; `reader` reads
    the secret it read; and each forwarder saves a new cursor and appends its journal again from
    the host's boot on, so the log holds those entries twice. The out-links stay gone until the
    next `apply`, whose `Declaration` the builder builds each system for again, linking it. The
    log holds every record it held."""
    topics = ["declaration", "deploy", "status", "diagnostic"]
    before = {topic: belmont(f"log {topic}") for topic in topics}
    statuses, read = records("status", "b"), read_secret("second")
    held = state("a")
    assert all(path in held for path in ["blobs", "builder", "journal-cursor", "log"]), (
        f"expected a's state directory to hold its log, blobs, out-links and cursor, found {held}"
    )
    assert "journal-cursor" in state("b"), "expected b's state directory to hold its cursor"
    assert len(links()) == 2, f"expected an out-link for each host, found {links()}"

    forwarded = records("diagnostic", "b")
    empty("b")
    forwards_again("b", forwarded)
    after = records("status", "b")
    assert after == statuses, (
        f"expected b to append no `Status` over its emptied state directory, found {after}"
    )
    assert read_secret("second") == read, "expected reader to read the secret throughout"

    forwarded = records("diagnostic", "a")
    empty("a")
    assert links() == [], f"expected a's out-links gone until the next apply, found {links()}"
    status, out, err = run("apply")
    assert status == 0 and unchanged(out), (
        f"expected an unchanged apply, found {status}: {out}{err}"
    )
    forwards_again("a", forwarded)
    declared = belmont("log declaration").splitlines()[-1].split(" ")[0]

    def built() -> bool:
        deploys = belmont("log deploy").splitlines()
        again = [line for line in deploys if f" from declaration {declared}: " in line]
        return len(again) == 2 and len(links()) == 2

    eventually("a building and linking each system again", built, CONVERGE)
    for topic in topics:
        assert belmont(f"log {topic}").startswith(before[topic]), (
            f"expected the log to hold every `{topic}` record it held before the state "
            "directories were emptied"
        )


def crash() -> None:
    """Checkpoint 11: a system whose activation resets the machine: `b` boots again, into the
    system it ran, and appends the failed switch, which `apply` reports. The repaired declaration
    converges."""
    good, booted = hosts()["b"][1], boot_id("b")
    refused("crash", "did not complete")
    assert boot_id("b") != booted, "expected the system's activation to reset b"
    runs("b", good)
    belmont("apply", CONVERGE)
    converged("b")


def fallback() -> None:
    """Checkpoint 12: a system whose `belmont.service` starts when switched to and cannot start
    once booted: `apply` reports `b` running it, the switch commits it, and on `b`'s reboot each
    boot that fails its check before `boot-complete.target` reboots it until systemd-boot boots
    the generation before, whose process appends the failed `Status` and logs that it reported
    the fallback. The repaired declaration finds `b` running."""
    good, since = hosts()["b"][1], newest_diagnostic()
    declare("b", "modules", MODULES + ["fragile"])
    report = belmont("apply", CONVERGE)
    declare("b", "modules", MODULES)
    assert lines(report, "✓ b"), (
        f"expected apply to report b running the fragile system, found {report}"
    )
    committed = hosts()["b"][1]
    eventually(
        "b's profile naming the fragile system",
        lambda: short(remote("root@b", "readlink -f /nix/var/nix/profiles/system").strip(), "b")
        == committed,
        COMMAND,
    )
    remote("root@b", "systemd-run --on-active=1 systemctl reboot")
    failed("b", "fell back")
    runs("b", good)
    diagnosed(since, "belmont.service", "reported", "fell back")
    repaired = belmont("apply", CONVERGE)
    assert lines(repaired, "✓ b"), f"expected the repair to find b running, found {repaired}"


def quiet() -> None:
    """The `diagnostic` topic is the cluster's journal of belmont: over the whole run it holds no
    warning and no error but the ones the checkpoints cause. Those are `b`'s from the checkpoints
    in which `b` tried a bad system, and `b`'s that its log has not answered from the checkpoints
    in which `a`, the log's host, restarted: a host says so once its log has been away for the
    log's bound. `a`'s process stops for longer than the bound in checkpoint 9, so `b`'s
    diagnostics after it began hold that warning and, after it, the line at `info`, which
    tracing-journald writes as `notice`, that the log answers again."""

    def within(spans: list[tuple[int, int]], offset: int) -> bool:
        return any(since < offset <= until for since, until in spans)

    loud, outage = [], []
    for line in belmont("log diagnostic").splitlines():
        entry = line.split(" ")
        if not entry[0].isdigit() or len(entry) < 5:
            continue
        offset, host, priority = int(entry[0]), entry[2], entry[4].rstrip(":")
        tried_a_bad_system = host == "b" and within(bad, offset)
        lost_its_log = (
            host == "b" and within(away, offset) and "has not answered for" in line
        )
        expected = tried_a_bad_system or lost_its_log
        if priority in ["emerg", "alert", "crit", "err", "warning"] and not expected:
            loud.append(line)
        if host == "b" and offset > away[0][0]:
            if lost_its_log and priority == "warning":
                outage.append(("away", line))
            elif priority == "notice" and "the log at " in line and "answers again" in line:
                outage.append(("answers", line))
    assert not loud, "expected no warning or error but the checkpoints' own, found:\n" + "\n".join(
        loud
    )
    said = [kind for kind, _ in outage]
    assert said and said == ["away", "answers"] * (len(said) // 2), (
        "expected b to say once for each outage that its log was away, and then that it answers "
        f"again, found {outage}"
    )
    print("b's outage lines:\n" + "\n".join(line for _, line in outage))


def tried_once() -> None:
    """`b`'s failed switches over the whole run are the four the checkpoints waited for, in their
    order: no bad system was tried twice before the next declaration replaced it. Each bad
    declaration is the newest for the seconds until the next `apply`, so this holds no wait. That
    a failed target is left alone for as long as its declaration stays the newest is a decision
    of the folds, which protocol's replay tests hold."""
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

# Each checkpoint, with the spans its warnings are expected in, if it causes any.
checkpoints: list[tuple[str, Callable[[], None], list[tuple[int, int]] | None]] = [
    ("1. build", build, None),
    ("2. the first host", first_host, None),
    ("3. publish", publish, None),
    ("4. the second host", second_host, None),
    ("5. ssh", commands_and_sessions, None),
    ("6. a change", change, None),
    ("7. a secret's change", secret, None),
    ("8. two bad changes", bad_changes, bad),
    ("9. a reboot", reboot, away),
    ("10. a wiped state directory", wipe, away),
    ("11. a crash", crash, bad),
    ("12. a fallback", fallback, bad),
    ("no bad system tried twice", tried_once, None),
    ("no warning but the checkpoints' own", quiet, None),
]

try:
    for name, checkpoint, spans in checkpoints:
        with subtest(name):
            since = newest_diagnostic() if spans is not None else 0
            checkpoint()
            if spans is not None:
                spans.append((since, newest_diagnostic()))
except Exception:
    deployer.execute(
        f"cd /home/tester && ({operator(USER)} timeout 60 belmont; "
        f"{operator(USER)} timeout 60 belmont log diagnostic | tail -n 200) >&2 < /dev/null"
    )
    raise
