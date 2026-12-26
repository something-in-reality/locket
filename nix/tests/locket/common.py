import datetime as dt
import re

long = dt.timedelta(minutes=15)
hosts = {"server": server, "workstation": workstation}


def commit(version):
    """Makes a version of the configuration the current commit of the user's repository."""
    workstation.succeed("rm -rf ~/evaluated ~/next")
    workstation.copy_from_host(evaluated[version], "/root/evaluated")
    workstation.copy_from_host(repositories[version], "/root/next")
    workstation.succeed(
        "cp -rT ~/next ~/locket",
        f"cd ~/locket && git init -q && git add -A && git commit -qm {version}",
    )


def locket(arguments):
    """Runs the command in the directory of the configuration."""
    return workstation.succeed(f"cd ~/locket/example && locket {arguments}", timeout=long)


def wait_for(line):
    """Waits until a line of `locket log` matches."""
    workstation.wait_until_succeeds(f"cd ~/locket/example && locket log | grep '{line}'", timeout=long)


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


def start(host):
    host.start()
    host.wait_for_unit("multi-user.target", timeout=long)


# Both hosts start from the image, and receive their credentials.
for name, host in hosts.items():
    image, disk = f"{disks[name]}/disk.raw", host.state_dir / f"{name}.qcow2"
    subprocess.run([qemu_img, "create", "-q", "-f", "qcow2", "-F", "raw", "-b", image, disk], check=True)
start_all()
internet.wait_for_unit("nginx", timeout=long)
for host in hosts.values():
    host.wait_for_unit("multi-user.target", timeout=long)
    host.succeed("nix-store --load-db < /registration")
workstation.succeed(
    f"mkdir -p ~/.config/locket && echo {root_key} > ~/.config/locket/root.key",
    "git config --global user.name Alice && git config --global user.email alice@example.org",
)
commit("example")
for name, host in hosts.items():
    credential = locket(f"key {name}").strip()
    host.succeed(f"mkdir -p /boot/loader/credentials && echo '{credential}' > /boot/loader/credentials/locket-host.cred")

# The initrd of the image is another one, so both reboot. QEMU ends at a reboot.
workstation.succeed("cd ~/locket/example && (locket deploy > ~/output 2>&1 &)")
workstation.wait_until_succeeds("grep -E 'deployment|error' ~/output", timeout=long)
workstation.succeed("grep 'deployment 1' ~/output")
for host in hosts.values():
    host.wait_for_shutdown(long)
start_all()
for name, host in hosts.items():
    host.wait_for_unit("multi-user.target", timeout=long)
for name in hosts:
    wait_for(f"switched@1/{name} .*number: 1, outcome: switched")
