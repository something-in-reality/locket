# locket

Run your own machines and accounts.

- Identity and secrets from one key.
- A replicated log as the control plane.
- Content-addressed storage.
- Builds as jobs.
- Machines from drivers.
- Ingress and a relay.
- A WebAssembly runtime for apps.

## Terms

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
$ locket new app site   # write the repository of app site at ./site
```

## The locket's file

`locket new` writes `locket.toml`:

```toml
[locket]
name    = "home"
nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
# The release each class's first host is installed with; `deploy` tells it.
# state-version = { nixos = "26.11" }
# The hosts that hold the log and the blob store; the first leads the log.
# store   = ["server"]
#
# [hosts.server]
# system  = "x86_64-linux"
# modules = ["base"]
# users   = ["alice"]
```

The file states what a command needs to reach the locket without evaluating anything: its name,
its store hosts and its relay; and each host's platform and machine. A host's `machine` is where
it runs: as a guest of a Mac, or in a Google Cloud project. Everything else is an entry of a
folder beside the file:

| Entry | Is |
|---|---|
| `modules/<module>/` | A module a host's `modules` lists: its parts, NixOS and nix-darwin configuration, files and secrets |
| `users/<user>/` | A user a host's `users` lists: an account on the host, its files and secrets |
| `accounts/<provider>/<account>.toml` | An account, beside the provider's sealed token |

A name with no entry is refused, and `diff` notes an entry nothing names.
[`declaration`](core/declaration/src/lib.rs) is the reference.

## Roles

A role is what a host does for the whole locket. A store host, a host of `[locket] store`, keeps
the log and the blob store; the first leads the log. Every other role is a NixOS option of the
module that implements it:

| Option | A host that sets it |
|---|---|
| `locket.builder.enable` | Builds the systems of its platform's hosts; a host booted from the base image runs it |
| `locket.gateway.enable` | The edge: serves HTTPS for each ingress name, forwards TCP to each host's ingress ports, and serves the locket's relay, which endpoints use beside iroh's n0 relays, where `[locket] relay` states one |

## Components

`deploy` reads the declaration and appends it to the log. A builder builds each NixOS host's
system, and the object store carries it to the host. Each host's process follows the log, switches
to its system and reports. The accounts are read and changed to agree with their files.

Each component is one layer, built on the ones above it in this table, and one or two crates.

| Layer | Component | What it does | Crates |
|---|---|---|---|
| Trust | Identity | Derives every key from one key, and seals the secrets others issue | [`identity`] |
| Transport | Network | Hosts reach each other by key over iroh; `locket ssh` is the one way in | [`net`], [`ssh`] |
| State | Log | One totally ordered store of records: what was declared, built, switched to and reported | [`log`], [`control`] |
| State | Blob store | Content-addressed blobs, pulled between hosts by hash | [`blob`], [`closure`] |
| Control | Declaration | Reads the locket's files; the one reader | [`declaration`] |
| Control | Build | Makes each host's NixOS or nix-darwin system, and fetches the base image a new machine boots | [`build`], [`nix`] |
| Control | Hosts | One process per host follows the log, installs its system, switches and reports | [`daemon`] |
| Control | Accounts | Reads each provider account and changes it to agree with its file | [`accounts`] |
| Workloads | Apps | The runtime of WebAssembly components each host runs, served at their names through the gateway | [`runner`] |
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
| `logs <HOST> [UNIT]` | Print a NixOS host's journal; `--since`, `--until`, `--follow` |
| `cost [LOCKET]` | Print what the locket's Google Cloud projects are charged, from the billing account's cost export |

A command runs on the nearest locket from the current directory up; `-C <DIR>` starts it elsewhere.
`locket help <COMMAND>` describes each, and `locket help --all` adds the commands hosts run.

## Limits

- Every locket of a chain is deployed by its own command.
- A log whose host is gone for good is not recovered: a copy on another `store` host is not
  promoted.
- A Mac's switch has no trial.
- Two chains that share one Resend team remove each other's domains.
- A machine that already runs NixOS is not adopted; a host is created by locket.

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

[`accounts`]: modules/accounts/src/lib.rs
[`blob`]: core/blob/src/lib.rs
[`build`]: core/build/src/lib.rs
[`closure`]: core/closure/src/lib.rs
[`control`]: core/control/src/lib.rs
[`daemon`]: core/daemon/src/lib.rs
[`declaration`]: core/declaration/src/lib.rs
[`gateway`]: modules/gateway/src/lib.rs
[`identity`]: core/identity/src/lib.rs
[`log`]: core/log/src/lib.rs
[`net`]: core/net/src/lib.rs
[`nix`]: core/nix/src/lib.rs
[`runner`]: modules/runner/src/lib.rs
[`ssh`]: core/ssh/src/lib.rs
