- Feature Name: `macos`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0005: Hosts with macOS

## Summary

A host whose platform ends in `-darwin` runs the same daemon as a NixOS host and switches to a system of [nix-darwin](https://github.com/nix-darwin/nix-darwin). launchd takes the place of systemd. A guest on such a host is a NixOS host that a module of nix-darwin starts, and Locket has no part in it.

## Motivation

RFC 0001 specifies hosts with NixOS. macOS has no boot entries, no credentials of services and no state `failed`, so four of its rules need another form or do not apply.

## Guide-level explanation

```nix
hosts.laptop = {
  platform = "aarch64-darwin";
  users = [ "alice" ];
  modules = [ "base" "macos" ];
};
```

A Mac receives its credential before its first system:

```sh
sudo install -d -m 0700 /var/lib/locket/credential
locket key laptop | sudo tee /var/lib/locket/credential/locket > /dev/null
sudo darwin-rebuild switch --flake .#laptop
```

After that, `locket deploy` and `locket run laptop` work as for every other host. The system of a Mac is built on a Mac: `locket deploy` runs on a Mac, or on a machine whose Nix has a [remote builder](https://nix.dev/manual/nix/latest/advanced-topics/distributed-builds) for `aarch64-darwin`.

macOS protects some files from every program, also from root. The owner gives a program the permission Full Disk Access in System Settings > Privacy & Security, at the Mac:

| Program | Needed for |
|---|---|
| `services.locket.launcher`, by default `/usr/bin/env` | switching to a system that installs apps, and the backup of protected files |
| `/usr/sbin/sshd` | files such as `~/Documents` in a login |

Whether the default is enough is not tested: `/usr/bin/env` becomes the program that it starts, and macOS may not apply its permission to that program. A launcher that remains the parent of the activation works (tested on macOS 27.2). Without the permission, a switch to a system with apps fails before it changes anything, and `switched` has the message of nix-darwin.

A daemon that needs a secret runs while the secret exists:

```nix
launchd.daemons.sync = {
  script = "exec sync --token-file /run/secrets/macos/sync";
  serviceConfig.KeepAlive.PathState."/run/secrets/macos/sync" = true;
};
```

### Guests

A guest is a host of its own. Its credential is a secret of the Mac that runs it:

```sh
locket key vm | locket secret seal modules/macos/vm.secret
```

With [Hypervisor](https://github.com/something-in-reality/hypervisor), the module `macos` then contains:

```nix
services.hypervisor = {
  enable = true;
  guests.vm = {
    memory = "12GiB";
    disk = "250GiB";
    image = ./disk.raw.zst;
    credentials.locket-host = "/run/secrets/macos/vm";
  };
};
```

An activation makes the disk of a guest that has none, and writes the credential to its boot partition. The guest starts, connects, and switches to its system.

## Reference-level explanation

| | NixOS | macOS |
|---|---|---|
| Credential | `locket-host.cred` on the boot partition | `/var/lib/locket/credential/locket` |
| Switch | `switch-to-configuration boot`, then `test` | `activate` |
| Next start | a boot entry with three attempts | the system of the profile |
| Secrets | `/run/secrets`, in memory | `/run/secrets`, on the disk until the next start |
| Login | a socket unit with `sshd -i` at a Unix socket | a launchd job with `sshd -i` at `127.0.0.1:23522` |
| Failure of a service | the state `failed` | the last exit status |
| Messages of a service | the journal | `/var/log/<name>.log` |

### Switch

The app `switch` of RFC 0001 decides the steps of the host, with these meanings:

| In `machine` and `step` | On macOS |
|---|---|
| `next` | it is the current one of the profile `/nix/var/nix/profiles/system` |
| `boot` | sets this profile |
| `switch` | starts the launchd job `org.nixos.locket-switch`, which runs its `activate` |
| `switching` | the job has a process |
| `wanted` | `/run/current-system` leads to it, no activation has begun without succeeding, and its secrets are decrypted |
| `failed`, `needs-reboot`, `in-use` | never |

The outcomes are therefore `switched` and `failed`, and `r[host.connected]` does not apply. A Mac whose system was activated before it received its secrets is switched to it again.

`services.locket.launcher` is the program of the job, and by default `/usr/bin/env`. The definition of the job is the same in every system, so an activation does not end it, while the job of the daemon is replaced if it has changed. A start of the daemon continues with what it finds.

> `r[macos.complete]` A host MUST NOT publish `switched` for a system whose last activation has not succeeded.

At a start, nix-darwin sets `/run/current-system` to the system of the profile and activates `/etc` alone. After an activation that has failed or was interrupted, a restart would otherwise make the system the running one. The job therefore creates the file `/var/lib/locket/activating` before the activation, and removes it after a success. As long as it exists, the host activates the system of the configuration, once for each start of the daemon.

The profile is set before the activation, as `darwin-rebuild` does it: an activation starts nix-darwin's job `activate-system` again if `/etc` has changed, and this job takes `/etc` from the system of the profile.

This job also sets `/run/current-system`, while the activation still compares with it. By nix-darwin's source, an activation that changes `/etc` can therefore leave a launchd job of the previous system in place, and leave the Nix daemon with its previous settings until its next start. This applies to `darwin-rebuild` as well. It has not been observed: on the first Mac, no job of a previous system was left.

> `r[macos.restart]` A host with macOS MUST NOT restart the machine.

### Secrets

An activation replaces the secrets before it starts the daemons of the system. The daemon writes them again when it starts, as `/run` is emptied when the machine starts. The system depends on its encrypted secrets, so a secret that has changed leads to a switch. The switch does not restart the daemons that use the secret, which differs from NixOS.

### Failed jobs

> `r[macos.failed]` A host MUST publish `failed-unit` for each launchd daemon with the label prefix `org.nixos.` that does not run and whose last exit status is not 0, and remove it when this is no longer so.

This replaces `r[host.units]`. `failed-unit/<host>/<name>` has the label without the prefix, and its `reason` is the end of `/var/log/<name>.log`, to which the daemon has to write its messages. launchd starts a job with `KeepAlive` again after 10 s without a limit, so such a job can be published as failed and removed in turn.

### Login

launchd listens at `127.0.0.1:23522` and starts `sshd -i` for each connection. It accepts public keys only: that of the locket, and those that the configuration declares for a user. Remote Login can be off. If it is restricted to some users, the restriction applies.

A Unix socket is not possible. The `sshd` of macOS sets up an audit session with the address of its peer, and ends with `Could not create new audit session` if there is none.

### Backup

The launchd job `org.nixos.restic-backups-state` saves the directories of `services.locket.state` every hour, as RFC 0004 specifies it for NixOS. The program `restic-state` is the same. The differences are:

- launchd can't freeze a service. `r[backup.consistent]` does not hold: a file that is written during the backup can be saved in a state that it never had.
- A backup reads the files that macOS protects, such as those in `~/Documents`, only if the launcher has Full Disk Access. Without it, restic saves the other files and ends with an error. The job then deletes no old backups, and is published as failed.
- A Mac that sleeps is not saved. launchd starts the job once when it wakes, however many hours have passed.

### Sleep

A Mac that sleeps is absent: after 60 s, the log host removes `connected/<host>`. When it wakes, the daemon connects again and handles the current `configuration`.

## Security considerations

The secrets are on the disk, in a directory that only root can read. Without FileVault, who has the machine can start it and read them.

A Mac that runs a guest has its credential, and can read its disk in any case.

The login port has these limits:

- Every program on the Mac can connect to `sshd`, and reaches the part of it that runs before authentication. Without an accepted key it gets no further.
- `locket run` does not check the key of `sshd`, since the connection between the machines authenticates the host. A program that holds the port in place of launchd could answer as `sshd`, and read what is typed in the session. launchd holds the port from loading the job on, which it does at the start of the machine.
- If the port is occupied when launchd loads the job, logins fail or reach the other program. Whether launchd reports this is not verified.

A program with Full Disk Access gives it to what it starts. If the launcher is `/usr/bin/env`, the permission applies to every launchd job that begins with this program.

## Drawbacks

- A system that activates and breaks the connection is repaired at the Mac.
- The image of a guest is a part of the system of the Mac, and `locket deploy` stores it in the log if no public cache has it.

## Rationale and alternatives

**Why is the launcher an option?** macOS gives the permission to a program at a path, and identifies a program without a certificate by its hash. Both change with each release of Locket. A program that only starts another one, and remains when Locket is updated, keeps the permission. Such a program has about 15 lines, and is needed only on a Mac whose system has apps and whose owner does not want to give the permission to `/usr/bin/env`.

**Why no way back?** nix-darwin activates in place and has no test of a system. A return would be another activation, of the previous system, with the same risk.

**Why no guests in Locket?** Locket 5 made them with a program for this purpose. The modules of the hypervisor and the credential as a secret do the same.

## Unresolved questions

1. Which launcher is the default. `/usr/bin/env` needs no program of Locket, and is not tested with the permission (see above). A program that remains the parent has about 15 lines.

## Future possibilities

A deployment from a NixOS host could build the system of a Mac over `locket run`. Nix connects to `ssh-ng://<host>` with the program `ssh` of the `PATH`, and has no variable for another program. A program `ssh` that drops the options of Nix, prints the line `started` that Nix waits for, and calls `locket run <host> nix-daemon --stdio` would connect it to the store of the Mac.
