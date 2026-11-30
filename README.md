# belmont

belmont runs a cluster of NixOS hosts and nix-darwin Macs from one directory. You declare the
hosts and run `belmont apply`, which prints which hosts change, publishes, and reports as a
builder in the cluster builds each changed system and each host pulls its own and switches to it.
Each host runs the same program, `belmont`, as its process, `belmont daemon`. You reach any
host by name over [iroh](https://iroh.computer). The design is
[ARCHITECTURE.md](ARCHITECTURE.md).

## What it does

- **Declare** each host in one directory: its roles, its NixOS or nix-darwin modules and the
  flake inputs they read, packages, users and files, and the host a guest runs on.
- **One root seed** derives every key; a new NixOS machine boots an image carrying its own
  credential, and a Mac takes its credential from one root command.
- **Secrets** are sealed in the directory under the root seed, rekeyed for each host that
  reads them as it is evaluated, and open into memory: a tmpfs on NixOS, a RAM disk on a Mac.
- **Deploy by pull**: a builder builds what changed; a host switches, or switches back and
  records why.
- **Observe** a change as `belmont apply` reports it, each host's declared and running system
  with `belmont`, and the log with `belmont read`.
- **Reach any host** by name with `belmont exec`: OpenSSH over iroh, as a user or as root, with
  no sshd listening on any port. Plain `ssh` reaches the same hosts with
  `Include ~/.ssh/belmont/*/config` in `~/.ssh/config`.

## A first cluster

The cluster of [The declaration](#the-declaration), cut to two hosts: `laptop`, a Mac that holds
the log and the object store and builds its own platform, and `dev`, a NixOS guest of `laptop`
that builds Linux. belmont needs nix with flakes and its daemon, and a builder of each platform it
builds: on a Mac, a Linux guest's first image needs a Linux builder, such as nix-darwin's
`nix.linux-builder`. On the Mac, as an administrator, in a directory holding the declaration and
the directories its hosts import (`tests/cluster/infra` is a complete one of NixOS hosts):

```sh
nix shell path:<belmont checkout>   # belmont, carrying the pin cluster.lock records
export BELMONT_SEED=~/.config/belmont/seed   # or --seed <path> on each command
belmont seed new                    # the root seed
belmont build laptop                # resolves cluster.lock; links ./laptop, the Mac's system, writes
                                    # ./laptop.credential, and prints the root command that enrols it
sudo -H sh -c '...'                 # the printed line: installs /etc/belmont/credential, creates
                                    # /var/lib/belmont/guests, activates, sets the system profile
belmont apply --dry-run             # the plan, which says apply writes dev's disk
belmont apply                       # writes dev's disk, publishes, then each host's build and switch
belmont                             # each host: declared, progress, running
belmont exec dev                    # a shell on the guest, over iroh
```

Every verb that reads the declaration writes what `cluster.lock` lacks, so the first `build`
records the pins, the cluster's id, the log's host and the relay. Enrolling the Mac activates its
system, which runs `belmont daemon` under launchd and, for each guest, a daemon that boots the
guest's disk once it exists and grows it to the guest's `disk`. `belmont apply`, run on a guest's
hypervisor, writes each guest's disk that is missing: the image `belmont build <guest>` writes, at
`/var/lib/belmont/guests/<guest>/disk.raw`. It never replaces a disk; `belmont apply --replace dev`
deletes it and writes it again.

A NixOS host on a machine of its own is enrolled with its image: `belmont build server` writes
`server.raw`, carrying its credential, which a disk takes with
`dd if=server.raw of=/dev/sdX bs=4M conv=fsync`. The log's host, an object host and a builder of
its own system boot their own image, which carries their system; `belmont build` says which image
it wrote. Every further host boots the base image of its platform with its credential, and fetches
its system from the cluster once `belmont apply` declares it. Every later change is an edit and
`belmont apply`, or `belmont apply --dry-run` to see the plan alone.

```sh
belmont exec server                              # a login shell
scp notes.txt server:                            # plain ssh tools, once ~/.ssh/config includes belmont's
belmont exec root@server -- journalctl -u belmont
belmont read diagnostic --follow                 # belmont's journal on every host
belmont secret users/alice/home/.netrc.secret < netrc   # the next apply delivers it
belmont apply --update nixpkgs                   # resolve the nixpkgs pin again
```

## The verbs

```
belmont                    each host: declared, progress, running
belmont apply [--update [<name>...]] [--dry-run] [--delete] [--replace <host>...]
                           plan, publish, make the provider changes, and report each build
                           and switch
belmont build <host>       enrol a host: a new machine's image, or a Mac's system and
                           the root command that activates it
belmont exec [<user>@]<host> [-- <command>]
                           ssh to a host, through iroh
belmont read <topic> [--follow]
belmont secret <path>      seal a secret from standard input
belmont seed new           create the root seed
belmont daemon --config <path> --secrets <path>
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

[darwin.hosts]
laptop = { architecture = "aarch64", features = ["git"], users = ["alice"] }

[nixos.hosts]
server = { architecture = "x86_64", settings = ["base"], users = ["alice"] }
dev    = { architecture = "aarch64", hypervisor = "laptop", memory = "12GiB", disk = "64GiB", users = ["alice"] }
```

A host is declared under its class: `[nixos.hosts]` for NixOS, `[darwin.hosts]` for a Mac that
nix-darwin configures. Either holds roles. A builder builds the hosts of its own platform, and a
NixOS builder builds another Linux platform under emulation. A NixOS host that names a
`hypervisor`, with its `memory` and `disk`, is a guest of that host, which has its architecture.

A host imports directories by name. Each `.nix` file holds its modules by class,
`{ system = …; nixos = …; darwin = …; }`, and the flake inputs they read,
`inputs.alt = "github:owner/alt";`, which each module receives as `inputs.alt`.

```
features/<name>/   what a host does; a directory with at most default.nix also installs <name>
settings/<name>/   how a host is configured
users/<name>/      a user, on each host that imports it
.../home/          files managed in the home of each user the host carries; .../root/ at /
*.secret           a file sealed by `belmont secret`
```

`belmont` reads the directory as it stands, less what its ignore files exclude, and writes
`cluster.lock` beside `cluster.toml`: a pin of each input, `nixpkgs`, `nix-darwin` and `belmont`
and each a fragment the hosts import states, the cluster's id, the log's host and the relay. It
keeps every pin it holds; `belmont apply --update` resolves them again, `--update <name>` the
named input's alone, and the belmont pin is always the belmont that applies. The log stays on the
host the first `cluster.lock` names.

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
through the relay and converging from the base image over a direct path; commands and a login
shell over ssh as a user and as root; a planned change converging; a secret's change;
two broken systems reported failed, switched back and tried once, each in the diagnostics;
reboots; a host's state directory emptied; a crash during a switch; and the boot loader falling
back from a system that fails at boot. Not yet exercised: NAT between hosts and a connection that
stays on the relay, TLS to the relay, n0's relays, the public cache, aarch64, several builders,
physical machines, and a pin by revision.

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
