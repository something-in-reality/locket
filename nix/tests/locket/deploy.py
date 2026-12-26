with subtest("the app `comments` answers, and its event is in the log"):
    comment("Welcome!")
    assert request() == "Alice: Welcome!\n200"
    assert re.search(r'comments@server +comment@1/hello/000000 .*"Welcome!"', locket("log"))

with subtest("a service has its secret, and a user the files of `home/`"):
    server.succeed("test $(cat /run/credentials/stalwart.service/relay) = password")
    assert "name = Alice" in locket("run alice@server cat .config/git/config")

with subtest("a login does not depend on the log"):
    # Without its storage, the log host opens no log.
    server.succeed("mv /var/lib/locket/log /root/log && touch /var/lib/locket/log && systemctl restart locketd")
    assert locket("run alice@server whoami") == "alice\n"
    server.succeed("rm /var/lib/locket/log && mv /root/log /var/lib/locket/log")
    assert "comment@1/hello/000000" in locket("log")

with subtest("a unit that has failed is in the log until it is reset"):
    server.succeed("systemd-run --unit=broken false")
    wait_for("failed@1/server/broken.service")
    server.succeed("systemctl reset-failed broken")
    workstation.wait_until_fails("cd ~/locket/example && locket log | grep failed@1", timeout=long)
