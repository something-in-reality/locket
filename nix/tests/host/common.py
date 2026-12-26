import datetime as dt
import subprocess

boot = dt.timedelta(minutes=20)


def start():
    machine.start()
    machine.wait_for_unit("multi-user.target", timeout=boot)


def reboots(times=1):
    """Waits until the machine has rebooted by itself. QEMU ends at a reboot."""
    for _ in range(times):
        machine.wait_for_shutdown(boot)
        machine.start()
    machine.wait_for_unit("multi-user.target", timeout=boot)


def reboot():
    machine.shutdown()
    start()


def deploy(name):
    machine.succeed(f"rm -f /var/lib/locket/status; echo {systems[name]} > /var/lib/locket/configuration; sync")


def outcome(name, status):
    """Waits until `locket-switch` has returned the status for the system."""
    machine.wait_until_succeeds(f"grep -x '{systems[name]} {status}' /var/lib/locket/status", timeout=boot)


def runs(name):
    machine.succeed(f"test $(readlink -f /run/current-system) = {systems[name]}")


def booted(name):
    """Asserts that the system has started by a boot, and that its entry counts as good."""
    outcome(name, 0)
    machine.succeed(f"test $(readlink -f /run/booted-system) = {systems[name]}")
    machine.wait_until_succeeds(f"grep -l init={systems[name]}/ /boot/loader/entries/*.conf | grep -vF +", timeout=boot)


def log_in():
    """Logs in as the daemon connects a login, which does not need the daemon to be connected."""
    ssh = "ssh -o StrictHostKeyChecking=no alice@unix/run/sshd.socket"
    machine.succeed(f"systemd-run --unit=session {ssh} sleep infinity")
    machine.wait_until_succeeds("loginctl list-sessions | grep alice")


def log_out():
    """Ends the session, whose `sleep` continues."""
    machine.succeed("systemctl stop session")


subprocess.run(
    [qemu_img, "create", "-q", "-f", "qcow2", "-F", "raw", "-b", disk, machine.state_dir / "machine.qcow2"],
    check=True,
)
start()
machine.succeed("nix-store --load-db < /registration")
