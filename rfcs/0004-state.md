- Feature Name: `state`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0004: State and backup

## Summary

A module declares the directories that contain state. Each host saves them every hour with [restic](https://restic.net) to an encrypted repository in the storage of the log. A host without a credential for the storage reaches its repository through the log host.

## Motivation

The events of a locket are in the log, and its systems follow from the configuration. Mail, home directories and databases are in neither. They are lost with the disk of a host.

## Guide-level explanation

```nix
# modules/mail/default.nix
services.locket.state = [ "/var/lib/stalwart" ];

# users/alice/default.nix
services.locket.state = [ "/home/alice" ];
services.locket.exclude = [ "/home/alice/.cache" "/home/alice/.mozilla/firefox/*/storage/default/http*" ];
```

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

A host that is lost is installed again, receives its credential, and switches to its system. Its state is then restored while the services that use it are stopped:

```sh
systemctl stop stalwart
restic-state restore latest:/var/lib/stalwart --target /var/lib/stalwart --delete --ownership-by-name
systemctl start stalwart
```

## Reference-level explanation

### State

`services.locket.state` is a list of absolute paths, and `services.locket.exclude` a list of [patterns](https://restic.readthedocs.io/en/stable/040_backup.html#excluding-files) for files that the backup does not contain. Each module adds its own. Both options exist on NixOS and macOS.

> `r[state.declared]` A path of a host that is not below a declared directory MUST be reproducible from the configuration and the log. A backup contains declared directories only.

### Backup

The unit `restic-backups-state`, of [`services.restic.backups`](https://search.nixos.org/options?query=services.restic.backups) in NixOS, runs every hour, and keeps the last 48 hourly, 14 daily, 4 weekly and 6 monthly backups, and those with the tag `keep`.

> `r[backup.consistent]` The files of a service MUST be saved as they are at one instant.

A service whose `StateDirectory` is declared is therefore frozen with [`systemctl freeze`](https://www.freedesktop.org/software/systemd/man/latest/systemctl.html#freeze%20PATTERN%E2%80%A6) while restic runs. The saved files are those that a kill of its processes at this instant would leave, from which a database recovers. Connections to the service are delayed and not closed. Other files, such as those of a user's programs, are read while they can be written.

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

## Drawbacks

- A service is unavailable while its host is saved.
- The state since the last backup is lost with the disk, and no host is saved while the log host is absent.
- A host that is new does not restore its state by itself.
- A host that has been off is reported when somebody runs `locket diff`, unless an app waits for this time.
- A mirror takes the space of the storage, and of what was deleted in the last 30 days.

## Rationale and alternatives

**Why does a host not write to the storage itself?** Accounts and policies for a part of a bucket differ between providers. **Why not through blobs and events?** An adapter for restic's protocol on the functions of the log has 99 lines. Each object of a repository would be an event.

**Why freeze, and not copy?** A copy of files that a service writes is not of one instant. In a test, Stalwart stored about 300 messages per second. Of three copies that were made while its processes were stopped with `SIGSTOP`, three opened and had every acknowledged message (23,701 to 27,515). Of three copies of the running service, none opened: the database had deleted files during the copy.

**Why does a mirror not read the bucket itself?** It would need the credential of the storage, which can also delete it. **Why SFTP?** `rclone` serves and reads it, with the times of the files, and `--stdio` serves it on a stream.

## Unresolved questions

None.
