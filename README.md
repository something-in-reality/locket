# belmont

belmont runs a cluster of NixOS hosts from one directory. You declare the hosts and run
`belmont lock`; a builder in the cluster builds each changed system, each host pulls its own and
switches to it, and you reach any host by name over [iroh](https://iroh.computer). The design is
[ARCHITECTURE.md](ARCHITECTURE.md).

## What it does

- **Declare** each host in one directory: its roles, NixOS modules, packages, users and files.
- **One root seed** derives every key; a new machine boots an image carrying its own credential.
- **Secrets** are sealed in the directory to each host that reads them, and open into a tmpfs.
- **Deploy by pull**: a builder builds what changed; a host switches, or switches back and
  records why.
- **Observe** each host's declared and running system with `belmont`, and the log with
  `belmont read`.
- **Reach any host** by name with `belmont exec`, over iroh, as a user or as root. A terminal
  session survives a dropped connection and a switch.

## A first cluster

belmont needs nix with flakes and its daemon, and a builder for the hosts' platform. In a
directory holding the declaration below and the directories it selects (`tests/cluster/infra` is
a complete one):

```sh
nix shell path:<belmont checkout>   # belmont, carrying the pin `lock` records
export BELMONT_SEED=~/.config/belmont/seed   # or --seed <path> on each command
belmont seed new                    # the root seed
belmont lock                        # check, resolve, seal; no host runs yet, so it stops with an error
belmont build server                # server.raw: the image, with server's credential
dd if=server.raw of=/dev/sdX bs=4M conv=fsync   # then boot the machine from that disk
belmont lock                        # publish: server builds each host's system and converges
belmont                             # each host: declared, deployed, running
```

The first `lock` writes `cluster.lock` and the sealed secrets, finds no log to publish to, and
exits non-zero having published nothing; the `lock` after the log's host boots publishes. Every
further host starts the same way: `belmont build <host>`, then boot the image, and it fetches its
system from the cluster. Every later change is an edit and `belmont lock`.

```sh
belmont exec server                              # a shell, or the session left detached
belmont exec root@server -- journalctl -u belmont
belmont read status --follow
belmont secret users/alice/home/.netrc.secret < netrc   # the next lock delivers it
belmont lock --update nixpkgs                    # resolve the nixpkgs pin again
```

## The declaration

```toml
# clusters/home/cluster.toml
[cluster]
nixpkgs       = "nixos-unstable"
belmont       = "github:012-dev/belmont"
state-version = "26.11"

[roles]
log     = "server"
object  = ["server"]
builder = ["server"]

[nixos.hosts]
server = { architecture = "x86_64", settings = ["base"], users = ["alice"] }
laptop = { architecture = "x86_64", features = ["git"], users = ["alice"] }
```

A host selects directories by name. Each `.nix` file holds `{ nixos = <NixOS module>; }`.

```
features/<name>/   what a host does; a directory with at most default.nix also installs <name>
settings/<name>/   how a host is configured
users/<name>/      a user, on each host that selects it
.../home/          files placed in the home of each user the host carries; .../root/ places at /
*.secret           a file sealed by `belmont secret`
```

`belmont lock` reads the directory as it stands, less what its ignore files exclude, and writes
`cluster.lock` (pins and ids) and `secrets/` (each secret sealed per host) beside `cluster.toml`.
It keeps every pin it holds; `--update` resolves them again.

## Concepts

- **Root seed.** It derives the cluster's key and each host's. It stays with whoever runs
  `belmont`; a host holds only its own seed.
- **Roles.** The `log` host keeps the records, `object` hosts store closures, and `builder` hosts
  build the systems of their platform.
- **Log.** Records by topic: `declaration` (what each host should run), `deploy` (a built
  system), `status` (what a host runs) and `diagnostic` (belmont's journal). Hosts act on records
  alone, and admit only the hosts the newest declaration names and a `belmont` holding the
  cluster's key.
- **Converge.** A host switches to the system its newest `deploy` names. If the new system fails
  to start belmont, the host switches back and records the failure; the next `lock` tries again.

## Status

Pre-1.0: the declaration, the records and the CLI still change. The end-to-end test boots two
x86_64 QEMU guests from belmont's own images through: the first boot; publish and deploy; a
second host converging from the generic image; commands and sessions as a user and as root; a
change converging while a session survives; a broken system switched back, recorded and not
retried; reboots. Not yet exercised: secrets on a running host, boot counting's fallback,
aarch64, several builders, physical machines, and a pin by revision.

## Develop

`nix develop` gives the toolchain, and `nix fmt` formats the tree.

```sh
nix flake check
```

is the gate: formatting, clippy with warnings denied, the tests, the doc tests, the packages and,
on Linux, the generic system. A test the build sandbox cannot run is `#[ignore]`d with what it
needs, and

```sh
cargo nextest run --workspace --run-ignored only
```

runs those, in `nix develop` on Linux with KVM and the network: the tests that use the machine's
nix daemon or a login shell, and the end-to-end test, which boots the test cluster as two virtual
machines and drives it through every verb.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
