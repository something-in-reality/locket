# Locket

Locket manages a few machines with NixOS or nix-darwin, and small web apps on them, from one flake. `locket deploy` builds
everything on your machine. Each host then switches itself, and one with NixOS returns to its previous system if the new one
does not start.

**Status: 0.14.** Servers without UEFI are missing, and those whose network card needs firmware.

## You need
- NixOS on each host, started by UEFI, or [macOS](rfcs/0005-macos.md)
- one host that is always on: it stores the *log*, which is the state of all hosts and apps
- for public websites: a domain, and a host that others reach at the ports 80 and 443

## The first host
Begin on the machine from which you will deploy. It needs the features `nix-command` and `flakes` of Nix.

```console
$ nix run github:something-in-reality/locket -- new home
$ cd home
```

This writes a flake with this machine as its only host, and your root key into `~/.config/locket/root.key`. **Write its 24
words down.** Every other key is derived from them, and nobody can restore them.

1. Move the settings of `/etc/nixos/configuration.nix` into `modules/<host>/default.nix`, without the boot loader,
   `networking.hostName` and `imports`. If you log in with `ssh`, set `services.openssh.ports = [ 22 ]`.
2. Check `system.stateVersion` in the same file: it has to be the one that the machine had.
3. Commit, and run the two commands that `locket new` has printed. They replace the system and the boot loader of this
   machine. `sudo nixos-rebuild switch --rollback --install-bootloader` returns to those before.

From then on: edit, commit, `locket deploy`. `locket diff` prints what would change, and which hosts restart.

## Updates
`locket update` replaces the revisions of all inputs in `flake.lock`, and `locket update nixpkgs` those of one, such as
`locket`. `locket diff` and `locket deploy` start the program of the release that `flake.lock` names, and every host has it
after the deployment.

## Another host
1. Declare it in `flake.nix`: `hosts.<host> = { platform = "x86_64-linux"; users = [ "alice" ]; modules = [ "base" "<host>" ]; };`
2. Write `modules/<host>/default.nix`, with what its hardware needs and the disk of the image:

```nix
{ inputs, ... }:
{
  imports = [ inputs.locket.nixosModules.disk ];
  boot.loader.systemd-boot.enable = true;
  boot.initrd.availableKernelModules = [ "nvme" "virtio_blk" "virtio_pci" ];
  system.stateVersion = "27.05";
}
```

3. If it is the one that is always on, name it in `log.hosts` before the first deployment.
4. Commit, and run `locket deploy`.
5. Write the image of its platform to its disk, and its credential to the partition `esp`:

```console
$ nix build github:something-in-reality/locket#packages.x86_64-linux.image
$ zstd -d < result/locket.raw.zst | sudo dd of=/dev/<disk> bs=4M conv=fsync
$ sudo mount /dev/disk/by-partlabel/esp /mnt && sudo mkdir -p /mnt/loader/credentials
$ locket key <host> | sudo tee /mnt/loader/credentials/locket-host.cred > /dev/null && sudo umount /mnt
```

The machine that starts from this disk switches to its system. A host that already has NixOS keeps its disk: write its
`nixos-generate-config --show-hardware-config` to `modules/<host>/hardware.nix` in place of the import, copy the credential to
`/boot/loader/credentials/locket-host.cred`, and run `nixos-rebuild switch --install-bootloader --flake .#<host> --target-host root@<host>`.

A guest needs no step 5 on a NixOS host that declares `services.locket.guests.<host> = { memory = 4; disk = 40; };`, in GiB. A
Mac with the app Hypervisor declares the same, and step 5 makes the file `~/.hypervisor/<host>/disk.raw`, by the commands in
[`rfcs/0004-state.md`](rfcs/0004-state.md).

The credential is secret. `locket run <host>` opens a shell there, without an open port.

On a Mac, this command is in place of the steps 1 and 4. It asks for the output of `locket key <host>`:

```console
$ bash -c "$(curl -fsSL https://raw.githubusercontent.com/something-in-reality/locket/main/nix/install.sh)"
```

## State
On the disk of the image, only declared directories survive a restart: the `StateDirectory` of each service, and
`services.locket.state = [ "/srv/photos" "~/notes" ];`. They are in an encrypted backup every hour, and a new disk is restored
from it. [`rfcs/0004-state.md`](rfcs/0004-state.md) describes this, and how to restore a single directory.

## Secrets
- `locket secret seal modules/mail/relay.secret` asks for a secret and encrypts it. The hosts with the module `mail` have it
  at `/run/secrets/mail/relay`. Give it to a service with `serviceConfig.LoadCredential = "relay:/run/secrets/mail/relay";`.
- `services.locket.secrets."mail/admin".generated = 1;` in the module makes a password at `/run/secrets/mail/admin`. Another
  number makes another one.
- `users/alice/github.secret` is at `/run/secrets/alice/github`, and only `alice` can read it.
- `locket secret read modules/mail/admin.secret` prints a secret.

## Accounts
Settings at Cloudflare, GitHub and Google Cloud are declared in `accounts/cloudflare`, `accounts/github` and
`accounts/google-cloud`, each in a `default.nix` with the names and values of the vendor:

```nix
# accounts/github/default.nix
{ repositories."alice/notes".description = "Notes"; }
```

1. Declare the zone, the repository or the project in the file of the vendor, and run `git add` for it.
2. Seal a token of the vendor beside it: `locket secret seal accounts/github/token.secret`. `locket diff` prints each change that
   `locket deploy` would make there.
3. A line with `!` exists and is not declared. Add it to the configuration, or delete it: `locket deploy --delete repository/alice/old`.
   For a record, the name has its type and value too, as in the line.

Only what is declared is changed. Once everything in a zone is declared, Locket manages the zone completely: it then deletes
the records and rules that are added by hand. [`rfcs/0002-providers.md`](rfcs/0002-providers.md) has the details, and how to
declare a machine at Google Cloud.

## Apps
`locket app new visits` makes an app that handles one type of event, and prints the lines for `flake.nix`. An app is a
WebAssembly component. It keeps its state in the log, and has no files. `example/` has six:

- `connections` counts how often each host has connected.
- `alerts` sends an email when a host has returned to its previous system.
- `clock` publishes an event when a time has come.
- `comments` answers web requests.
- `forecast` shows a chart whose assumption the reader changes, on a host or [in the browser](rfcs/0006-browser.md).
- `simulation` publishes a step of a model after each wait, and shows it in the same way.

## Keep, and what to do when something is lost
Keep the 24 words and this repository. `log.mirrors = [ "<host>" ]` in `flake.nix` keeps a copy of the storage of the log on a
host, in `/var/lib/locket/mirror/storage`.

- **Your machine:** clone the repository, and write the words to `~/.config/locket/root.key`.
- **A host:** write the image and its credential to a new disk. Its keys are the same, and it restores its state.
- **The storage of the log:** put the copy in its place, and restart `locket` on the log host. Without a copy, the state of all
  apps is lost. The hosts keep running. Restart `locket` on each before the next deployment, since they expect a higher
  number than its first one.
- **The root key was stolen:** its holder controls every host. Make a new locket with a new key.

## How it is built
```text
          flake.nix ── locket deploy ──> the log ──> locket host, on each host
                            │          (a bucket)      ├─ performs the steps of its system
                            └─> providers              ├─ runs the apps
                                (the vendors)          └─ answers web requests
```

`locket deploy` evaluates and builds the configuration, signs it and appends it to the log. The log is the only state: one host
writes it to the storage, and the others read it from this host. Apps, the providers and the decisions about a host's system are
WebAssembly components. They receive events and publish events, and the host or `locket` performs what these ask for.

| Crate | Contents | Uses |
|---|---|---|
| `protocol` | the decisions, as functions without effects, which the [proofs](proofs/README.md) are about | |
| `core` | events, the interface of the log, the configuration | `protocol` |
| `log` | the log in a bucket, a directory or memory | `core`, `protocol` |
| `net` | the connections between the hosts, by [iroh](https://www.iroh.computer) | `core` |
| `runtime` | runs components, by [wasmtime](https://wasmtime.dev) | `core`, `protocol` |
| `web` | addresses, certificates and requests | `core`, `net` |
| `switch` | the component that decides the steps of a host | `protocol` |
| `provider`, and one crate for each vendor | the components for the accounts | |
| `locket` | the command, and the daemon | the others, and the components |

`nix/` has the modules for NixOS and nix-darwin, and `wit/` the interfaces of the components.

## More
[`rfcs/0001-core.md`](rfcs/0001-core.md) describes how it works, [`example/`](example/) is a complete configuration, and
`locket --help` lists the commands.
