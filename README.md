# belmont

Run your NixOS machines, your Mac and your service accounts from one declared directory.

You describe the machines, what they run, who uses them, and your accounts at Cloudflare,
GitHub, Resend and Google Workspace in one directory. `belmont apply` makes them so: your
machines build what changed and switch themselves to it, and `belmont exec` reaches any NixOS
machine by name with no SSH port open.

## Install

belmont needs [Nix](https://nixos.org/download) with flakes enabled, run by a user Nix trusts
(`trusted-users`; on macOS the administrators are, as `@admin`).

```sh
nix run github:something-in-reality/belmont -- --help    # try it
nix profile add github:something-in-reality/belmont     # keep it on your PATH
```

The package installs completions for bash, fish and zsh.

## A first infrastructure directory

One Mac, `laptop`, and one NixOS virtual machine on it, `dev`: no second machine needed. Copy
this tree into an empty directory:

```
clusters/home/cluster.toml
modules/shell/default.nix
modules/shell/home/.zshrc
users/alice/default.nix
```

`clusters/home/cluster.toml` declares the cluster `home`: its pinned inputs, which NixOS host
holds each role, and its hosts.

```toml
[cluster]
nixpkgs    = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin = "github:nix-darwin/nix-darwin"
belmont    = "github:something-in-reality/belmont"

[roles]
log     = "dev"
object  = ["dev"]
builder = ["dev"]

[hosts.laptop]
system  = "aarch64-darwin"
modules = ["shell"]
users   = ["alice"]

[hosts.dev]
hypervisor = "laptop"
memory     = "8GiB"
disk       = "64GiB"
modules    = ["shell"]
users      = ["alice"]
```

`modules/shell/default.nix` is a module, with a NixOS part, a nix-darwin part, or both. Each file
in `modules/shell/home/` is placed in the home of each user of each host that lists the module.

```nix
{
  nixos.programs.zsh.enable = true;
  darwin.programs.zsh.enable = true;
}
```

`users/alice/default.nix` is the user `alice`, on every host that lists her. `alice` is your user
on the Mac, and the Mac runs its guests as its primary user, which you set here:

```nix
{ darwin.system.primaryUser = "alice"; }
```

belmont configures the Mac as `laptop` when its host name is `laptop`. Name it so, or answer yes
when `apply` asks:

```sh
sudo scutil --set LocalHostName laptop
```

## Plan and apply

Create the root seed first: every key of the cluster derives from it. Then
[back it up](#back-up-the-root-seed).

```sh
belmont seed new
belmont plan
```

`plan` changes nothing. It prints what `apply` would change, and each question `apply` would ask:

```
machines  home · log host `dev` did not answer within 30s, so every host is new
  + dev     26.11.20261129.e713fda (4r28akpk), new guest
  + laptop  26.11.e713fda (9f1a0c2d)

  +2

  ? this Mac's host name is `studio`; configure it as host `laptop`
```

It writes `flake.nix`, `flake.lock` and `cluster.lock` beside `cluster.toml`, and says so; keep
them with the rest of the directory.

```sh
belmont apply
```

`apply` prints the same plan, asks its questions, then makes the changes. sudo asks for your
password to switch the Mac, as `darwin-rebuild switch` does. The first run then builds `dev`'s
disk, on a temporary Linux virtual machine when Nix on the Mac builds no Linux, boots `dev`, and
follows it until it runs its system:

```
  ✓ laptop
  … dev     switching
  ✓ dev
✓ 2 hosts running
```

Every later change is an edit, `belmont plan`, and `belmont apply`. `belmont status` shows what
each host is running, and since when. `belmont update nixpkgs` locks nixpkgs again,
and the next `plan` shows what that changes.

A NixOS host on a machine of its own states its `system`, as `system = "x86_64-linux"`, instead
of a `hypervisor`, and needs that machine's drivers: put the `boot.initrd` and `hardware` lines
of `nixos-generate-config --show-hardware-config`, less its `fileSystems` and `swapDevices`
(belmont owns the disk's layout), in `hosts/nixos/<host>/hardware.nix` as `{ nixos = { ... }; }`.
`belmont build <host>` then writes `<host>.raw`, the image the machine boots, holding its
credential. Write it to the machine's disk with `dd if=<host>.raw of=/dev/<disk> bs=4M
conv=fsync`, and boot it.

## Reach a host

```sh
belmont exec dev                                  # a login shell, as you
belmont exec root@dev -- journalctl -u belmont    # one command, as root
```

`belmont exec` is OpenSSH over [iroh](https://iroh.computer). Plain `ssh`, `scp` and `rsync`
reach the same hosts once `~/.ssh/config` holds `Include ~/.ssh/belmont/*/config`.

## Keep a secret

```sh
belmont secret users/alice/home/.netrc.secret < netrc
```

`belmont secret` seals standard input under the root seed into the directory, where it is safe
to commit. The next `apply` places it at `~/.netrc` for `alice` on each of her hosts.

## Manage a service account

Accounts live in `services/`, beside `clusters/`. A GitHub organisation `acme`, its token, and
one repository:

```sh
belmont secret services/github/token.secret < token
```

```
services/github/token.secret       the provider's token
services/github/acme/default.toml  the account's own settings, here empty
services/github/acme/website.toml  the repository `website`
```

```toml
# services/github/acme/website.toml
description = "The website"
visibility  = "public"
has_wiki    = false
```

`plan` and `apply` read what the account holds and print, under each account's heading, what is
new, what changes, field by field, and what the account holds that is not declared:

```
github · acme
  + repository website  description The website · has_wiki false · visibility public

  +1 =4
```

## Back up the root seed

The root seed, at `~/.config/belmont/seed` by default, derives every key: each host's identity,
every sealed secret, and your access to both. It is the one thing belmont cannot regenerate. Lose
it, and every host must be built again from nothing and every secret sealed again. Copy it
somewhere safe and offline as soon as you create it, and pass it with `--seed` on any other
machine you run belmont from.

## Reference

```
Run your NixOS machines, your Mac and your service accounts from one declared directory

Usage: belmont [OPTIONS] <COMMAND>

Commands:
  plan    Show what apply would change
  apply   Apply the directory to your machines and services
  update  Update locked inputs
  status  Show what each host is running
  exec    Run a command or a shell on a host
  read    Print records from the log
  build   Build a host's image
  secret  Seal a secret
  seed    Create the root seed
  help    Print this message or the help of the given subcommand(s)

Options:
  -C, --directory <DIR>  Run as if started in DIR
      --cluster <NAME>   The cluster, when the directory declares several
      --seed <PATH>      The root seed [default: $XDG_CONFIG_HOME/belmont/seed] [env: BELMONT_SEED=]
  -h, --help             Print help
  -V, --version          Print version
```

`belmont <command> --help` says more of each. belmont works in the infrastructure directory: the
nearest of the current directory, or `-C`'s, and its parents that holds `clusters/` or
`services/`, as git finds its root. With several clusters, belmont asks which at a terminal.

`plan` and `apply` print the machines, then each service account, on standard output: a
heading, one line per host or resource, and a count. Each line starts with a mark: `+` new, `~`
change, `-` removal, `?` undeclared or asked, `=` unchanged, `✓` done, `✗` failed with the
error, `·` left as it is with why, and `…` in progress, as a host building or switching. `apply`
ends with one line of what it did. On a terminal, a long name or value is cut with `…` and a time
prints relative to now; to a pipe, every value prints in full. Progress and questions go to
standard error. `apply` exits non-zero when a section, a build or a switch failed; an interrupt
stops following, and the hosts continue.

### The infrastructure directory

```
clusters/<cluster>/cluster.toml  a cluster: its inputs, roles and hosts
hosts/default/                   every host
hosts/<class>/*.nix              every host of the class, `darwin` or `nixos`
hosts/<class>/<host>/            that host alone
modules/<module>/                a module, on each host that lists it in `modules`
users/<user>/                    a user, on each host that lists them in `users`
.../home/                        files placed in the home of each of the host's users
*.secret                         a file sealed by `belmont secret`
services/<provider>/             a provider's accounts
```

- A host's `system` is its platform as Nix spells it, and decides whether NixOS or nix-darwin
  builds it. A host that names a `hypervisor`, with `memory` and `disk`, is a NixOS guest of that
  Mac, on its architecture. Its `shares` are folders of the Mac's primary user's home, mounted at
  the same place in the guest, whose `users` then list that user.
- Roles name NixOS hosts: `log` one, `object` and `builder` a list. A builder builds the hosts of
  its platform.
- Each `.nix` file is `{ inputs?; nixos?; darwin?; }`. `inputs.alt = "github:owner/alt";` adds a
  flake input the file's modules receive as `inputs.alt`. A directory whose only `.nix` file is
  `default.nix` is one module, with its other files beside it; any other directory is a set of
  modules.
- belmont reads the directory less what its `.gitignore` files exclude. `cluster.lock` records
  the cluster's identity, the log's host, the relay and each host's `system.stateVersion`; the
  log's host and the relay stay as the first lock records them.
- A cluster that runs its own iroh relay names it with `relay = "https://relay.example.org"`
  under `[cluster]`; n0's public relays serve every other cluster.

### Services

```
services/<provider>/token.secret            the provider's token
services/<provider>/<account>/default.toml  the account's own settings
services/<provider>/<account>/<name>.toml   one resource of the account
```

The providers are `cloudflare` (zones), `github` (users and organisations), `resend` (domains)
and `google-workspace` (domains: `default.toml` names the administrator, and the other files are
users and groups). belmont stores nothing of them: each run reads what each account holds. It
creates and changes what is declared. It asks by name, at a terminal, before it removes,
replaces or makes a change that destroys or discloses something; without a terminal it leaves
that resource as it is. A repository is archived, never deleted; deleting a Workspace user
deletes its mailbox, and the question says so. The services need only the root seed and
`services/`, so they work with no cluster declared.

## Status

Pre-1.0: the declaration and the command line still change. The design, its terms and what is
tested are in [ARCHITECTURE.md](ARCHITECTURE.md).

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
