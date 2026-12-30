# Locket

Locket manages a few machines with NixOS or nix-darwin, and small web apps on them, from one flake. `locket deploy` builds
everything on your machine. Each host then switches itself, and one with NixOS returns to its previous system if the new one
does not start.

**Status: 0.7.** Disk images other than that for Google Cloud, and servers without UEFI are missing.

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

From then on: edit, commit, `locket deploy`. `locket diff` prints what would change.

## Another host
1. On the new machine, print its hardware: `nixos-generate-config --show-hardware-config`. Write it to
   `modules/<host>/hardware.nix`, beside a `default.nix` like that of the first host.
2. Declare it in `flake.nix`: `hosts.<host> = { platform = "x86_64-linux"; users = [ "alice" ]; modules = [ "base" "<host>" ]; };`
3. If it is the one that is always on, name it in `log.hosts` before the first deployment.
4. Commit, and give it its credential and its first system:

```console
$ locket key <host> | ssh root@<host> 'install -D -m 600 /dev/stdin /boot/loader/credentials/locket-host.cred'
$ nixos-rebuild switch --install-bootloader --flake .#<host> --target-host root@<host>
$ locket deploy
```

The credential is secret. `locket run <host>` opens a shell there, without an open port.

On a Mac, this command is in place of the steps 1 and 4. It asks for the output of `locket key <host>`:

```console
$ bash -c "$(curl -fsSL https://raw.githubusercontent.com/something-in-reality/locket/main/nix/install.sh)"
```

## Secrets
- `locket secret seal modules/mail/relay.secret` asks for a secret and encrypts it. The hosts with the module `mail` have it
  at `/run/secrets/mail/relay`. Give it to a service with `serviceConfig.LoadCredential = "relay:/run/secrets/mail/relay";`.
- `services.locket.secrets."mail/admin".generated = 1;` in the module makes a password at `/run/secrets/mail/admin`. Another
  number makes another one.
- `users/alice/github.secret` is at `/run/secrets/alice/github`, and only `alice` can read it.
- `locket secret read modules/mail/admin.secret` prints a secret.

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
- **A host:** install NixOS, and add it again like another host. Its keys are the same.
- **The storage of the log:** put the copy in its place, and restart `locket` on the log host. Without a copy, the state of all
  apps is lost. The hosts keep running. Restart `locket` on each before the next deployment, since they expect a higher
  number than its first one.
- **The root key was stolen:** its holder controls every host. Make a new locket with a new key.

## More
[`rfcs/0001-core.md`](rfcs/0001-core.md) describes how it works, [`example/`](example/) is a complete configuration, and
`locket --help` lists the commands.
