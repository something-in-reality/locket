long = dt.timedelta(minutes=45)
new = "/var/lib/locket/new"


def new_disk():
    """Gives the workstation a new disk, which is larger than the image."""
    disk = workstation.state_dir / "workstation.qcow2"
    subprocess.run([QEMU_IMG, "create", "-q", "-f", "qcow2", "-F", "raw", "-b", raw, disk, "20G"], check=True)


def connect(host):
    """Waits for the driver's shell. The driver allows 300 s, and an emulated machine can need longer."""
    for _ in range(4):
        try:
            host.connect()
            return
        except RuntimeError as error:
            print(error)


def start(host):
    host.start()
    connect(host)
    # A host that restores its state has another target before.
    host.wait_until_succeeds("systemctl is-active multi-user.target", timeout=long)


def locket(arguments):
    return f"cd ~/user && XDG_CONFIG_HOME=$PWD locket {arguments}"


def commit(version):
    """Makes a version of the configuration the current commit."""
    files = f"cp --no-preserve=mode {EVALUATED[version]}/* ~/user"
    server.succeed(f"{files} && cd ~/user && git add flake.nix outputs.json && git commit -q --allow-empty -m {version}")


def deploy(version):
    """Deploys a version of the configuration in the background."""
    commit(version)
    server.succeed(f"({locket('deploy')} > ~/output 2>&1 &)")
    server.wait_until_succeeds("grep -E '^(deployment|error)' ~/output", timeout=long)
    print(server.succeed("cat ~/output"))


def wait_for(event):
    """Waits until a line of `locket log` matches. If none does, prints the last ones."""
    try:
        server.wait_until_succeeds(f"{locket('log')} | grep '{event}'", timeout=long)
    except Exception:
        print(server.execute(f"timeout 60 sh -c '{locket('log')}' | tail -n 40")[1])
        raise


def found(state):
    """Asserts what the services have found when they started in this boot."""
    for service in ["counter", "dynamic", "diary"]:
        workstation.wait_until_succeeds(f"systemctl is-active {service}", timeout=long)
        lines = workstation.succeed(f"journalctl -b -u {service} -o cat | grep state:").split("\n")
        assert lines == [f"state: {state}", ""], (service, lines)
    # The files are those of one instant.
    workstation.succeed("journalctl -b -u counter -o cat | grep -E 'difference: [01]$'")


def back_up():
    workstation.succeed("systemctl start restic-backups-state", timeout=long)


def has_state():
    """Asserts that the files are those that the test has written, with their owners."""
    workstation.succeed(
        "grep mine /home/alice/notes/text",
        "test $(stat -c %U:%G:%a /home/alice/notes) = alice:users:700",
        "test $(stat -c %U /home/alice/.config) = alice",
        "test $(stat -c %U /var/lib/counter/first) = counter",
        "cd /srv/photos && sha256sum --check /srv/photos/sums",
        timeout=long,
    )


server.start()
connect(server)
server.succeed(
    f"mkdir -p ~/user/locket && echo {ROOT_KEY} > ~/user/locket/root.key && git init -q ~/user",
    "git config --global user.name alice && git config --global user.email alice@example.org",
)
commit("before")
server.succeed(f"{locket('key server')} > /var/lib/credential.json && systemctl start locket", timeout=long)
server.wait_for_file("/run/locket/backup", timeout=long)
credential = workstation.state_dir / "credential.json"
credential.write_text(server.succeed(locket("key workstation"), timeout=long))

# The image with the credential of the workstation. The partition `esp` is the first.
raw = workstation.state_dir / "disk.raw"
subprocess.run(["cp", "--sparse=always", "--no-preserve=mode", IMAGE, raw], check=True)
subprocess.run([f"{MTOOLS}/mmd", "-i", f"{raw}@@1M", "::/loader/credentials"], check=True)
file = "::/loader/credentials/locket-host.cred"
subprocess.run([f"{MTOOLS}/mcopy", "-i", f"{raw}@@1M", credential, file], check=True)
deploy("before")

with subtest("a new host starts from the image, and has nothing to restore"):
    new_disk()
    workstation.start()
    # It has the system of the host, and reboots.
    workstation.wait_for_shutdown(long)
    start(workstation)
    found("none")
    workstation.succeed("findmnt --noheadings --output SOURCE / | grep /dev/vda", f"test ! -e {new}")
    workstation.succeed("test $(df --output=size --block-size=1G / | tail -1) -ge 17")

workstation.succeed(
    "mkdir -p /srv/photos && head -c 300000000 /dev/urandom > /srv/photos/large",
    "cd /srv/photos && sha256sum large > sums",
    "mkdir -p /srv/other && echo 1 | tee /srv/other/file /etc/connection",
    "runuser -u alice -- sh -c 'mkdir -p ~/.config/locket ~/.cache && echo mine > ~/notes/text'",
    "runuser -u alice -- sh -c 'echo key > ~/.config/locket/root.key; echo 1 > ~/.cache/file'",
    "runuser -u alice -- mkdir /home/alice/notes/target",
    "printf 'Signature: 8a477f597d28d172789f06886806bc55' > /home/alice/notes/target/CACHEDIR.TAG",
    timeout=long,
)

with subtest("a system that does not keep a file is refused"):
    deploy("after")
    wait_for("switched@1/workstation .*number: 2, outcome: failed.*/srv/other/file")
    server.succeed(f"{locket('log')} | grep '/etc/connection'")
    print(server.succeed(f"{locket('log')} | grep -A 30 switched@1/workstation"))
    workstation.fail("bootctl list | grep /persist")
    server.fail(f"{locket('log')} | grep -oE '/(root|etc)/[.a-z]*' | grep -v connection")
    workstation.succeed("rm /srv/other/file /etc/connection")

with subtest("a disk that was the root of a system becomes one with an empty root"):
    workstation.wait_for_shutdown(long)
    start(workstation)
    found("found")
    workstation.succeed("findmnt --noheadings --output FSTYPE / | grep tmpfs")
    has_state()
    wait_for("switched@1/workstation .*number: 2, outcome: switched")

with subtest("a restart keeps what is declared, and nothing else"):
    workstation.succeed("echo 1 > /root/file && echo 1 > /tmp/file && echo 1 > /home/alice/.cache/file")
    machine_id = workstation.succeed("cat /etc/machine-id")
    workstation.shutdown()
    start(workstation)
    found("found")
    has_state()
    workstation.succeed(
        "test ! -e /root/file && test ! -e /tmp/file && test ! -e /home/alice/.cache/file",
        "grep key /home/alice/.config/locket/root.key",
        "runuser -u alice -- touch /home/alice/.config/file /home/alice/.cache/file",
    )
    assert workstation.succeed("cat /etc/machine-id") == machine_id

with subtest("a switch gives a new directory of state to its owner"):
    deploy("more")
    wait_for("switched@1/workstation .*number: 3, outcome: switched")
    workstation.succeed(
        "test $(stat -c %U:%G:%a /srv/music) = alice:users:750",
        "findmnt --noheadings --output SOURCE /srv/music | grep /srv/music",
    )

with subtest("the backup has the state, and no key or cache"):
    back_up()
    files = workstation.succeed("restic-state ls latest | grep ^/", timeout=long).splitlines()
    for path in ["/srv/photos/large", "/home/alice/notes/text", "/var/lib/private/dynamic/first"]:
        assert path in files, (path, files)
    for path in [".config/locket/", "/.cache", "/target/", "/var/lib/locket", "/var/log"]:
        assert not [it for it in files if path in it and not it.endswith("CACHEDIR.TAG")], (path, files)
    owner = workstation.succeed("stat -c %u /var/lib/counter/first")

with subtest("a new disk with the image and the credential joins, and does not start with a part of the state"):
    workstation.shutdown()
    new_disk()
    workstation.start()
    # It has the system of the host, and reboots.
    workstation.wait_for_shutdown(long)
    workstation.start()
    connect(workstation)
    workstation.wait_until_succeeds("test $(du -sm /persist/srv/photos | cut -f1) -gt 30", timeout=long)
    server.succeed("systemctl stop backup.socket && systemctl kill --signal=KILL 'backup@*'")
    workstation.wait_until_succeeds("systemctl is-failed locket-restore", timeout=long)
    print(workstation.succeed("journalctl -b -u locket-restore; du -sm /persist/srv/photos"))
    print(workstation.succeed("systemctl list-units --type=service --state=active,failed --no-pager"))

    def is_waiting():
        workstation.succeed(f"test -e {new}")
        workstation.fail("cd /srv/photos && sha256sum --check sums")
        for unit in ["counter", "dynamic", "diary", "multi-user.target", "timers.target"]:
            workstation.fail(f"systemctl is-active {unit}")
        # `locket` can receive another system.
        workstation.succeed("systemctl is-active nix-daemon.socket")
        workstation.succeed("systemctl start restic-backups-state")
        workstation.succeed("systemctl show --property=ConditionResult restic-backups-state | grep no")

    is_waiting()
    wait_for("failed-unit@1/workstation/locket-restore.service")
    assert server.succeed(locket("run root@workstation hostname"), timeout=long) == "workstation\n"

with subtest("the restore is repeated after a crash, too, and then the services start"):
    workstation.crash()
    workstation.start()
    connect(workstation)
    workstation.wait_until_succeeds("systemctl is-failed locket-restore", timeout=long)
    is_waiting()
    server.succeed("systemctl start backup.socket")
    found("found")
    workstation.wait_until_succeeds("systemctl is-active multi-user.target", timeout=long)
    has_state()
    assert workstation.succeed("stat -c %u /var/lib/counter/first") != owner
    workstation.succeed(f"test ! -e {new}", "systemctl is-active timers.target")
    wait_for("switched@1/workstation .*number: 3, outcome: switched")

with subtest("a restart restores nothing"):
    workstation.succeed("echo mine, changed > /home/alice/notes/text")
    workstation.shutdown()
    start(workstation)
    found("found")
    workstation.succeed("grep changed /home/alice/notes/text")
    workstation.succeed("systemctl show --property=ExecMainStartTimestampMonotonic locket-restore | grep '=0$'")
