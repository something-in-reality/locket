import json

with subtest("the app `comments` answers, and its event is in the log"):
    comment("Welcome!")
    assert request() == "Alice: Welcome!\n200"
    assert re.search(r'comments@server +comment@1/hello/000000 .*"Welcome!"', locket("log"))

with subtest("a host has its secrets, and a user the files of `home/`"):
    server.succeed("test $(cat /run/secrets/mail/relay) = password")
    generated = server.succeed("cat /run/secrets/mail/admin")
    assert re.fullmatch("[0-9a-f]{32}", generated), generated
    assert locket("secret read modules/mail/admin.secret") == generated
    # r[secret.owner]
    assert locket("run alice@server cat /run/secrets/alice/github") == "token"
    workstation.fail("cd ~/locket/example && locket run alice@server cat /run/secrets/mail/relay")
    server.fail("runuser -u nobody cat /run/secrets/alice/github")
    server.succeed("test $(stat -c %U:%a /run/secrets/alice/github /run/secrets/mail/admin | xargs | tr ' ' ,) = alice:400,root:400")
    assert "name = Alice" in locket("run alice@server cat .config/git/config")

with subtest("a secret that is typed ends at Enter"):
    typed = "script --quiet --return --command 'locket secret seal typed.secret' /dev/null"
    workstation.succeed(f"cd ~/locket/example && (sleep 5; echo typed) | {typed}")
    assert locket("secret read typed.secret") == "typed"
    workstation.succeed("cd ~/locket/example && git reset -q && rm typed.secret")

with subtest("a login does not depend on the log"):
    # Without its storage, the log host opens no log. A system that has not booted well yet would be given up.
    server.wait_for_unit("boot-complete.target", timeout=long)
    # A switch to a system that fails returns to this one.
    kept = "readlink -f /nix/var/nix/profiles/system-profiles/booted"
    assert server.succeed(kept) == server.succeed("readlink -f /run/booted-system")
    server.fail("journalctl -b -u locket-connected | grep ' WARN '")
    # The end of a login is no failure.
    server.fail("journalctl -b -u locket | grep ' WARN locket::host: '")
    server.succeed("mv /var/lib/locket/log /root/log && touch /var/lib/locket/log && systemctl restart locket")
    assert locket("run alice@server whoami") == "alice\n"
    server.succeed("rm /var/lib/locket/log && mv /root/log /var/lib/locket/log")
    assert "comment@1/hello/000000" in locket("log")

with subtest("a host whose network comes after the daemon finds the log host"):
    workstation.wait_for_unit("boot-complete.target", timeout=long)
    workstation.succeed("networkctl down eth0")
    workstation.wait_until_fails("ip route show default | grep .", timeout=long)
    workstation.succeed("systemctl restart locket")
    attempted = "journalctl --unit=locket --invocation=0 | grep 'the log is unavailable'"
    workstation.wait_until_succeeds(attempted, timeout=long)
    daemon = workstation.succeed("systemctl show --property=MainPID locket")
    workstation.succeed("networkctl up eth0")
    workstation.wait_until_succeeds("ip route show default | grep .", timeout=long)
    workstation.wait_until_succeeds("test -e /run/locket/connected", timeout=dt.timedelta(minutes=2))
    assert workstation.succeed("systemctl show --property=MainPID locket") == daemon

with subtest("a unit that has failed is in the log until it is reset"):
    server.succeed("systemd-run --unit=broken false")
    wait_for("failed-unit@1/server/broken.service")
    server.succeed("systemctl reset-failed broken")
    workstation.wait_until_fails("cd ~/locket/example && locket log | grep broken.service", timeout=long)

with subtest("a service whose secret comes after the start of the system starts then"):
    server.succeed("systemctl is-active relay")
    server.succeed("systemctl stop relay locket-secrets && rm -r /run/secrets/mail /var/lib/locket/secrets")
    server.fail("systemctl start locket-secrets")
    server.fail("systemctl start relay")
    server.succeed("systemctl restart locket")
    server.wait_until_succeeds("systemctl is-active relay", timeout=long)

with subtest("a service whose secret comes during the start of the system starts, too"):
    server.succeed("touch /root/slow-boot && rm -r /var/lib/locket/secrets")
    # The boot entry gets its attempts back, so the next boot is counted.
    server.succeed(
        "cd /boot/loader/entries && entry=$(grep -ls init=$(readlink -f /run/current-system)/ *.conf)"
        " && mv $entry ${entry%.conf}+3.conf"
    )
    server.shutdown()
    server.start()
    server.connect()
    # Whoever stops the watch neither reboots the host nor marks the boot as good.
    watch = server.succeed("systemctl show --property=ActiveState --value locket-connected").strip()
    assert watch == "activating", watch
    server.succeed("systemctl stop locket-connected")
    server.sleep(duration=dt.timedelta(seconds=5))
    server.fail("systemctl is-active boot-complete.target")
    server.succeed("ls /boot/loader/entries | grep -F +2-1")
    server.wait_until_succeeds("systemctl is-active relay", timeout=long)
    server.succeed("journalctl -b -u relay | grep 'Failed to set up credentials'")
    # The switch does not wait for the end of the boot, which may never come.
    server.wait_until_fails("systemctl is-active locket-switch", timeout=long)
    server.fail("systemctl is-active multi-user.target")
    server.succeed("rm /root/slow-boot")
    wait_for_boot(server)

with subtest("no DNS record changes while the address of a public host is unknown"):
    # A host learns its address from the relays of iroh, which the test does not have.
    outputs, others = [json.load(open(f"{evaluated[it]}/outputs.json")) for it in ["example", "changed"]]
    for platform, described in outputs["legacyPackages"].items():
        described["providers"] = others["legacyPackages"][platform]["providers"]
    workstation.succeed(f"cat > ~/locket/example/outputs.json <<'EOF'\n{json.dumps(outputs)}\nEOF")
    token = "accounts/cloudflare/token.secret"
    workstation.succeed(f"cd ~/locket/example && mkdir -p accounts/cloudflare && printf token | locket secret seal {token}")
    # The boot ends after 90 s without a connection, and `print_network` needs some of them.
    error = workstation.fail("cd ~/locket/example && locket diff 2>&1", timeout=dt.timedelta(seconds=45))
    if "example.org" not in error:
        print_network()
    assert "  example.org MX mail.example.org\n" in error, error
    assert "the public host `server` has no IPv4 address yet" in error.splitlines()[-1], error
    internet.fail("test -e /tmp/cloudflare")

with subtest("a switch in place removes an app, and a session survives it where the daemon does"):
    # The boot counts as good, so a deployment removes the limit of attempts from each entry of the booted system.
    server.wait_for_unit("boot-complete.target", timeout=long)
    workstation.succeed("cd ~/locket/example && (locket run alice@workstation 'sleep 60; echo survived' > ~/session 2>&1 &)")
    workstation.wait_until_succeeds("loginctl list-sessions | grep alice", timeout=long)
    # r[address.public] The daemon of `server` starts again, as the host is not public any more.
    ports = "ss -Hltn '( sport = 80 or sport = 443 or sport = 3340 )' | awk '{ print $4 }' | sort | xargs"
    assert server.succeed(ports) == "*:3340 *:443 *:80\n"
    commit("changed")
    changes = locket("diff")
    assert re.search(r"^~ server .*(?<!restarts)$", changes, re.M) and "- comments" in changes, changes
    # Nobody has declared this DNS record, which is there before the zone is declared.
    old = "record/example.org A 203.0.113.9"
    new = "+ record/example.org MX 10 mail.example.org  priority 10"
    assert {new, f"! {old}  is not declared"} <= set(changes.splitlines()), changes
    internet.fail("test -e /tmp/cloudflare")
    printed = locket(f"deploy --delete '{old}'")
    assert {new, f"- {old}"} <= set(printed.partition("deployment 2\n")[0].splitlines()), printed
    requests = [line.split()[:2] for line in internet.succeed("cat /tmp/cloudflare").splitlines()]
    assert requests == [["POST", "zones/1/dns_records/batch"]], requests
    assert locket("diff").startswith("no changes\n")
    assert re.search(r"^deployment 2\n( +(server|workstation) +switched +\d+ s\n){2}\Z", printed, re.M), printed
    server.succeed("test -e /etc/changed")
    # r[secret.declared]
    server.succeed("test $(find /run/secrets -type f | sort | xargs | tr ' ' ,) = /run/secrets/mail/admin,/run/secrets/mail/relay")
    workstation.succeed("test ! -e /run/secrets")
    workstation.wait_until_succeeds("grep survived ~/session", timeout=long)
    server.wait_until_succeeds("curl -sS http://127.0.0.1", timeout=long)
    assert server.succeed(ports) == "127.0.0.1:80\n"
    assert request() == "404"
    assert "handled@1/comments" not in locket("log")
    for name in hosts:
        assert outcomes(name, 2) == ["switched"], outcomes(name, 2)
    # The system that has booted has no limit of attempts, and the new one has.
    entries = "grep -ls init=$(readlink -f {})/ /boot/loader/entries/*.conf"
    booted = server.succeed(entries.format("/run/booted-system"))
    assert "+" not in booted, booted
    assert "+3" in server.succeed(entries.format("/run/current-system"))

with subtest("a host whose disk is missing remains reachable, also in a boot that is not counted"):
    wait_for("failed-unit@1/workstation/missing-file-systems.service .*data.mount")
    # Until its switch counts as good, `server` needs a machine that answers it.
    server.wait_until_succeeds(
        "test $(systemctl show --property=ActiveState --value locket-connected) = inactive", timeout=long
    )
    for _ in range(2):
        workstation.shutdown()
        start(workstation)
        workstation.wait_until_succeeds("test -e /run/locket/connected", timeout=long)
        wait_for("connected@1/workstation")
        # The boot counts as good, so the next one is not counted.
        system = "$(readlink -f /run/current-system)"
        good = f"grep -ls init={system}/ /boot/loader/entries/*.conf | grep -vF +"
        workstation.wait_until_succeeds(good, timeout=long)
    assert outcomes("workstation", 2) == ["switched"], outcomes("workstation", 2)
    # The disk is back, as a file.
    workstation.succeed(
        "truncate --size=64M /disk && echo 'label: gpt\nname=none' | sfdisk /disk",
        "losetup --partscan --find /disk && udevadm settle && mkfs.ext4 -q /dev/disk/by-partlabel/none",
        "systemctl start local-fs.target && mountpoint /data",
    )
    workstation.wait_until_fails("cd ~/locket/example && locket log | grep missing-file-systems", timeout=long)

with subtest("a switch that ended before it had started all units is done again by the next daemon"):
    before = server.succeed("readlink -f /run/current-system").strip()
    interrupt = f"while test /run/current-system -ef {before}; do :; done; systemctl kill --signal=KILL locket-switch"
    server.succeed(f"systemd-run --unit=interrupt --setenv=PATH sh -c '{interrupt}'")
    workstation.succeed("rm -r ~/locket/example/accounts")
    commit("example")
    workstation.succeed("cd ~/locket/example && (locket deploy > ~/output 2>&1 &)")
    wait_for("switched@1/server .*number: 3, outcome: failed")
    server.succeed("find /run/nixos -name '*-list' | grep list")
    server.succeed("systemctl restart locket")
    wait_for("switched@1/server .*number: 3, outcome: switched")
    server.fail("find /run/nixos -name '*-list' | grep list")
