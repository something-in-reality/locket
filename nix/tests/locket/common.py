import datetime as dt
import re

long = dt.timedelta(minutes=15)
hosts = {"server": server, "workstation": workstation}


def commit(version):
    """Makes a version of the configuration the current commit of the user's repository."""
    workstation.succeed(
        f"cp -rT --no-preserve=mode {repositories[version]} ~/locket && rm ~/locket/example/flake.lock",
        f"cp --no-preserve=mode {evaluated[version]}/* ~/locket/example",
        f"cd ~/locket && git init -q && git add -A && git commit -q --allow-empty -m {version}",
    )


def locket(arguments):
    """Runs the command in the directory of the configuration."""
    return workstation.succeed(f"cd ~/locket/example && locket {arguments}", timeout=long)


def print_network():
    """Prints who hears whom, for a host that does not find the log host."""
    seen = "ip -brief address; ip route; ip neighbor; ip -statistics link show eth0; cat /proc/net/igmp; ss -uapn"
    packets = "timeout 5 tcpdump -vvnni eth0 -c 60 'arp or dst net 192.168.1.0/24 or dst net 224.0.0.0/4'"
    for host, other in [(server, "192.168.1.3"), (workstation, "192.168.1.2")]:
        command = f"(set +e; ping -c 2 -W 1 {other}; {seen}; {packets}) 2>&1"
        print(host.execute(command, timeout=dt.timedelta(seconds=20))[1])


def wait_for(line):
    """Waits until a line of `locket log` matches. If none does, prints the last ones."""
    try:
        workstation.wait_until_succeeds(f"cd ~/locket/example && locket log | grep '{line}'", timeout=long)
    except Exception:
        print_network()
        print(workstation.execute("cd ~/locket/example && timeout 60 locket log | tail -n 40")[1])
        raise


def outcomes(host, number):
    """Returns the outcomes of a deployment that a host has published, from the first to the last."""
    events = workstation.execute(f"cd ~/locket/example && timeout 10 locket log switched/{host}")[1]
    return re.findall(rf"number: {number}, outcome: ([a-z-]+)", events)


def request(arguments=""):
    """Sends a request to the app `comments`, and returns its response."""
    return server.succeed(f"curl -sS -w '%{{http_code}}' -H 'Host: example.org' http://127.0.0.1/hello {arguments}")


def comment(text):
    """Publishes a comment."""
    assert request(f"""--json '{{"author": "Alice", "text": "{text}"}}'""") == "201"


def wait_for_boot(host):
    """Waits until a machine has started. The driver alone gives up after 5 minutes, which a busy builder exceeds."""
    for _ in range(3):
        try:
            host.connect()
            break
        except RuntimeError as error:
            host.log(str(error))
    # A host that restores its state has another target before.
    host.wait_until_succeeds("systemctl is-active multi-user.target", timeout=long)


def start(host):
    host.start()
    wait_for_boot(host)


# Both hosts start from the image, and receive their credentials.
for name, host in hosts.items():
    overlay = host.state_dir / f"{name}.qcow2"
    subprocess.run([qemu_img, "create", "-q", "-f", "qcow2", "-F", "raw", "-b", disk, overlay, "20G"], check=True)
start_all()
wait_for_boot(internet)
internet.wait_for_unit("nginx", timeout=long)
for host in hosts.values():
    wait_for_boot(host)
# The second disk has what the user has built.
workstation.succeed(
    "mkdir /host && mount /dev/disk/by-id/virtio-built /host && mount -o remount,rw,bind /nix/store",
    "ls /nix/store > /tmp/has",
    "cd /host && ls -I nix-path-registration | grep -vxFf /tmp/has | xargs cp -a -t /nix/store",
    "nix-store --load-db < /host/nix-path-registration",
    "umount /host && mount -o remount,ro,bind /nix/store",
    timeout=long,
)
workstation.succeed(
    f"mkdir -p ~/.config/locket && echo {root_key} > ~/.config/locket/root.key",
    "git config --global user.name Alice && git config --global user.email alice@example.org",
)
commit(first)
for name, host in hosts.items():
    credential = locket(f"key {name}").strip()
    host.succeed(f"mkdir -p /boot/loader/credentials && echo '{credential}' > /boot/loader/credentials/locket-host.cred")

# The system of the host keeps the home of root, but the image does not.
workstation.succeed("cp -a /root /persist/")
# The initrd of the image is another one, so both reboot. QEMU ends at a reboot.
workstation.succeed("cd ~/locket/example && (locket deploy > /dev/console 2>&1 &)")
for host in hosts.values():
    host.wait_for_shutdown(long)
start_all()
for name, host in hosts.items():
    wait_for_boot(host)
for name in hosts:
    wait_for(f"switched@1/{name} .*number: 1, outcome: switched")
