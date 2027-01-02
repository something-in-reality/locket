- Feature Name: `state`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0004: State and backup

## Summary

A module declares the directories that contain state. A host with the disk layout of Locket starts with an empty root and mounts these directories from its disk, so nothing else survives a restart. Each host saves them every hour with [restic](https://restic.net) to an encrypted repository in the storage of the log, and a new disk is restored from it before the services of the host start. A host without a credential for the storage reaches its repository through the log host.

## Motivation

The events of a locket are in the log, and its systems follow from the configuration. Mail, home directories and databases are in neither. They are lost with the disk of a host. A directory that nobody has declared is not in the backup, which is noticed when the disk is lost. If only the declared directories survive a restart, it is noticed at the next one.

## Guide-level explanation

```nix
# modules/base.nix
{ inputs, ... }:
{
  imports = [ inputs.locket.nixosModules.disk ];
}

# modules/photos.nix: a service with a `StateDirectory` needs no declaration.
services.locket.state = [ "/srv/photos" ];

# users/alice/default.nix
services.locket.state = [ "~/notes" ];
```

`/srv/photos`, `/home/alice/notes`, the directory of the root key and the `StateDirectory` of each service survive a restart. All of them but the root key are in the backup. Everything else on the root file system is gone after a restart, and what the configuration declares is made again.

`restic-state` on a host is `restic` with the repository and the password of this host:

```sh
locket run workstation sudo restic-state snapshots
locket run workstation sudo restic-state restore 3f2a91c7:/home/alice/notes --target /home/alice/notes
```

Of the backups of one hour, only the last one is kept. A backup made by hand, such as before a risky change, is therefore replaced by the next one of the same hour, unless it has the tag `keep`:

```sh
systemctl start restic-backups-state
restic-state tag --add keep latest
```

The tag gives the backup another id. It is kept until `restic-state forget <id>` removes it.

A lost host needs a disk with the image and its credential. The image is the same for every host of a platform:

```sh
nix build github:something-in-reality/locket#packages.aarch64-linux.image
zstd -d result/locket.raw.zst -o disk.raw && truncate --size=20G disk.raw
locket key workstation > locket-host.cred
mmd -i disk.raw@@1M ::/loader/credentials
mcopy -i disk.raw@@1M locket-host.cred ::/loader/credentials/
```

The machine that starts from `disk.raw` joins the locket, switches to its system, restores the newest backup, and starts its services. On a physical disk, the credential is copied to the mounted partition `esp`. On a machine of Google Cloud, the metadata contains it (RFC 0002).

A host can run another one as a virtual machine, a guest. The guest is declared in `hosts` like every host, and the module of the host that runs it states its hardware:

```nix
# modules/server.nix
services.locket.guests.workstation = { memory = 4; disk = 40; };
```

On NixOS, this makes its disk and starts it. On a Mac, this writes the two values for the app Hypervisor. The user writes `disk.raw` with the commands above to `~/.hypervisor/workstation/`, and starts the guest in the app.

## Reference-level explanation

### State

`services.locket.state` is a list of paths of directories. Each module adds its own. The option exists on NixOS and macOS.

- An absolute path is this directory.
- `~/<path>` is a directory in the home of a user: of `alice` in the module `users/alice`, and of each user of the host in any other module.
- On NixOS, `/var/lib/<name>` of each `StateDirectory` in `systemd.services` is added, or `/var/lib/private/<name>` for a service with `DynamicUser`, and so is the directory in which hjem records the files of the homes.

The list decides what is mounted, saved, frozen and restored.

> `r[state.declared]` A path of a host that is not below a declared directory MUST be reproducible from the configuration and the log. A backup contains declared directories only.

### Disk

`nixosModules.disk` declares the file systems of a disk with two partitions, which are found by their labels. A host that does not import it declares its own `fileSystems`, and nothing in this section applies to it.

| Mounted at | From | |
|---|---|---|
| `/` | tmpfs | empty at each start |
| `/boot` | the partition `esp` | boot loader, credential of the host |
| `/persist` | the partition `persist`, ext4 | |
| `/nix`, and each directory below | the same path in `persist` | bind mount |
| the directories of `services.locket.state` | | in the backup |
| `/etc/machine-id`, `/var/lib/nixos`, `/var/lib/systemd`, `/var/log`, `/var/lib/locket`, `/var/lib/machines` | | not in the backup |
| `/tmp`, `/var/cache`, `~/.cache` | | not in the backup, emptied at each start |

The host key of `sshd` is in `/persist/etc/ssh`, and not in the backup.

`persist` has every directory at the path that it has on the host. A disk whose partition `persist` was mounted at `/` is therefore used as it is.

The initrd grows the partition `persist` to the end of the disk, and mounts what systemd and the activation need. The activation script `state` then creates each directory that is missing, as the user in whose home it is, and copies it to `persist`. A directory that has files when it is declared keeps them. Units of the type `mount`, which `local-fs.target` requires, mount the directories. systemd adds `RequiresMountsFor` for the `StateDirectory` of a service, so it starts after its mount, or not at all.

> `r[state.kept]` A switch MUST fail before it changes the host if `persist` has a file that is in no directory of the table. It MUST name the file.

This is a check of `system.preSwitchChecks`, so it runs when the system becomes that of the next boot. The outcome of the deployment is `failed` with the names, of which it prints 20. The user declares the directory or deletes the file. Empty files do not count, nor do those in a directory `.cache`, or those that NixOS generates, such as `/etc/passwd`. A host changes to this layout, and from it, by a reboot, since `system.switch.inhibitors` contains the layout.

### Backup

The unit `restic-backups-state`, of [`services.restic.backups`](https://search.nixos.org/options?query=services.restic.backups) in NixOS, runs every hour, or at the next start if the host was off, and keeps the last 48 hourly, 14 daily, 4 weekly and 6 monthly backups, and those with the tag `keep`.

The backup does not contain the directories of the table that say so, a directory with a [`CACHEDIR.TAG`](https://bford.info/cachedir/), or what decrypts a secret:

> `r[backup.secrets]` A backup MUST NOT contain the root key, the credential of the host or `/run/secrets`, whichever directories are declared.

The root key is each path that ends in `.config/locket`. The disk module keeps `~/.config/locket` of each user, so that a root key can't be lost by a restart.

> `r[backup.consistent]` The files of a service MUST be saved as they are at one instant.

A service with a `StateDirectory` is therefore frozen with [`systemctl freeze`](https://www.freedesktop.org/software/systemd/man/latest/systemctl.html#freeze%20PATTERN%E2%80%A6) while restic runs. The saved files are those that a kill of its processes at this instant would leave, from which a database recovers. Connections to the service are delayed and not closed. A service that is ordered before a target of the network, such as `dhcpcd`, is not frozen, since the backup needs the network. Other files, such as those of a user's programs, are read while they can be written.

### Restore

The image contains the file `/var/lib/locket/new`. While it exists, the state of the host has not been restored. This also applies to a host with other file systems on the disk of the image.

> `r[restore.first]` A service of the host MUST NOT start before the state is complete, unless the restore needs it.
>
> `r[restore.keep]` A restore MUST NOT write to a disk whose state is complete.
>
> `r[restore.repeat]` A restore that has failed or was interrupted MUST be repeated. The host MUST accept logins meanwhile.

```text
image     locket.service ── copy ── boot ── reboot
system    default.target = locket-restore.target
            ├─ the enabled services that are ordered before a target of the network
            ├─ backup.socket, locket.service, sshd.socket, systemd-bless-boot.service
            └─ locket-restore.timer ── locket-restore.service ── rm /var/lib/locket/new ── default.target = multi-user.target
```

1. The image waits for the credential of the host in its partition `esp`. It joins the locket, copies the system of the host, and reboots into it. The image never switches in place, since `system.switch.inhibitors` contains `image`.
2. In the system of the host, a [generator](https://www.freedesktop.org/software/systemd/man/latest/systemd.generator.html) of systemd replaces `default.target` by `locket-restore.target` while the file exists. This target requires `sysinit.target` and wants what the host needs to be connected, and `backup.socket`, by which a log host reaches its own repository. It does not want `multi-user.target`, `sockets.target` or `timers.target`, so no other service starts.
3. `locket-restore.service` waits until the host is connected, and restores the newest backup to the disk with the owners by name, since a new system can give a user another number. A host that has no backup is new, and nothing is restored.
4. After the files have been written to the disk, the service removes `/var/lib/locket/new`, and starts the default target of the system.

If the service fails, the timer starts it again 5 minutes after its end. It continues with the files that are there, and replaces those that differ from the backup. Until then, `failed-unit/<host>/locket-restore.service` is in the log, by `r[host.units]`, and `locket run root@<host>` opens a shell. The next deployment can replace a system whose restore fails. `restic-backups-state` does not run while the file exists, so the newest backup is never one of a part of the state.

### Guests

`services.locket.guests.<name>` has the memory and the size of the disk in GiB. It says nothing of the program that runs the guest, which decides the number of virtual CPUs: `systemd-vmspawn` gives one, and Hypervisor all but two of the cores of the Mac. The name is that of a host with the same platform.

On NixOS, the runner is the unit `systemd-vmspawn@<name>.service` of systemd, which starts QEMU with UEFI. The disk is `/var/lib/machines/<name>.raw`, where `machinectl` lists it, also after the guest is no longer declared. The directory is kept and not in a backup, since the guest has its own. If there is none, the unit makes it with `systemd-repart` from the definitions of the partitions of the image, beside its place, and then renames it. The system of the host thus references the system of the image, most of which a public cache has, and not the file of the image.

QEMU opens the connections of the guest (its network in user mode), so the host needs no interface, no address range and no rule of the firewall for it. Nothing can connect to the guest except through Locket: it opens a connection to the log host as every host does, and iroh connects other machines with it by a relay, or directly if it finds a way. `locket run <guest>`, the addresses of apps and backups work as on a host behind the router of a home, also from the host that runs the guest. The guest does not reach the loopback and the link-local addresses of the host, so it uses the resolver of the host only if that is `systemd-resolved`, as with `networking.useNetworkd`. A guest can't be a public host, since no visitor reaches its ports: the host that runs it, or another one, is public and answers for the apps of the guest.

> `r[guest.disk]` A host MUST NOT replace, shrink or delete the disk of a guest.
>
> `r[guest.credential]` The credential of a guest MUST be a secret of the host that runs it, `/run/secrets/guests/<name>`, which `locket deploy` computes from the root key. It is copied to the partition `esp` when the disk is made, and without it there is no disk.
>
> `r[guest.one]` `locket deploy` MUST fail if a guest or a machine of Google Cloud has the name of no host, if two of them have the same name, as two machines would have the key of the host, and if a host is its own guest.

A guest that is no longer declared is stopped, and its disk remains until the user deletes it. If another host declares it, it starts there from a new disk, and restores its state. Two limits remain. While the host that ran it is offline, the guest continues to run there, so two machines have its key. If the guest moves back later, it starts from its old disk, with the state that it had when it left. A switch does not restart a guest: another size holds from its next start.

On nix-darwin, the app Hypervisor is the runner. Locket sets its option `services.hypervisor.guests.<name>`, and the module of the app writes the memory and the size of the disk to the `config.toml` of the guest, which reads it when it starts. The app makes a disk larger and never smaller. Locket neither starts nor stops the guest, and does not have its credential there. A Mac builds its own system and can't build a system of Linux, so Locket does not make the disk. A module sets what only Hypervisor has, such as the microphone, in the option of Hypervisor.

### Repository

The repository of a host is `backup/<host>/` in the storage, beside the objects of the log. It has the format of restic, so restic reads it in the bucket without Locket.

```text
restic ── /run/locket/backup ── daemon ── stream to the log host ── daemon ── /run/backup.socket ── rclone ── storage
```

The daemon connects each connection to the socket `/run/locket/backup` to a stream to the log host. There, the daemon connects a stream with the protocol `backup` (RFC 0001) to `/run/backup.socket`, and writes the authenticated name of the host first. systemd starts [`rclone serve restic --stdio`](https://rclone.org/commands/rclone_serve_restic/) for each connection, with the storage in the credential of the log host.

> `r[backup.own]` The log host MUST derive the path of a repository from the authenticated name of the host. A host MUST NOT reach the repository of another.

### Password

The password of a repository is the key that is derived from the key of the host with the name `backup`, in hexadecimal digits. The daemon writes it to `/var/lib/locket/backup.key`, which only root can read.

> `r[backup.words]` The root key, the storage and the public programs restic and `b3sum` MUST suffice to read every backup.

```sh
key=$(printf %02x $(locket key workstation | jq '.key[]'))
export RESTIC_PASSWORD=$({ echo $key | xxd -r -p; printf backup; } | b3sum --no-names --derive-key 'locket 2026-12-26 derived key')
restic --repo gs:example-log:/backup/workstation restore latest --target .
```

`locket key` needs a configuration that names the host, and neither a log nor a host.

### Failure

A backup that fails is the event `failed-unit/<host>/restic-backups-state.service`, by `r[host.units]`, and the next one that succeeds removes it. A host that is running therefore either has a backup of the last hour or this event. A host that is off has no `connected/<host>`.

> `r[backup.failure]` The daemon MUST accept logins while it can't serve the backup.

The daemon tries again every minute, so a host with a full disk remains accessible.

### Age

After each backup, the host publishes `saved/<host>`, with the time at which it ended and the size of the state. After each copy of the storage, a mirror publishes `saved/<host>/mirror`. The programs write both to `/var/lib/locket/saved/`, from which the daemon publishes them. `locket diff` names what is older than a day, or was never made:

```text
$ locket diff
no changes
! laptop/mirror last saved 2026-12-28 04:00
! workstation  never saved
```

> `r[backup.age]` `locket diff` MUST name each deployed host that has state and no backup of the last day, and each mirror without a copy of the last day.

### Mirrors

```nix
log = {
  hosts = [ "server" ];
  storage = "gs://example-log";
  mirrors = [ "laptop" ];
};
```

Each host in `log.mirrors` copies the storage every hour into `/var/lib/locket/mirror/storage`, by [`rclone sync`](https://rclone.org/commands/rclone_sync/). What has been deleted in the storage, or replaced, is moved to `/var/lib/locket/mirror/deleted/<date>`, and kept there for 30 days.

The mirror reads the storage through the log host, in the same way in which a host reaches its repository. The daemon of the mirror connects each connection to `/run/locket/mirror` to a stream with the protocol `mirror`. On the log host, the first line at `/run/backup.socket` is then empty, and systemd starts [`rclone serve sftp --stdio --read-only`](https://rclone.org/commands/rclone_serve_sftp/) with the whole storage.

> `r[mirror.read]` The log host MUST serve the storage only to the mirrors of the current configuration, and MUST NOT let them change it.

The copy is a storage: `file:///var/lib/locket/mirror/storage` opens as a log, and `restic --repo /var/lib/locket/mirror/storage/backup/<host>` reads the backups of a host. The storage changes while it is copied, so the order makes the copy consistent:

1. `log/`, then `blob/`. An event is stored after the blobs that it references, and a blob outlives its last reference by 30 days.
2. In `backup/`, `snapshots/`, then `index/`, then everything else. restic writes them in the opposite order. The locks are not copied.

A file that is deleted while `rclone` copies it is an error, after which `rclone` lists the files again. It deletes nothing in the copy if errors remain. If restic removes old data between the second and the third part of step 2, the index in the copy is older than the data until the next hour. `restic repair index` makes it again from the data.

> `r[mirror.order]` A mirror MUST copy a file before those that it references.

## Security considerations

A host can delete its own repository. The bucket retains deleted objects for the period that its provider is configured for, 30 days in the example. The log host can delete every repository, and reads only its own. A mirror can read the whole storage: the events and the blobs, which every host can read, and the backups, which are encrypted for their hosts.

Root of a host that runs a guest can read the disk and the credential of the guest. A guest that is the log host therefore gives it the whole locket.

The connections of a guest are connections of the host. The guest reaches what the host reaches, and the ports that are open on the addresses of the host, also those that its firewall closes to others. It can't connect to the loopback address of the host, where the services of the apps are: `IPAddressDeny=localhost` applies to QEMU. `127.0.0.53`, the resolver of systemd, is excepted. A host whose `/etc/resolv.conf` has another loopback address gives its guest no DNS, and the guest does not join.

## Drawbacks

- A service is unavailable while its host is saved.
- The state since the last backup is lost with the disk, and no host is saved while the log host is absent.
- A host that has been off is reported when somebody runs `locket diff`, unless an app waits for this time.
- A mirror takes the space of the storage, and of what was deleted in the last 30 days.
- A `StateDirectory` that is only in the unit file of a package, and not in `systemd.services`, has to be declared.
- What is not declared is lost at a restart. This includes passwords that `passwd` has set, in place of which a module sets `hashedPasswordFile`.
- The root file system is in memory, so a program that writes much to an undeclared directory uses memory.
- A host that is restored is unavailable until all of its state is there.
- The image has the drivers of NixOS without their firmware, which has 881 MB, so a machine whose network card needs firmware can't start from it. NixOS is installed there in another way.

## Rationale and alternatives

**Why does a host not write to the storage itself?** Accounts and policies for a part of a bucket differ between providers. **Why not through blobs and events?** An adapter for restic's protocol on the functions of the log has 99 lines. Each object of a repository would be an event.

**Why freeze, and not copy?** A copy of files that a service writes is not of one instant. In a test, Stalwart stored about 300 messages per second. Of three copies that were made while its processes were stopped with `SIGSTOP`, three opened and had every acknowledged message (23,701 to 27,515). Of three copies of the running service, none opened: the database had deleted files during the copy.

**Why does a mirror not read the bucket itself?** It would need the credential of the storage, which can also delete it. **Why SFTP?** `rclone` serves and reads it, with the times of the files, and `--stdio` serves it on a stream.

**Why bind mounts, and not the flake [impermanence](https://github.com/nix-community/impermanence)?** Its options state the directories, their owners and the files in another form, into which `services.locket.state` would be translated. The bind mounts have fewer lines than this translation.

**Why does a target replace the default one, and not an order between the restore and the services?** An order names the services that use the state. A service without a `StateDirectory`, such as one that runs in the home of a user, would be missing.

**Why is a new disk marked, and not recognized by its empty directories?** After an interrupted restore they are not empty.

**Why `systemd-vmspawn`, and not a module for virtual machines?** It is part of systemd, starts the disk of the image without changes, and registers the guest, so that `machinectl` lists it. microvm.nix is another input of the flake, and starts a system of the host's store. systemd calls `systemd-vmspawn` experimental, so its options can change. **Why not an interface of the host for each guest?** `--network-tap` needs systemd-networkd, a range of addresses, NAT, and an open port for DHCP on the host, whose network another program may configure. It would let the host and the guest connect without Locket, and the guest would be behind NAT all the same.

## Unresolved questions

None.
