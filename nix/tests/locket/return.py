with subtest("hosts that lose their network or end in emergency mode return to their previous systems"):
    before = {name: host.succeed("readlink -f /run/current-system") for name, host in hosts.items()}
    commit("return")
    workstation.succeed("cd ~/locket/example && (locket deploy > ~/output 2>&1 &)")
    # Each reboots into its new system, which fails again, and then into the previous one.
    rebooted = {name: 0 for name in hosts}
    while min(rebooted.values()) < 2:
        for name, host in hosts.items():
            if rebooted[name] < 2 and host.process.poll() is not None:
                host.wait_for_shutdown(long)
                host.start()
                rebooted[name] += 1
        internet.sleep(duration=dt.timedelta(seconds=2))
    for name, host in hosts.items():
        host.wait_for_unit("multi-user.target", timeout=long)
        assert host.succeed("readlink -f /run/current-system") == before[name]
    for name in hosts:
        wait_for(f"switched@1/{name} .*number: 2, outcome: came-back")
