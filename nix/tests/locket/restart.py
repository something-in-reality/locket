import json


def emails():
    """Returns the emails that the service has received."""
    return internet.succeed("cat /tmp/emails").splitlines()


comment("Welcome!")

with subtest("a host with another switch inhibitor waits until nobody is logged in"):
    # The session leaves a process behind.
    session = "(sleep 10000 > /dev/null 2>&1 &); sleep 10000"
    workstation.succeed(f"systemd-run --unit=session --setenv=HOME=/root --setenv=PATH=$PATH locket run alice@server '{session}'")
    server.wait_until_succeeds("loginctl list-sessions | grep alice", timeout=long)
    before = server.succeed("readlink -f /run/current-system").strip()
    watched = "systemctl show --property=ExecMainStartTimestampMonotonic --value locket-connected"
    # The watch of the boot has ended, so the switch starts another one.
    workstation.wait_for_unit("boot-complete.target", timeout=long)
    since = workstation.succeed(watched)
    commit("restart")
    changes = locket("diff")
    assert re.findall(r"^~ (\S+) .*; restarts$", changes, re.M) == ["server"], changes
    printed = locket("deploy")
    assert re.search(r"server .*reboots when nobody is logged in", printed), printed
    assert re.search(r"workstation .*switched", printed), printed
    assert workstation.succeed(watched) != since, "the watch has not started with the switch"
    server.sleep(duration=dt.timedelta(seconds=20))
    server.succeed(f"test $(readlink -f /run/current-system) = {before}")
    workstation.succeed("systemctl stop session")
    server.wait_for_shutdown(long)
    start(server)
    wait_for("switched@1/server .*number: 2, outcome: switched")
    server.fail(f"test $(readlink -f /run/booted-system) = {before}")

with subtest("everything continues after a reboot of the log host"):
    server.wait_until_succeeds("curl -sSf -H 'Host: example.org' http://127.0.0.1/hello", timeout=long)
    comment("Again")
    assert request() == "Alice: Welcome!\nAlice: Again\n200"

with subtest("a host whose new kernel panics returns to the previous system"):
    # The server keeps its new system only if another machine answers, and here `workstation` is the only one.
    server.wait_for_unit("boot-complete.target", timeout=long)
    workstation.shutdown()
    # A new boot entry has three attempts.
    for _ in range(3):
        workstation.start()
        workstation.wait_for_shutdown(long)
    start(workstation)
    wait_for("switched@1/workstation .*number: 2, outcome: came-back")
    assert outcomes("workstation", 2) == ["switched", "came-back"], outcomes("workstation", 2)

with subtest("the app `alerts` sends one email"):
    wait_for("answer@1/alerts/resend/workstation .*status: 200")
    assert "request@1" not in locket("log")
    assert len(emails()) == 1
    email = json.loads(emails()[0])
    assert email["body"]["to"] == "alice@example.org"
    assert email["headers"]["authorization"] == "Bearer token"
    server.succeed("systemctl restart locket")
    wait_for("answer@1/alerts/resend/workstation")
    internet.sleep(duration=dt.timedelta(seconds=20))
    assert len(emails()) == 1

with subtest("a rollback that was interrupted before `loader.conf` was written needs one reboot"):
    # The boot loader can't be written, so the profile names the previous system, and the next boot starts the present one.
    server.succeed("mount -o remount,ro /boot")
    commit("example")
    workstation.succeed("cd ~/locket/example && (locket deploy > ~/output 2>&1 &)")
    wait_for("switched@1/server .*number: 3, outcome: failed")
    server.succeed(f"test $(readlink -f /nix/var/nix/profiles/system) = {before} && sync")
    server.crash()
    server.start()
    server.wait_for_shutdown(long)
    start(server)
    wait_for("switched@1/server .*number: 3, outcome: switched")
    server.succeed(f"test $(readlink -f /run/booted-system) = {before}")
