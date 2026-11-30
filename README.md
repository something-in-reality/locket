# belmont

belmont runs a cluster of NixOS hosts and nix-darwin Macs from one directory. You declare the
hosts and run `belmont apply`, which prints which hosts change, publishes, and reports as a
builder in the cluster builds each changed system and each host pulls its own and switches to it.
Each host runs the same program, `belmont`, as its process, `belmont daemon`. You reach any
host by name over [iroh](https://iroh.computer). The design is
[ARCHITECTURE.md](ARCHITECTURE.md).

## What it does

- **Declare** each host in one directory: its roles, its NixOS or nix-darwin modules and the
  flake inputs they read, users and files, and the host a guest runs on.
- **One root seed** derives every key; a new NixOS machine boots an image carrying its own
  credential, and a Mac takes its credential from one root command.
- **Secrets** are sealed in the directory under the root seed, rekeyed for each host that
  reads them as it is evaluated, and open into memory: a tmpfs on NixOS, a RAM disk on a Mac.
- **Deploy by pull**: a builder builds what changed; a host switches, or switches back and
  records why.
- **Observe** a change as `belmont apply` reports it, each host's declared and running system
  with `belmont`, and the log with `belmont read`.
- **Reach any host** by name with `belmont exec`, over iroh, as a user or as root. A terminal
  session survives a dropped connection and a switch.

## A first cluster

The cluster of [The declaration](#the-declaration), cut to two hosts: `laptop`, a Mac that holds
the log and the object store and builds its own platform, and `dev`, a NixOS guest of `laptop`
that builds Linux. belmont needs nix with flakes and its daemon, and a builder of each platform it
builds: on a Mac, a Linux guest's first image needs a Linux builder, such as nix-darwin's
`nix.linux-builder`. On the Mac, as an administrator, in a directory holding the declaration and
the directories its hosts import (`tests/cluster/infra` is a complete one of NixOS hosts):

```sh
nix shell path:<belmont checkout>   # belmont, which the cluster's flake names as its belmont
export BELMONT_SEED=~/.config/belmont/seed   # or --seed <path> on each command
belmont seed new                    # the root seed
belmont build laptop                # locks the cluster's flake; links ./laptop, the Mac's system,
                                    # writes ./laptop.credential, and prints the root command
sudo -H sh -c '...'                 # the printed line: installs /etc/belmont/credential, sets the
                                    # system profile, activates
belmont build dev                   # dev's disk, at the path laptop's guest daemon boots
belmont apply --dry-run             # the plan
belmont apply                       # publishes, then each host's build and switch
belmont                             # each host: declared, progress, running
belmont exec dev                    # a shell on the guest, which runs no sshd
```

The first `build` writes `flake.nix` and `flake.lock` beside `cluster.toml`, the cluster's
inputs as nix locks them, and `cluster.lock`: the cluster's id, the log's host and the relay.
Enrolling the Mac activates its system, which runs `belmont daemon` under launchd, creates each
guest's directory, and runs for each guest a daemon that boots the guest's disk once it exists
and grows it to the guest's `disk`. `belmont build dev`, run on the Mac, writes that disk,
`/var/lib/belmont/guests/dev/disk.raw`; it refuses while a disk is there.

A NixOS host on a machine of its own is enrolled with its image: `belmont build server` writes
`server.raw`, carrying its credential, which a disk takes with
`dd if=server.raw of=/dev/sdX bs=4M conv=fsync`. The log's host, an object host and a builder of
its own system boot their own image, which carries their system; `belmont build` says which image
it wrote. Every further host boots the base image of its platform with its credential, and fetches
its system from the cluster once `belmont apply` declares it. Every later change is an edit and
`belmont apply`, or `belmont apply --dry-run` to see the plan alone.

```sh
belmont exec server                              # a shell, or the session left detached
belmont exec root@server -- journalctl -u belmont
belmont read diagnostic --follow                 # belmont's journal on every host
belmont secret users/alice/home/.netrc.secret < netrc   # the next apply delivers it
belmont apply --update nixpkgs                   # nix flake update nixpkgs, then apply
```

## The verbs

```
belmont                    each host: declared, progress, running
belmont apply [--update [<name>...]] [--dry-run] [--delete] [--replace <host>...]
                           plan, publish, make the provider changes, and report each build
                           and switch
belmont build <host>       enrol a host: a new machine's image, or a Mac's system and
                           the root command that activates it
belmont exec [[<user>@]<host> [-- <command>]]
belmont read <topic> [--follow]
belmont secret <path>      seal a secret from standard input
belmont seed new           create the root seed
belmont daemon --config <path> --secrets <path> --sessions <path>
                           a host's process, which its service manager runs
```

`--infra <path>` (`BELMONT_INFRA`, else the current directory) names the infra directory,
`--seed <path>` (`BELMONT_SEED`) the root seed, which has no default, and `--cluster <name>`
(`BELMONT_CLUSTER`) the cluster when the directory declares several.

`belmont apply` prints one line per host on standard output, `<host> <word> <detail>`, and what
it does between them on standard error. The plan's words are `unchanged`, `changes`, `new` and
`removed`, each with the host's system; then, for each host whose system changes, `built`,
`running`, or `failed` with the build's or the switch's error, a failed build's last lines of
output beneath it, and `pending` for a host not heard from within ten minutes. It exits non-zero
when a build or a switch failed. An interrupt leaves the cluster converging.

```
cluster `home`, 2 hosts, against declaration 41 of 2026-11-18T09:30:00Z
laptop  changes    /nix/store/4r28…-nixos-system-laptop-26.11
server  unchanged  /nix/store/zcc3…-nixos-system-server-26.11
appended declaration 57
object host `server` holds the 2 derivation closures
laptop  built      /nix/store/4r28…-nixos-system-laptop-26.11
laptop  running    /nix/store/4r28…-nixos-system-laptop-26.11
every host that changes runs its system
```

## The declaration

```toml
# clusters/home/cluster.toml
[cluster]
nixpkgs       = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin    = "github:nix-darwin/nix-darwin"
belmont       = "github:012-dev/belmont"
state-version = "26.11"

[roles]
log     = "laptop"
object  = ["laptop", "server"]
builder = ["laptop", "dev", "server"]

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
composes it. Every host holds roles. A builder builds the hosts of its own platform, and a NixOS
builder builds another Linux platform under emulation. A host that names a `hypervisor`, with its
`memory` and `disk`, is a NixOS guest of that Mac, on its architecture, and states no `system`;
`shares` names folders of the Mac's users' homes it mounts at the same path.

A host's configuration is `hosts/default`, `hosts/<class>`, `hosts/<class>/<name>`, the bundles
its `modules` lists, and its `users`. Each `.nix` file is `{ inputs?; nixos?; darwin?; }`: a
module for each class it configures, and the flake inputs they read,
`inputs.alt = "github:owner/alt";`, which each module receives as `inputs.alt`. What both classes
share is one `let` binding given to both. A module installs the packages it lists.

```
hosts/default/         every host
hosts/<class>/         every host of the class, `darwin` or `nixos`
hosts/<class>/<name>/  that host alone
modules/<bundle>/      the modules a host lists by bundle
users/<name>/          a user, on each host that carries them
.../home/              files managed in the home of each user the host carries
*.secret               a file sealed by `belmont secret`
```

`belmont` reads the directory as it stands, less what its ignore files exclude. `apply` and
`build` write `flake.nix` beside `cluster.toml`, holding the cluster's inputs alone, `nixpkgs`,
`nix-darwin`, `belmont` and each input a module the hosts import states, each following the
cluster's inputs of the same names, and nix locks it into `flake.lock`; `belmont apply --update`
is `nix flake update`, and its `belmont` is always the belmont that runs. `cluster.lock` holds the
cluster's id, the log's host and the relay, and the log stays on the host the first one names.

Hosts and `belmont` find each other through iroh's relays, n0's by default, and then connect
directly. A cluster that runs its own relay names it with `relay = "https://relay.example.org"`
under `[cluster]`; every endpoint then uses that relay alone and no lookup service. The relay is
a unit of your own around nixpkgs' `iroh-relay` package, on a machine with a public address and a
certificate of a public authority. `belmont build` writes the URL into each host's credential,
so the first `cluster.lock` pins it as it pins the log's host, and a declaration that names
another relay afterwards is refused.

## Concepts

- **Root seed.** It derives the cluster's key and each host's. It stays with whoever runs
  `belmont`; a host holds only its own seed.
- **Roles.** The `log` host keeps the records, `object` hosts store closures, and `builder` hosts
  build the systems of their platform.
- **Log.** Records by topic: `declaration` (what each host should run), `deploy` (a build's
  result), `status` (what a host runs) and `diagnostic` (belmont's journal). Hosts act on records
  alone, and admit only the hosts the newest declaration names and a `belmont` holding the
  cluster's key. Of two `apply` runs at once, the second is told the cluster moved, and appends
  nothing.
- **Converge.** A host switches to the system the newest declaration names once its builder
  reports it built. A switch tries the system, and keeps it, in the system profile and the boot
  menu, once the host's belmont has read the log from it; a Mac keeps it in the system profile
  once its activation succeeds. Otherwise the host activates the system it ran and records the
  failure; a system that fails at boot is left by the boot loader. The next `apply` tries a
  failed host again.

## Status

Pre-1.0: the declaration, the records and the CLI still change. The cluster test boots two
x86_64 guests from belmont's own images, on a network with no route out that holds a relay and a
binary cache, and drives them through `belmont`: the images; the first boot; a plan, publish and
deploy, interrupted while a host is pending; a secret read on a host; a second host found
through the relay and converging from the base image over a direct path; commands and sessions
as a user and as root; a planned change converging while a session survives; a secret's change;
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
