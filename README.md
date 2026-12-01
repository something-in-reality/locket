# belmont

Run your NixOS machines, your Mac and your service accounts from one declared directory.

You describe the machines, what they run, who uses them, and your accounts at Cloudflare,
GitHub, Resend and Google Workspace in one directory. `belmont apply` makes them so: your
machines build what changed and switch themselves to it, and `belmont exec` reaches any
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
password to switch the Mac the first time, as `darwin-rebuild switch` does; the Mac's system then
lets you switch it without one. The first run then builds `dev`'s
disk, on a temporary Linux virtual machine when Nix on the Mac builds no Linux, boots `dev`, and
follows it until it runs its system:

```
  ✓ laptop  output in ~/Library/Caches/belmont/dev/switch.log
  ✓ dev
✓ 2 hosts running
```

On a terminal each host is a live line while it works: its phase, `building`, `activating` or
`switching`, what it is doing now, and the time since it started.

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
belmont exec laptop -- belmont -C /Users/alice/infrastructure apply   # change the Mac from dev
```

A Mac serves exec as its primary user alone. The last line has the Mac evaluate, build and
switch its own system, with no terminal and no password.

`belmont exec` is OpenSSH over [iroh](https://iroh.computer). Plain `ssh`, `scp` and `rsync`
reach the same hosts once `~/.ssh/config` holds `Include ~/.ssh/belmont/*/config`. `exec`,
`status` and `read` run from any directory of a machine of the cluster, your Mac or a host: each
machine's system holds `/etc/belmont/cluster.toml`, the cluster's name, id, log host and relay,
and the root seed derives the rest. In an infrastructure directory, they read its cluster.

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

  1 resource new · 4 resources unchanged
```

A section with nothing to change is one line, `services  4 unchanged`.

`apply` reads each account again before it changes anything, and leaves a resource that
changed since the plan, saying so.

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

plan, apply, update, build and secret declare: they read the infrastructure directory, the nearest
of the current directory, or -C's, and its parents that holds clusters/ or services/.
status, exec and read reach: they read the cluster from the infrastructure directory or, outside
one, from /etc/belmont/cluster.toml, which every machine of a cluster holds.
```

`belmont <command> --help` says more of each. The infrastructure directory is found as git finds
its root. With several clusters, belmont asks which at a terminal; `--cluster` names one. Outside
an infrastructure directory, `status`, `exec` and `read` reach the cluster this machine belongs
to, and with neither belmont says so: `infrastructure directory not found, and this machine
belongs to no cluster`. `seed new` writes the root seed wherever it runs.

`plan` and `apply` print the machines, then each service account, on standard output: a
heading, one line per host or resource, and the totals in words. A host's line says what changes
from the system it runs (an input moved, a module, managed file, user or guest setting) with the
system's short hash. Each line starts with a mark: `+` new, `~`
change, `-` removal, `?` undeclared or asked, `=` unchanged, `✓` done, `✗` failed with the
error, `·` left as it is with why, and `…` in progress, as a host building or switching. `apply`
ends with one line of what it did. On a terminal, a long name or value is cut with `…`, a time
prints relative to now, and work in progress redraws in place; to a pipe, every value prints in
full and each phase prints one line. The Mac's activation output goes to
`~/Library/Caches/belmont/<cluster>/switch.log`, printed when it fails. Questions go to standard
error. `apply` exits non-zero when a section, a build or a switch failed; an interrupt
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
users and groups; a group lists its `members`, `owners` and `managers`). belmont stores nothing
of them: each run reads what each account holds, and `apply` reads it again before it changes
anything, making only a change still as shown. It creates and changes what is declared. It asks
by name, at a terminal, before it removes, replaces or makes a change that destroys, discloses or
grants something (a GitHub member made `admin`, a group member made manager or owner); a "no", or
no terminal, leaves that resource as it is held. A repository is archived and a Workspace user
suspended, never deleted; a suspended user keeps its mailbox and files, and the question says
so. An archived repository is frozen: only `archived` is compared. A declared field a provider
does not return is noted and never set. A provider's rate limits are waited out as it asks. The plan notes what a
provider says of an account or a resource (a Resend record not yet verified), and a resource
whose own read fails is failed while the rest of its account is planned. The services need only
the root seed and `services/`, so they work with no cluster declared.

A Cloudflare account's R2 buckets are declared in `services/cloudflare/<account-id>/`, beside
the zones, named by the account's 32-digit id: an empty `default.toml` and one `<bucket>.toml`
per bucket, with `jurisdiction` (`default`, `eu`, `us`, `fedramp`, `fedramp-high`; default
`default`), `location` (`apac`, `eeur`, `enam`, `weur`, `wnam`, `oc`) and `storage_class`
(`Standard` or `InfrequentAccess`; default `Standard`). The token then also needs Workers R2
Storage Write. A bucket's jurisdiction and location are set when it is created: a declared
change of either fails, and the bucket is never replaced. An undeclared bucket is deleted only
when agreed to by name, and Cloudflare deletes only an empty one; belmont never touches the
objects in a bucket, and the S3 endpoint and access keys for them are made in Cloudflare's
dashboard.

## Direction

belmont runs one person's machines from a directory of text files. This section records where
it is going, and how to tell when each stage is done.

### The idea

A system is a function of what you keep. You keep four things:

- **The seed**: one secret file. Every key belmont uses is computed from it.
- **The directory**: text files in git that declare the machines, what runs on them, and who
  has an account.
- **The lock files**: the versions of nixpkgs and belmont the directory was built against.
- **Your data**: the files and records only you or the world can supply. Today it lives on
  disk beside belmont; stage 2 brings it into the cluster.

Keys, systems, builds and running state are derived from those four, so each can be erased and
rebuilt, on the same hardware or other hardware.

### The loop

Every stage uses the same five steps.

1. **Declare**: edit the directory.
2. **Plan**: `belmont plan` shows the difference and the questions it will ask.
3. **Apply**: `belmont apply` publishes the declaration.
4. **Converge**: each host fetches what was published and switches itself; a system that fails
   to come up is switched back.
5. **Observe**: `belmont status` shows what each host runs.

### Principles

- **Configuration lives in the directory**, so a machine's setup is read from a file.
- **A change is shown before it is made**, and a change that destroys or discloses is asked by
  name.
- **Hosts are addressed by key and data by hash**, so both keep working when they move.
- **Each task has a single command.**
- **belmont owns the model and borrows the mechanisms**: Nix builds, OpenSSH connects, iroh
  carries, wasmtime runs.
- **Each stage is complete without the next.**

### People and clusters

A cluster is the hosts that share one log, declared under `clusters/<name>`. An owner holds a
seed. A user is an account the owner declares on hosts. A second person is a user in the
directory, or an owner with their own seed whose key the cluster admits. Both reuse what
exists.

### Stages

Each stage applies the idea to one more kind of thing, and its checkpoints say when it is done.

**1. Machines (current).** A machine is a function of the seed, the directory and the lock
files. Provides hosts, modules, users, secrets, `exec`, and accounts at providers.

- [ ] A week of daily use in which every fix is an edit to the directory.
- [ ] Any machine erased and rebuilt with one command, the seed restored from its backup.
- [ ] A second host away from the Mac, and the multi-host test passing in CI.

**2. Data.** The cluster holds your data as records on the log and objects in the store, so it
follows you across machines as configuration does. Provides topics declared in the directory,
the object store for files, and adapters: the processes that carry the outside world in and
out.

- [ ] An adapter writes records on one host and another host reads them.
- [ ] A restore onto empty machines from the four kept things returns the data.

**3. Apps.** A program is a pure function from records to records, run by wasmtime. Provides
components, wiring that is also permission, and results named by what computed them.

- [ ] A pipeline replays to the same output.
- [ ] A changed pipeline recomputes while the old output stays readable.
- [ ] A native GPU step and a display join a pipeline through the same interface.

### Design notes for stages 2 and 3

Settled on 1 December 2026, before any of it is built.

- **Records and objects.** A record is immutable and sits on a topic of the log. An object is
  immutable bytes named by hash. Source records come from adapters and are kept; derived
  records come from apps and can be recomputed.
- **One order.** A cluster has one log, ordered by arrival at the log's host; a topic is a
  filter over it.
- **An app is a fold**: `step(state, record) -> (state, records)`. A transform of single
  records is the fold with empty state. State is derived from the log, and a snapshot is a
  cache of it.
- **An app receives and returns.** A component exports its function and imports objects by
  hash and the functions it is composed with. Apps talk to each other through the log;
  composition inside an app is direct.
- **Wiring is permission.** Declaring an app's input topics grants them, and `plan`
  type-checks the graph.
- **A new function is a new topic.** A derived topic is named by the component that computes
  it, and its friendly name is an alias. A changed program recomputes, and the old output
  stays until dropped.
- **Provenance.** Each derived record names its component and input position, which locates a
  runner's progress, deduplicates output and supports checking by replay. Proofs come later,
  as ordinary apps.
- **Record versions.** A topic's wire type is an append-only enum of versions, and the current
  type converts from it with `TryFrom`. A reader that meets a newer version waits for its own
  upgrade.
- **Adapters at every edge.** Clocks, requests, screens, provider APIs and native or GPU
  processes are adapters behind the same record interface, and their output is kept as source
  records.
- **Runners hold no state.** A host with the role runs apps, and where an app is up to is read
  from its own output.

## Status

Pre-1.0: the declaration and the command line still change. The design, its terms and what is
tested are in [ARCHITECTURE.md](ARCHITECTURE.md).

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
