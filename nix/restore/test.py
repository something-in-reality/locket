KEY = "LOCKET_KEY_FILE=/root/key"
SECRET = "modules/state/root/run/secrets/key.secret"
LOCKET = "locket -C /root/locket"
HOME = "/home/user"
# The longest that anything takes which has to happen. An emulated machine is about fifty times slower than a real one, and
# slower still beside others: at a first start `locketd` compiles its components for minutes.
LONGEST = dt.timedelta(hours=1)

# The host's backup, below the locket's storage on the second disk.
BACKUP = "/srv/locket/backup/machine"

# Each entry below a folder: its path, type, mode, owner, group and target, and the digest of each file.
LIST = r"""
cd "$1" && find . -mindepth 1 -printf '%P\t%y\t%m\t%u\t%g\t%l\n' | sort &&
  find . -type f -print0 | sort -z | xargs -0r sha256sum
"""


def quoted(text: str) -> str:
    return "'" + text.replace("'", "'\\''") + "'"


def owners(folders: list[str]) -> str:
    return machine.succeed(f"stat --format '%n %U:%G %a' {' '.join(folders)}")


def holds(folder: str) -> str:
    """Returns what is below `folder`, after the owner and the mode of the folder itself, which are the system's."""
    return owners([folder]) + machine.succeed(f"bash -c {quoted(LIST)} list {folder}")


def as_user(command: str) -> str:
    """Runs `command` with an empty input, so that nothing asks and waits."""
    return machine.succeed(f"su - user -c {quoted(command)} < /dev/null")


def state(unit: str) -> tuple[str, str]:
    shown = machine.get_unit_info(unit)
    return shown["ActiveState"], shown["Result"]


def recovers(unit: str) -> None:
    """Waits until the log says that `unit`, which has failed, runs again."""
    newest = f"su - user -c 'locket log' < /dev/null | grep -F '`{unit}` on machine' | tail -1 | grep Recovered"
    machine.wait_until_succeeds(newest, timeout=LONGEST)


def backs_up() -> None:
    machine.succeed("systemctl start locket-backup.service")


def starts() -> None:
    """Starts the machine, and mounts the driver's folder, which the host's own /tmp hides."""
    machine.start()
    machine.wait_for_unit("basic.target", timeout=LONGEST)
    machine.succeed("mkdir -p /tmp/shared && mount -t virtiofs shared /tmp/shared")


def starts_new() -> None:
    """Starts the machine with a new first disk."""
    disk = machine.state_dir / "empty0.qcow2"
    disk.unlink(missing_ok=True)
    disk.write_bytes(pathlib.Path(NEW).read_bytes())
    starts()


def loses_its_disk() -> None:
    """Starts the machine with a new first disk, and installs it again."""
    machine.succeed("sync")
    machine.shutdown()
    starts_new()
    machine.fail("test -e /var/lib/locket/kernel/declarations")
    installs()


def has_what_it_kept() -> None:
    machine.wait_for_unit("locket-restore.service")
    machine.wait_for_unit("diary.service")
    t.assertEqual(machine.succeed("cat /run/diary-found"), "first\n")
    for folder, held in kept.items():
        t.assertEqual(holds(folder), held)
    t.assertEqual(owners(components), owned)
    as_user("touch notes/again && rm notes/again && test ! -e /run/nologin")


def opens_its_secret() -> None:
    machine.wait_until_succeeds("grep --line-regexp opened /run/reader-found", timeout=LONGEST)


def installs() -> None:
    """Writes the first files of the machine, which has begun to boot, as a person does who installs it, and waits
    until it serves."""
    # Until the storage answers, no service with a state starts, and nobody but root logs in.
    machine.wait_until_succeeds("journalctl --boot --unit locket-restore | grep 'This host waits for'")
    machine.fail("systemctl is-active diary.service")
    machine.succeed("test -e /run/nologin")
    machine.copy_from_host(str(machine.out_dir / "first"), "/root/first")
    machine.succeed("install -D /root/first/declarations /var/lib/locket/kernel/declarations")
    machine.succeed("install -D /root/first/locket.cred /boot/loader/credentials/locket.cred")
    machine.wait_for_unit("multi-user.target", timeout=LONGEST)
    machine.wait_for_unit("locket.service")


starts_new()
machine.copy_from_host(PRINTED, "/etc/printed.json")
machine.succeed("mkdir /root/locket && echo '{ }' > /root/locket/locket.nix")
machine.succeed(f"{KEY} {LOCKET} new restore")
machine.fail(f"{KEY} {LOCKET} key credential machine /tmp/first")
machine.succeed(f"echo opened | {KEY} {LOCKET} seal {SECRET}")
machine.succeed(f"{KEY} {LOCKET} key credential machine /tmp/first")
for made in ["/tmp/first", "/root/key"]:
    machine.copy_from_machine(made)
installs()
machine.fail("test -e /var/lib/locket-restore/new")
machine.succeed("journalctl --boot --unit locket-restore | grep 'No backup of this host in file:///srv/locket'")
opens_its_secret()
t.assertEqual(machine.succeed("systemctl show --property=NRestarts --value locket-restore").strip(), "0")
t.assertNotIn("locket-restore", as_user("locket log"))

with subtest("a host backs up what it keeps, and nothing that opens its secrets"):
    as_user(r"""
        mkdir -p notes/deep/er .config/app .config/locket downloads notes/cache
        printf 'one\n' > notes/one
        printf 'no newline at the end' > 'notes/a name with spaces'
        printf x > notes/grüße
        : > notes/empty
        head -c 3000000 /dev/urandom > notes/deep/large
        ln -s deep/large notes/link
        ln -s nowhere notes/dangling
        chmod 0400 notes/one
        chmod 0700 notes/deep/er
        chmod 2750 notes/deep
        printf 'a = 1' > .config/app/settings
        printf 'marker' > .config/locket/key
        printf 'large' > downloads/image
    """)
    machine.succeed("cd /var/lib/diary && echo first > first && chown nobody:nogroup first && chmod 0640 first")
    folders = [f"{HOME}/notes", f"{HOME}/.config/app", "/var/lib/diary"]
    kept = {folder: holds(folder) for folder in folders}
    # An editor replaces the link of a file that the configuration places, so the backup has a file there.
    placed = f"{HOME}/.config/app/placed"
    t.assertIn("/nix/store/", machine.succeed(f"readlink {placed}"))
    as_user("rm .config/app/placed && echo edited > .config/app/placed")
    machine.succeed("cd /srv && echo old | tee photos/one library/one library/films/one")
    backs_up()
    saved = machine.succeed("locket-backup ls latest")
    print(saved)
    for path in ["notes/deep/large", ".config/app/settings", "var/lib/diary/first", "srv/library/films/one"]:
        t.assertIn(path, saved)
    for path in [".config/locket", "downloads/image", "run/secrets", "locket.cred"]:
        t.assertNotIn(path, saved)
    components = [f"/{folder}" for folder in re.findall(r"^var/lib/locket/[^/\s]+$", saved, re.MULTILINE)]
    owned = "".join(f"{folder} root:root 700\n" for folder in components)
    t.assertIn("/var/lib/locket/builder", components)
    t.assertEqual(owners(components), owned)

with subtest("a host that has lost its disk restores what it kept, before the services that use it"):
    # The other disks are not lost, and have what is newer than the backup.
    machine.succeed("cd /srv && echo new | tee photos/one library/one library/films/one")
    machine.succeed("rm /srv/photos/lost+found -r && chmod 0711 /srv/library/films")
    loses_its_disk()
    t.assertEqual(machine.succeed("cd /srv && cat photos/one library/one library/films/one"), "new\nold\nnew\n")
    t.assertEqual(owners(["/srv/library/films"]), "/srv/library/films root:root 711\n")
    said = machine.succeed("journalctl --boot --unit locket-restore --output cat")
    t.assertIn("which stay as they are: /srv/photos /srv/library/films.", said)
    machine.succeed("locket-restore /srv/photos")
    t.assertEqual(machine.succeed("cat /srv/photos/one"), "old\n")
    has_what_it_kept()
    opens_its_secret()
    machine.fail(f"test -e {HOME}/downloads/image")
    machine.fail(f"test -e {HOME}/.config/locket/key")

with subtest("a person restores one folder, of the newest backup or of an older one"):
    notes = f"{HOME}/notes"
    older = re.findall(r'"id": *"([0-9a-f]{64})"', machine.succeed("locket-backup snapshots --json"))
    t.assertEqual(len(older), 1, older)
    as_user("cd notes && rm deep/large && chmod 0600 one && echo two > one && echo new > new")
    machine.succeed(f"locket-restore {notes}")
    # A file that the backup does not have stays.
    t.assertEqual(as_user("cat notes/new && rm notes/new"), "new\n")
    t.assertEqual(holds(notes), kept[notes])
    # What is of another kind makes way, and nothing is written through a link.
    as_user(r"""
        mkdir outside && echo mine > outside/file && echo mine > outside/large
        cd notes && rm -r one link dangling empty deep
        ln -s ~/outside/file one && ln -s ~/outside deep && ln -s one link && mkdir empty && echo x > dangling
    """)
    machine.succeed(f"locket-restore {notes}")
    t.assertEqual(holds(notes), kept[notes])
    t.assertEqual(as_user("cat outside/file outside/large && ls -A outside | wc -l"), "mine\nmine\n2\n")
    machine.succeed(f"test -z \"$(find {HOME} -name '.locket-restore*')\"")
    as_user("cd notes && chmod 0600 one && echo two > one")
    newer = holds(notes)
    backs_up()
    machine.succeed(f"locket-restore {notes} {older[0]}")
    t.assertEqual(holds(notes), kept[notes])
    machine.succeed(f"locket-restore {notes}")
    t.assertEqual(holds(notes), newer)
    kept[notes] = newer

with subtest("rustic alone reads the backup, by the password that the locket's key gives"):
    machine.copy_from_host(str(machine.out_dir / "key"), "/root/key")
    machine.copy_from_host(PRINTED, "/etc/printed.json")
    machine.succeed("mkdir -p /root/locket && echo '{ }' > /root/locket/locket.nix")
    machine.succeed(f"{KEY} {LOCKET} key secret restore machine/nixos backup > /root/password")
    machine.succeed("systemctl stop locket.service")
    alone = "cd / && env -i PATH=$PATH HOME=/root/none rustic --no-cache --password-file"
    alone = f"{alone} %s -r {BACKUP} dump latest:{HOME}/.config/app/settings"
    t.assertEqual(machine.succeed(alone % "/root/password"), "a = 1")
    machine.succeed("echo another > /root/wrong")
    machine.fail(alone % "/root/wrong")
    machine.succeed("systemctl start locket.service")

with subtest("a damaged backup is found"):
    machine.wait_until_succeeds("locket-backup check --read-data", timeout=LONGEST)
    pack = machine.succeed(f"find {BACKUP}/data -type f -printf '%s %p\\n' | sort -n | tail -1").split()[1]
    # Beside the backup, on the disk that the machine does not lose.
    machine.succeed(f"cp {pack} /srv/locket/pack && chmod u+w {pack}")
    machine.succeed(f"printf '\\377\\377\\377\\377' | dd of={pack} bs=1 seek=1000 conv=notrunc")
    machine.fail(f"cmp {pack} /srv/locket/pack")
    print(machine.fail("locket-backup check --read-data 2>&1"))

with subtest("no service starts without its state where the backup cannot be restored, and each does once it can"):
    loses_its_disk()
    t.assertEqual(machine.get_unit_info("locket-restore")["ActiveState"], "failed")
    t.assertEqual(machine.get_unit_info("diary")["ActiveState"], "inactive")
    machine.fail("test -e /run/diary-found")
    print(machine.succeed("journalctl --boot --unit locket-restore --output cat"))
    machine.succeed(f"cat /srv/locket/pack > {pack}")
    machine.shutdown()
    starts()
    machine.copy_from_host(str(machine.out_dir / "first"), "/root/first")
    machine.succeed("install -D /root/first/locket.cred /boot/loader/credentials/locket.cred")
    machine.wait_for_unit("multi-user.target", timeout=LONGEST)
    has_what_it_kept()
    machine.succeed("locket-backup check --read-data")

with subtest("a host that was there before its storage keeps what it has, and waits for no storage"):

    def keeps(newer: dict[str, str]) -> None:
        for folder, held in newer.items():
            t.assertEqual(holds(folder), held)
        machine.succeed("systemctl is-active diary.service")
        machine.succeed("test ! -e /run/nologin")

    def switches(system: str) -> None:
        machine.succeed(f"{system}/bin/switch-to-configuration test", timeout=LONGEST)
        t.assertEqual(machine.execute("systemctl is-active locket.service")[1].strip(), "inactive")

    # The kernel's component would switch the host back to the declared system, and write the password by which
    # the storage answers. The kernel starts again with the next boot, which empties /run.
    machine.succeed(r"""
        mkdir -p /run/systemd/system/locket.service.d
        printf '[Unit]\nConditionPathExists=/none\n' > /run/systemd/system/locket.service.d/off.conf
        systemctl daemon-reload && systemctl stop locket.service && rm -rf /run/secrets/storage
    """)
    switches(BEFORE)
    machine.fail("systemctl cat locket-restore.service")
    machine.succeed("rm -rf /var/lib/locket-restore")
    as_user("cd notes && chmod 0600 one && echo newer > one && echo newer > since && rm empty")
    machine.succeed("echo second > /var/lib/diary/second")
    newer = {folder: holds(folder) for folder in kept}
    switches(THIS)
    machine.succeed("systemctl cat locket-restore.service")
    keeps(newer)
    machine.shutdown()
    starts()
    machine.wait_for_unit("multi-user.target", timeout=LONGEST)
    keeps(newer)
    # A backup right after the boot fails without the password, which comes with the credential, and starts again.
    machine.fail("test -e /run/secrets/storage/password")
    machine.succeed("systemd-run --unit asked --property Type=exec --remain-after-exit systemctl start locket-backup.service")
    machine.wait_until_succeeds("test $(systemctl show --property=NRestarts --value locket-backup) -gt 0")
    t.assertEqual(state("asked"), ("active", "success"))
    machine.copy_from_host(str(machine.out_dir / "first"), "/root/first")
    machine.succeed("install -D /root/first/locket.cred /boot/loader/credentials/locket.cred")
    machine.wait_for_unit("locket.service")
    machine.wait_until_succeeds("systemctl show --property=SubState asked | grep exited", timeout=LONGEST)
    t.assertEqual(state("asked"), ("active", "success"))
    recovers("locket-backup.service")
    keeps(newer)
    t.assertIn("notes/since", machine.succeed("locket-backup ls latest"))
    machine.succeed("systemctl start locket-backup-check.service")

with subtest("the first backup of a host makes its repository"):
    machine.succeed(f"rm -rf {BACKUP}")
    backs_up()
    t.assertIn("notes/since", machine.succeed("locket-backup ls latest"))

with subtest("a backup whose storage stays away fails"):
    machine.succeed("systemctl stop locket.service && mv /run/secrets/storage /run/secrets/away")
    # The ten starts, without the time between them.
    machine.succeed(r"""
        mkdir -p /run/systemd/system/locket-backup.service.d
        printf '[Service]\nRestartSec=1s\n' > /run/systemd/system/locket-backup.service.d/soon.conf
        systemctl daemon-reload
    """)
    machine.fail("systemctl start locket-backup.service")
    t.assertEqual(state("locket-backup"), ("failed", "start-limit-hit"))

with subtest("a new host begins empty once a person deletes the file"):
    machine.shutdown()
    starts_new()
    machine.wait_until_succeeds("journalctl --boot --unit locket-restore | grep 'This host waits for'")
    t.assertEqual(state("diary")[0], "inactive")
    machine.succeed("rm /var/lib/locket-restore/new")
    machine.wait_for_unit("diary.service", timeout=LONGEST)
    machine.wait_for_unit("multi-user.target", timeout=LONGEST)
    t.assertEqual(machine.succeed("cat /run/diary-found"), "")
    machine.fail("test -e /run/nologin")
