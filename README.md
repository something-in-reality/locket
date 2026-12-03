# locket

A declarative control plane for macOS and NixOS machines.

- **Locket**: a set of hosts and accounts, declared and deployed as one.
- **Key**: the root secret. Every identity is derived from it.
- **Chain**: several lockets under one key.
- **Host**: a machine in a locket.
- **Account**: a provider account a locket holds.
- **Module**: a unit of configuration a host lists.
- **App**: a WebAssembly component a host runs.

## Usage

```console
$ nix profile add github:something-in-reality/locket
$ locket new home   # write locket.toml, and the key where there is none
$ locket diff       # show what deploy would change
$ locket deploy     # make the machines and accounts match the locket
```

## The locket's file

`locket new` writes `locket.toml`:

```toml
[locket]
name    = "home"
nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
# The release each class's first host is installed with; `deploy` tells it.
# state-version = { nixos = "26.11" }

# [roles]
# store   = ["server"]  # keeps built systems; the first holds the log
# builder = ["server"]  # builds the NixOS hosts' systems
#
# [hosts.server]
# system  = "x86_64-linux"
# modules = ["base"]
# users   = ["alice"]
```

The file states the locket, its roles and its hosts, and nothing else. A host's `system` is its
platform, or where it runs: as a guest of a Mac, or in a Google Cloud project. Everything else is
an entry of a folder beside the file:

| Entry | Is |
|---|---|
| `modules/<module>/` | A module a host's `modules` lists: NixOS and nix-darwin configuration, files and secrets |
| `users/<user>/` | A user a host's `users` lists: an account on the host, its files and secrets |
| `apps/<app>.nix` | An app a host's `apps` lists: its source and its domain |
| `accounts/<provider>/<account>.toml` | An account, beside the provider's sealed token |

A name with no entry is refused, and `diff` notes an entry nothing names.
[`declaration`](crates/declaration/src/lib.rs) is the reference.

## Roles

A role is what a host does for the whole locket. `[roles]` lists each role's hosts.

| Role | A host of it | May be | Needed |
|---|---|---|---|
| `store` | Keeps built systems as blobs. The first listed holds the log; the others keep a copy of it. | Any host | Always |
| `builder` | Builds the NixOS hosts' systems, and what `locket build` submits. | A NixOS host | When a NixOS host is not to build its own system |
| `gateway` | The public edge: serves HTTPS for each app's domain, and forwards TCP to each service a host lists in `locket.listeners`. | One Google Cloud host | When an app states a domain, or a host lists a service |

## Components

`deploy` reads the declaration and appends it to the log. A builder builds each NixOS host's
system, and the object store carries it to the host. Each host's process follows the log, switches
to its system and reports. The accounts are read and changed to agree with their files.

Each component is one layer, built on the ones above it in this table, and one or two crates.

| Layer | Component | What it does | Crates |
|---|---|---|---|
| Trust | Identity | Derives every key from one key, and seals the secrets others issue | [`identity`] |
| Transport | Network | Hosts reach each other by key over iroh; `locket ssh` is the one way in | [`ssh`] |
| State | Log | One totally ordered store of records: what was declared, built, switched to and reported | [`log`], [`protocol`] |
| State | Object store | Content-addressed blobs, pulled between hosts by hash | [`object`], [`closure`] |
| Control | Declaration | Reads the locket's files; the one reader | [`declaration`] |
| Control | Build | Makes each host's NixOS or nix-darwin system, and a system's disk image | [`build`], [`nix`] |
| Control | Hosts | One process per host follows the log, installs its system, switches and reports | [`daemon`] |
| Control | Accounts | Reads each provider account and changes it to agree with its file | [`provision`] |
| Workloads | Apps | The runtime of WebAssembly components each host runs, served at their domains through the gateway | [`app`] |
| Workloads | Gateway | Takes public traffic and forwards it over iroh to the host that serves it | [`gateway`] |

Each crate's documentation describes its component; `cargo doc --no-deps --workspace` builds it.
[CLAUDE.md](CLAUDE.md) holds the design and the invariants.

## Commands

| Command | Purpose |
|---|---|
| `deploy [LOCKET]` | Make the machines and accounts match the locket |
| `diff [LOCKET]` | Show what `deploy` would change |
| `status [LOCKET]` | Show each host and the system it runs |
| `ssh <HOST> [-- <COMMAND>...]` | Open a shell or run a command on a host |
| `new [NAME]` | Start a locket; `new chain` makes it a chain, `new app <NAME>` starts an app's repository |
| `seal <PATH>` | Seal a secret into a `.secret` file |
| `key export`, `key import` | Print the key as 24 words, or restore it from them |
| `update [INPUT]...` | Move the pinned inputs |
| `build <OUTPUT>...` | Build flake outputs on a builder; `build image <HOST>` builds a machine's disk image |
| `logs <HOST> [UNIT]` | Print a NixOS host's journal; `--since`, `--until`, `--follow` |
| `cost [LOCKET]` | Print what the locket's Google Cloud projects are charged, from the billing account's cost export |

A command runs on the nearest locket from the current directory up; `-C <DIR>` starts it elsewhere.
`locket help <COMMAND>` describes each, and `locket help --all` adds the commands hosts run.

## Limits

- Every locket of a chain is deployed by its own command.
- A log whose host is gone for good is not recovered: a copy on another `store` host is not
  promoted.
- A Mac's switch has no trial.
- Two lockets that share one Resend team remove each other's domains.
- A machine that already runs NixOS is not adopted; a host is created by locket.
- An app handles records in no order: none of one key waits for another.

## Built on

- **NixOS and Nix**: a machine is a function of its configuration.
- **iroh**: connections by key, and content-addressed blobs.
- **den**: a feature written once, as a module that configures every class of host it touches.
- **wasmCloud**: programs as stateless WebAssembly components.
- **OpenTofu**: show the diff, then deploy it, through each account's own API.

## Development

`nix develop` gives the toolchain; `nix flake check` runs formatting, clippy, the tests and the
package build.

## Stability

From 1.0 these keep their form within a major version: the commands above; the locket's files
(`locket.toml`, `chain/<name>.toml`, a module's parts, `{ inputs?; nixos?; darwin?; }`, `home/`,
`secrets/`, `.secret`, `locket.secrets`, `systemd.services.<unit>.secrets`, `accounts/`); the key
at `~/.config/locket/key`; every persisted form (a later 1.x reads what an earlier one wrote); and
a host's membership at `/etc/locket/membership.toml`. The crates' Rust interfaces, the Nix modules'
internal options, the commands `locket help --all` adds and the wording of `diff`'s lines may
change.

## License

[MIT](LICENSE-MIT).

[`app`]: crates/app/src/lib.rs
[`build`]: crates/build/src/lib.rs
[`closure`]: crates/closure/src/lib.rs
[`daemon`]: crates/daemon/src/lib.rs
[`gateway`]: crates/gateway/src/lib.rs
[`identity`]: crates/identity/src/lib.rs
[`log`]: crates/log/src/lib.rs
[`nix`]: crates/nix/src/lib.rs
[`object`]: crates/object/src/lib.rs
[`protocol`]: crates/protocol/src/lib.rs
[`provision`]: crates/provision/src/lib.rs
[`ssh`]: crates/ssh/src/lib.rs
