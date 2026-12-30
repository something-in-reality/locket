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

One command makes a Mac a host, whether it has Nix or not. A user who can use `sudo` runs it at the Mac:

```sh
bash -c "$(curl -fsSL https://raw.githubusercontent.com/something-in-reality/locket/main/nix/install.sh)"
```

It asks for the output of `locket key laptop`, and for one permission: macOS protects some files from every program, also from root, and only its user can give a program access to them, in System Settings > Privacy & Security > Full Disk Access.

| Program | Needed for |
|---|---|
| `Locket`, whose path the command prints | switching to a system that installs apps, and the backup of protected files |
| `/usr/sbin/sshd`, if wanted | files such as `~/Documents` in a login |

The Mac then connects and switches to its system, which `locket deploy` publishes before or after. From then on, `locket deploy` and `locket run laptop` work as for every other host, and neither a new release of Locket nor a new system needs the permission again. The system of a Mac is built on a Mac: on the one from which the user deploys, or on a connected host (RFC 0002).

Secrets are declared as on NixOS (RFC 0001). A daemon that needs a secret runs while the file exists:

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

### First system

`install.sh` performs these steps:

1. It writes the credential.
2. It installs Nix with the [installer of the Nix project](https://nixos.org/download/) if there is no `nix`.
3. It builds the launcher, and waits until the user has given it the permission.
4. It builds the package `first-system` of Locket, sets the profile, and activates it.

`first-system` is a system of nix-darwin that has only the module of Locket. It is the same for every Mac, and has the part that an image has for a NixOS host. Its daemon connects with the credential and performs the steps of every other switch, so a Mac that was set up is in the state of one that has always been a host.

### Launcher

The launchd jobs that activate a system and that save the state start with the launcher, `<store path>/bin/Locket`. It runs its arguments as a child process and remains its parent, so macOS applies its permission to the child.

macOS identifies a program without a certificate by its path and the hash of its code. The launcher is therefore a derivation of its own: one source file, which `rustc` compiles without Cargo, and an input of the flake that pins the revision of nixpkgs. Neither the sources of Locket nor its nixpkgs are an input of the derivation.

> `r[macos.launcher]` The store path of the launcher MUST be the same in every release of Locket.

A test compares the path with a constant. A comment in the source file is a part of it as well.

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

The outcomes are therefore `switched` and `failed`, and `r[host.connected]` does not apply.

The definition of the job is the same in every system, so an activation does not end it, while the job of the daemon is replaced if it has changed. A start of the daemon continues with what it finds.

> `r[macos.complete]` A host MUST NOT publish `switched` for a system whose last activation has not succeeded.

At a start, nix-darwin sets `/run/current-system` to the system of the profile and activates `/etc` alone. After an activation that has failed or was interrupted, a restart would otherwise make the system the running one. The job therefore creates the file `/var/lib/locket/activating` before the activation, and removes it after a success. As long as it exists, the host activates the system of the configuration, once for each start of the daemon.

The profile is set before the activation, as `darwin-rebuild` does it: an activation starts nix-darwin's job `activate-system` again if `/etc` has changed, and this job takes `/etc` from the system of the profile.

This job also sets `/run/current-system`, while the activation still compares with it. By nix-darwin's source, an activation that changes `/etc` can therefore leave a launchd job of the previous system in place, and leave the Nix daemon with its previous settings until its next start. This applies to `darwin-rebuild` as well. It has not been observed: on the first Mac, no job of a previous system was left.

> `r[macos.restart]` A host with macOS MUST NOT restart the machine.

### Secrets

`locket host secrets` writes the secrets of a system, as on NixOS (RFC 0001). An activation runs it after the users of the system exist and before its daemons start. The daemon runs it when it starts, as `/run` is emptied when the machine starts.

The user can activate a system with `darwin-rebuild` before the host has its secrets. This activation succeeds without them.

> `r[macos.secrets]` A host MUST activate the system of the configuration again if the secrets of this system are not in `/run/secrets`, and MUST NOT publish `switched` before they are.

The secrets arrive with the step `copy`, so the host has them before it activates a system itself. The switch does not restart the daemons that use a secret that has changed, which differs from NixOS.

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

The secrets are on the disk, in files that only root and their owners can read. Without FileVault, who has the machine can start it and read them.

A Mac that runs a guest has its credential, and can read its disk in any case.

The login port has these limits:

- Every program on the Mac can connect to `sshd`, and reaches the part of it that runs before authentication. Without an accepted key it gets no further.
- `locket run` does not check the key of `sshd`, since the connection between the machines authenticates the host. A program that holds the port in place of launchd could answer as `sshd`, and read what is typed in the session. launchd holds the port from loading the job on, which it does at the start of the machine.
- If the port is occupied when launchd loads the job, logins fail or reach the other program. Whether launchd reports this is not verified.

A program with Full Disk Access gives it to what it starts. Every launchd job that starts with the launcher has it, also one of a user.

## Drawbacks

- `launcher-nixpkgs` is a second revision of nixpkgs, which a Mac downloads once.
- The user has to give Full Disk Access by hand.
- No public cache has Locket, so `install.sh` compiles it.
- A system that activates and breaks the connection is repaired at the Mac.
- The image of a guest is a part of the system of the Mac, and `locket deploy` stores it in the log if no public cache has it.

## Rationale and alternatives

**Why a launcher?** macOS gives the permission to a program at a path. The program of the daemon and nix-darwin's `activate` are others in each release or system, so each would need the permission again. `/usr/bin/env` becomes the program that it starts, and the permission would apply to everything that uses it. A certificate of a developer would let a program change and keep the permission, and has to be bought and renewed.

**Why is the output of the launcher not fixed by its hash?** The path would then not depend on the compiler, but a build with another compiler would fail.

**Why no way back?** nix-darwin activates in place and has no test of a system. A return would be another activation, of the previous system, with the same risk.

**Why no guests in Locket?** Locket 5 made them with a program for this purpose. The modules of the hypervisor and the credential as a secret do the same.

## Unresolved questions

None.

## Future possibilities

None.
