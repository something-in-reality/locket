import json


def comments():
    """Returns the lines of the comments in the log."""
    return re.findall(".* comment@1/.*", locket("log"))


def systems(version):
    """Returns the path of the system of each host in a version."""
    return {name: json.load(open(f"{evaluated[version]}/hosts.{name}"))["path"] for name in hosts}


def wait_for_systems(version):
    """Waits until each host has switched to its system in a version."""
    for name, system in systems(version).items():
        hosts[name].wait_until_succeeds(f"test $(readlink -f /run/current-system) = {system}", timeout=long)


comment("Welcome!")
before = comments()
assert len(before) == 1, before
wait_for_systems("released")
for host in hosts.values():
    # The image has written it, for a host that restores its state.
    host.succeed("rm /var/lib/locket/new")

with subtest("the hosts of the last release switch to this one"):
    # r[declared.append] r[deploy.release]
    commit("upgrade")
    printed = workstation.succeed("cd ~/locket/example && nix run . -- deploy", timeout=long)
    assert re.search(r"^deployment 2\n( +(server|workstation) +switched +\d+ s\n){2}\Z", printed, re.M), printed
    wait_for_systems("upgrade")

with subtest("the log has its events, and an app of the last release answers"):
    assert comments() == before, comments()
    assert request() == "Alice: Welcome!\n200"
    comment("Again")
    assert request() == "Alice: Welcome!\nAlice: Again\n200"

with subtest("the installed program deploys the next change"):
    commit("upgraded")
    printed = locket("deploy")
    assert re.search(r"^deployment 3\n( +(server|workstation) +switched +\d+ s\n){2}\Z", printed, re.M), printed
    wait_for_systems("upgraded")
    server.succeed("test -e /etc/changed")
    assert comments()[:1] == before, comments()
