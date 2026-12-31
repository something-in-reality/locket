with subtest("a host that loses its network returns to its previous system"):
    # The system of the workstation has booted well, so it remains without the log host.
    workstation.wait_for_unit("boot-complete.target", timeout=long)
    before = server.succeed("readlink -f /run/current-system").strip()
    commit("return")
    workstation.succeed("cd ~/locket/example && (locket deploy > ~/output 2>&1 &)")
    # It reboots into its new system, which has no network either, and then into the previous one.
    for _ in range(2):
        server.wait_for_shutdown(long)
        server.start()
    wait_for_boot(server)
    server.succeed(f"test $(readlink -f /run/current-system) = {before}")
    wait_for("switched@1/server .*number: 2, outcome: came-back")

with subtest("a host that has booted before remains when it has lost all others"):
    workstation.wait_until_succeeds("test $(cut -d. -f1 /proc/uptime) -gt 240", timeout=long)
