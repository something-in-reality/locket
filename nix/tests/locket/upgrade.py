import json


def comments():
    """Returns the lines of the comments in the log."""
    return re.findall(".* comment@1/.*", locket("log"))


def wait_for_systems(version):
    """Waits until each host has switched to its system in a version."""
    outputs = json.load(open(f"{evaluated[version]}/outputs.json"))
    [described] = outputs["legacyPackages"].values()
    for name, host in hosts.items():
        system = described["hosts"][name]["path"]
        host.wait_until_succeeds(f"test $(readlink -f /run/current-system) = {system}", timeout=long)


comment("Welcome!")
before = comments()
assert len(before) == 1, before
wait_for_systems("released")

with subtest("the hosts of the last release switch to this one"):
    # r[declared.append]
    commit("upgrade")
    # r[deploy.program]
    printed = locket("deploy")
    assert re.search(r"^deployment 2\n( +(server|workstation) +\d+ s  switched\n){2}\Z", printed, re.M), printed
    wait_for_systems("upgrade")

with subtest("the log has its events, and an app of the last release answers"):
    assert comments() == before, comments()
    assert request() == "Alice: Welcome!\n200"
    comment("Again")
    assert request() == "Alice: Welcome!\nAlice: Again\n200"

with subtest("the installed program deploys the next change"):
    commit("upgraded")
    printed = locket("deploy")
    assert re.search(r"^deployment 3\n( +(server|workstation) +\d+ s  switched\n){2}\Z", printed, re.M), printed
    wait_for_systems("upgraded")
    server.succeed("test -e /etc/changed")
    assert comments()[:1] == before, comments()
