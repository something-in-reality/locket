with subtest("everything continues after a reboot of the log host"):
    comment("Welcome!")
    server.shutdown()
    start(server)
    server.wait_until_succeeds("curl -sSf -H 'Host: example.org' http://127.0.0.1/hello", timeout=long)
    comment("Again")
    assert request() == "Alice: Welcome!\nAlice: Again\n200"

with subtest("a switch in place removes an app, and a session survives it"):
    workstation.succeed("cd ~/locket/example && (locket run alice@server 'sleep 60; echo survived' > ~/session 2>&1 &)")
    server.wait_until_succeeds("loginctl list-sessions | grep alice", timeout=long)
    commit("changed")
    changes = locket("diff")
    assert "~ server" in changes and "- comments" in changes and "workstation" not in changes, changes
    printed = locket("deploy")
    assert re.fullmatch(r"deployment 2\n( +(server|workstation) +switched +\d+ s\n){2}", printed), printed
    server.succeed("test -e /etc/changed")
    workstation.wait_until_succeeds("grep survived ~/session", timeout=long)
    assert request() == "404"
    assert "handled@1/comments" not in locket("log")
    for name in hosts:
        assert outcomes(name) == [("1", "switched"), ("2", "switched")], outcomes(name)
