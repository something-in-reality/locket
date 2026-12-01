# belmont

belmont runs a cluster of NixOS hosts from one directory, and the nix-darwin system of the Mac
you run it from. You declare the hosts and run `belmont apply`, which prints which hosts change,
publishes, and reports as a builder in the cluster builds each changed system and each host pulls
its own and switches to it; on the Mac it activates the Mac's own system. Each NixOS host runs
the same program, `belmont`, as its process, `belmont daemon`. You reach any NixOS host by name
over [iroh](https://iroh.computer). The design is
[ARCHITECTURE.md](ARCHITECTURE.md).

## What it does

- **Declare** each host in one directory: its roles, its NixOS or nix-darwin modules and the
  flake inputs they read, users and files, and the Mac a guest runs on.
- **One root seed** derives every key; a new NixOS machine boots an image carrying its own
  credential. A Mac is a workstation: it holds no role and runs no belmont process.
- **Secrets** are sealed in the directory under the root seed and rekeyed for each host that
  reads them as it is evaluated. A NixOS host opens its own into a tmpfs; on a Mac, `belmont
  apply` writes its user's into place, mode 0600.
- **Deploy by pull**: a builder builds what changed; a host switches, or switches back and
  records why.
- **Observe** a change as `belmont apply` reports it, each host's declared and running system
  with `belmont status`, and the log with `belmont read`.
- **Reach any NixOS host** by name with `belmont exec`: OpenSSH over iroh, as a user or as root, with
  no sshd listening on any port. Plain `ssh` reaches the same hosts with
  `Include ~/.ssh/belmont/*/config` in `~/.ssh/config`.

## A first cluster

The cluster of [The declaration](#the-declaration), cut to two hosts: `laptop`, a Mac, and
`dev`, a NixOS guest of `laptop` that holds the log and the object store and builds Linux.
belmont needs nix with flakes and its daemon, run by a user nix trusts (`trusted-users`; macOS
administrators are, as `@admin`). On the Mac, as an administrator, in a directory holding the
declaration and the directories its hosts import (`tests/cluster/infrastructure` is a complete one of
NixOS hosts):

```sh
nix shell path:<belmont checkout>   # belmont, which the cluster's flake names as its belmont
belmont plan                        # what apply would change
belmont apply                       # from nothing to the cluster running
belmont status                      # each host: declared, progress, running
belmont exec dev                    # a shell on the guest, over iroh
```

The first `apply` takes each step whose result is absent, and a later one takes none. It prints
the whole plan first, then asks every question, and only then changes the machine, so a declined
question has changed nothing. `plan` prints the same plan and each question `apply` would ask,
changes no host or account, and names the files it wrote beside `cluster.toml` (`flake.nix`,
`flake.lock`, `cluster.lock`), as `nix build` writes a lock:

- **The seed.** With no seed at its path and no `cluster.lock`, `apply` creates the root seed
  there and says so; `plan` creates none and names `belmont seed new`. With a `cluster.lock` and
  no seed it refuses: the cluster is under another seed.
- **The plan.** It writes `flake.nix` and `flake.lock` beside `cluster.toml`, the cluster's
  inputs as nix locks them, and `cluster.lock`: the cluster's id, the log's host, the relay, and
  each host's state version.
  A Mac is the darwin host its host name names. The plan holds a line for each host, dev as
  `new`, a guest this Mac creates, and the Mac's own line; dev holds the log and does not exist
  yet, so the plan says the log did not answer. The services are planned beside the machines.
- **The questions.** When the Mac's name names no host and one darwin host is declared, `apply`
  asks whether to take this Mac for that host, naming both, and goes on only on yes; without a
  terminal the machines are left as they are, and the Mac's line says `left`. A Mac whose name
  names its host is never asked.
- **The Mac.** sudo asks for your password to set the system profile and run the system's
  `activate`, as `darwin-rebuild switch` does. The system sets the Mac's host name, creates each
  guest's directory, yours as the Mac's primary user (`system.primaryUser`, which a Mac with
  guests sets), and runs for each guest, as you, a daemon that boots the guest's disk once it
  exists.
- **The guest's disk.** It builds dev's image and writes it to
  `/var/lib/belmont/guests/dev/disk.raw`. When nix on the Mac has no Linux builder, `apply` runs
  nixpkgs' `darwin.linux-builder` from the cluster's nixpkgs for the build, 6 GiB, 6 cores and
  a 40 GiB disk, as you, with its disk in `~/Library/Caches/belmont/linux-builder` and a key the
  root seed derives, and stops it when the images are built. A failed bring-up keeps that
  directory, so the next `apply` starts the builder with the store it had; a bring-up that ends
  with every guest answering deletes it.
- **The cluster.** It waits until dev answers, reads the log again, then publishes and reports as
  every later `apply` does.

A NixOS host on a machine of its own is enrolled with its image: `belmont build server` writes
`server.raw`, carrying its credential, which a disk takes with
`dd if=server.raw of=/dev/sdX bs=4M conv=fsync`. The log's host, an object host and a builder of
its own system boot their own image, which carries their system; `belmont build` says which image
it wrote. Every further host boots the base image of its platform with its credential, and fetches
its system from the cluster once `belmont apply` declares it. Every later change is an edit,
`belmont plan` to see it, and `belmont apply`.

```sh
belmont exec server                              # a login shell
scp notes.txt server:                            # plain ssh tools, once ~/.ssh/config includes belmont's
belmont exec root@server -- journalctl -u belmont
belmont read diagnostic --follow                 # belmont's journal on every host
belmont secret users/alice/home/.netrc.secret < netrc   # the next apply delivers it
belmont update nixpkgs                           # nix flake update nixpkgs; apply then uses it
```

## The verbs

```
Usage: belmont [OPTIONS] <COMMAND>

Commands:
  plan    Show what apply would change
  apply   Make the machines and services what the infrastructure directory declares
  update  Lock the cluster's inputs again
  status  Show each host: declared, progress, running
  exec    Open a shell or run a command on a host
  read    Print a topic's records
  build   Build a new host's image, or a guest's disk
  secret  Seal a secret from standard input
  seed    Create the root seed
  help    Print this message or the help of the given subcommand(s)

Options:
  -C, --directory <DIR>  Run as if started in DIR
      --cluster <NAME>   The cluster, when the infrastructure directory declares several
      --seed <PATH>      The root seed's file [default: $XDG_CONFIG_HOME/belmont/seed, else
                         ~/.config/belmont/seed] [env: BELMONT_SEED=]
  -h, --help             Print help
  -V, --version          Print version
```

belmont works on the infrastructure directory: the nearest of the current directory, or `-C`'s, and
its parents that holds `clusters/` or `services/`, as git finds its root. One declared cluster
needs no `--cluster`; with several, belmont lists them at a terminal and reads a choice, and
without one it refuses and names them. The root seed is `--seed` (`BELMONT_SEED`, else
`belmont/seed` below `$XDG_CONFIG_HOME` or `~/.config`, on Linux and macOS alike). `belmont
daemon` and `belmont proxy`, which systemd and ssh run, are left out of the help.

`belmont update [<INPUT>...]` locks the named inputs of the cluster's flake again, every input
when none is named, and prints each input whose revision moved; it changes no host. The input
`belmont` follows the belmont that runs: every `plan` and `apply` locks it to that belmont, and
`update` refuses to name it.

`plan` and `apply` print a `machines` section and a `services` section on standard output, each
a heading, one line per host or resource, `<subject> <word> <detail>` in columns, and a closing
count; what `apply` does between them goes to standard error. The machines' words are
`unchanged`, `changes`, `new` and `removed`, each with the host's system by its name and the
first eight characters of its hash, and on a Mac its host's line against the system the Mac
runs; then the Mac's `running` or `failed`; then, for each host whose system changes, `built`,
`running`, or `failed` with the build's or the switch's error, a failed build's last lines of
output beneath it, and `pending` for a host not heard from within ten minutes. A question
without a terminal to answer it leaves its item as it is, and its line says `left`. Words are
coloured and headings bold at a terminal, and plain when piped or under `NO_COLOR`. `apply`
exits non-zero when a build or a switch failed. An interrupt leaves the cluster converging.

```
machines  cluster home, against declaration 41 of 2026-11-18T09:30:00Z
dev       changes     nixos-system-dev-26.11.20261129.e713fda (4r28akpk)
server    unchanged   nixos-system-server-26.11.20261129.e713fda (zcc3z2y8)
laptop    changes     darwin-system-26.11.e713fda (9f1a0c2d)
0 new, 2 change, 0 removed, 1 unchanged
services
github/012-dev/repository/notes  new         description: Notes, visibility: private
1 new, 0 change, 0 undeclared, 4 unchanged, 0 failed
laptop    running     darwin-system-26.11.e713fda (9f1a0c2d)
appended declaration 57
object host `server` holds the 2 closures
dev       built       nixos-system-dev-26.11.20261129.e713fda (4r28akpk)
dev       running     nixos-system-dev-26.11.20261129.e713fda (4r28akpk)
every host that changes runs its system
```

## The declaration

```toml
# clusters/home/cluster.toml
[cluster]
nixpkgs    = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin = "github:nix-darwin/nix-darwin"
belmont    = "github:something-in-reality/belmont"

[roles]
log     = "dev"
object  = ["dev", "server"]
builder = ["dev", "server"]

[hosts.laptop]
system  = "aarch64-darwin"
modules = ["dev"]
users   = ["alice"]

[hosts.server]
system = "x86_64-linux"
users  = ["alice"]

[hosts.dev]
hypervisor = "laptop"
memory     = "12GiB"
disk       = "64GiB"
shares     = ["code"]
modules    = ["dev"]
users      = ["alice"]
```

A host's `system` is its platform, as nix spells it, and decides whether NixOS or nix-darwin
composes it. A NixOS host holds roles; a darwin host holds none. A builder builds the NixOS hosts
of its own platform, and another Linux platform under emulation. A host that names a `hypervisor`, with its
`memory` and `disk`, is a NixOS guest of that Mac, on its architecture, and states no `system`;
`shares` names folders of the home of the Mac's primary user, which runs the guest; the guest
carries that user and mounts each at the same path relative to home, so the Mac's `~/code` is the
guest's `~/code`.

A host's configuration is `hosts/default`, `hosts/<class>`, `hosts/<class>/<name>`, the modules
its `modules` lists, and its `users`. Each `.nix` file is `{ inputs?; nixos?; darwin?; }`: a
module for each class it configures, and the flake inputs they read,
`inputs.alt = "github:owner/alt";`, which each module receives as `inputs.alt`. What both classes
share is one `let` binding given to both. A module installs the packages it lists. A directory
whose only `.nix` file is `default.nix` is one module, with its other files beside it; any other
directory is a set of modules. `hosts/<class>` is always a set, since its directories are hosts'.

```
hosts/default/         every host
hosts/<class>/*.nix    every host of the class, `darwin` or `nixos`
hosts/<class>/<name>/  that host alone; each directory of hosts/<class>/ names a declared host
modules/<module>/      the modules a host lists
users/<name>/          a user, on each host that carries them
.../home/              files managed in the home of each user the host carries
*.secret               a file sealed by `belmont secret`
```

`belmont` reads the directory as it stands, less what its ignore files exclude. `apply` and
`build` write `flake.nix` beside `cluster.toml`, holding the cluster's inputs alone, `nixpkgs`,
`nix-darwin`, `belmont` and each input a module the hosts import states, each following the
cluster's inputs of the same names that it declares, and nix locks it into `flake.lock`; `belmont
update` is `nix flake update`, and its `belmont` is always the belmont that runs. `cluster.lock` holds the
cluster's id, the log's host and the relay, and the log stays on the host the first one names. It
also records each host's `system.stateVersion` the first time the host is built: the release of
the pinned nixpkgs for a NixOS host, nix-darwin's newest state version for a Mac. The value stays
when the pins update; a host removed and declared again is recorded anew. A module that also sets
`system.stateVersion` conflicts with it.

Hosts and `belmont` find each other through iroh's relays, n0's by default, and then connect
directly. A cluster that runs its own relay names it with `relay = "https://relay.example.org"`
under `[cluster]`; every endpoint then uses that relay alone and no lookup service. The relay is
a unit of your own around nixpkgs' `iroh-relay` package, on a machine with a public address and a
certificate of a public authority. `belmont build` writes the URL into each host's credential,
so the first `cluster.lock` pins it as it pins the log's host, and a declaration that names
another relay afterwards is refused.

## Services

`belmont apply` also holds your accounts at outside services to what `services/` declares, at
the root of the infrastructure directory, apart from every cluster: Cloudflare zones, GitHub owners,
Resend domains and Google Workspace domains.

```
services/<provider>/token.secret            the provider's token, sealed by `belmont secret`
services/<provider>/<account>/default.toml  the account's own settings
services/<provider>/<account>/<name>.toml   one resource of the account
```

A Google Workspace domain's `default.toml` names the administrator its service account acts as,
and its other files are its users and groups. belmont remembers nothing of them: each `apply`
reads what each account holds and prints, per account, what is new, what changes with the fields
that differ, and what is undeclared with what it holds, then one closing line. It creates and
changes what is declared. It asks by name, at a terminal, before it removes an undeclared
resource, replaces one, or makes a change that destroys or discloses something, as a
repository's visibility; `plan` prints each such question. What is not agreed to is left as it
is, and without a terminal its line says `left`. A Workspace user's alias or a group's member
that is not declared is undeclared like any other resource. A repository is archived, never
deleted; deleting a Workspace user deletes its mailbox, and the question says so. The services and the machines are two sections of one `apply`: the services
need only the root seed and `services/`, so they are planned with no cluster declared (the
machines section then says so and is empty), with a log that
does not answer, and on a Mac whose guest does not yet exist; a failure of either is reported and
the other goes on, and the exit status says whether either failed.

## Concepts

- **Root seed.** It derives the cluster's key and each host's. It stays with whoever runs
  `belmont`; a host holds only its own seed.
- **Roles.** The `log` host keeps the records, `object` hosts store closures, and `builder` hosts
  build the systems of their platform. Each is a NixOS host.
- **Log.** Records by topic: `declaration` (what each host should run), `deploy` (a build's
  result), `status` (what a host runs) and `diagnostic` (belmont's journal). Hosts act on records
  alone, and admit only the hosts the newest declaration names and a `belmont` holding the
  cluster's key. Of two `apply` runs at once, the second is told the cluster moved, and appends
  nothing.
- **A Mac** is a workstation. `belmont apply` on it builds its system with the local nix,
  writes its user's secrets, and activates the system through sudo when it changed, as
  `darwin-rebuild switch` does. No other machine changes it.
- **Converge.** A host switches to the system the newest declaration names once its builder
  reports it built. A switch tries the system, and keeps it, in the system profile and the boot
  menu, once the host's belmont has read the log from it. Otherwise the host activates the system it ran and records the
  failure; a system that fails at boot is left by the boot loader. The next `apply` tries a
  failed host again.

## Status

Pre-1.0: the declaration, the records and the CLI still change. The cluster test boots two
x86_64 guests from belmont's own images, on a network with no route out that holds a relay and a
binary cache, and drives them through `belmont`: the images; the first boot; a plan, publish and
deploy, interrupted while a host is pending; a secret read on a host; a second host found
through the relay and converging from the base image over a direct path; commands and a login
shell over ssh as a user and as root; a planned change converging; a secret's change;
two broken systems reported failed, switched back and tried once, each in the diagnostics;
reboots; a host's state directory emptied; a crash during a switch; and the boot loader falling
back from a system that fails at boot. Not yet exercised: NAT between hosts and a connection that
stays on the relay, TLS to the relay, n0's relays, the public cache, aarch64, several builders,
physical machines, and a belmont locked by revision.

## Develop

`nix develop` gives the toolchain, and `nix fmt` formats the tree.

```sh
nix flake check
```

is the gate, at every commit: formatting, clippy with warnings denied, the tests, the doc tests,
the package and the composed system of the platform: the base system on Linux, the test
darwin host on a Mac. A test the build sandbox cannot run is `#[ignore]`d
with what it needs, and

```sh
cargo nextest run --workspace --run-ignored only
```

runs those, in `nix develop` on Linux: the tests that use the machine's nix daemon, systemd's
journal or a login shell.

```sh
nix build .#belmont.tests.cluster
```

is the cluster test, at every merge: a NixOS test, held as nixpkgs holds a package's tests,
outside the checks. It needs x86_64 Linux with KVM and no network, and its log holds each
checkpoint's time and every guest's console. `.#belmont.tests.cluster.driverInteractive` builds
the driver that runs it by hand.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
