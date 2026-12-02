# locket

Run your NixOS machines, your Mac and your service accounts from one declared directory.

You keep four things: a seed (one secret file every key is computed from), a declaration (a
directory of text files in git), its lock file, and your data. Keys, systems, builds and running
state are derived from those four, so each can be erased and rebuilt.

```sh
locket plan        # show what would change
locket apply       # make the machines and accounts match the declaration
locket status      # what each host is and runs
locket ssh dev     # a shell on a host, reached by name
```

## Install

locket needs Nix with flakes enabled.

```sh
nix run github:something-in-reality/locket -- --help    # try it
nix profile add github:something-in-reality/locket      # keep it on your PATH
```

Create the root seed once, and back it up: every key is computed from it.

```sh
locket seed        # writes ~/.config/locket/seed
```

## Commands

`locket <command> --help` gives each command's details.

| Command | Purpose | Example |
|---|---|---|
| `plan` | Show what `apply` would change; changes nothing | `locket plan` |
| `apply` | Make the machines and services match the declaration | `locket apply` |
| `update [INPUT]...` | Update the cluster's flake inputs; writes the lock file only | `locket update nixpkgs` |
| `build <HOST>` | Build the disk image a machine of its own boots, written to `HOST.raw` | `locket build server` |
| `seal <PATH>` | Seal standard input into a `.secret` file at PATH; `--from OLD` re-seals a moved one | `locket seal modules/backup/home/password.secret < password.txt` |
| `status` | Show what each host is and the system it runs | `locket status` |
| `ssh <HOST> [-- <COMMAND>...]` | Run a command or open a shell on a host; `USER@HOST` logs in as USER | `locket ssh root@dev -- journalctl -f` |
| `log <TOPIC>` | Print the cluster's log, one record per line | `locket log diagnostic --follow` |
| `seed` | Create the root seed | `locket seed` |

`plan`, `apply`, `update`, `build` and `seal` run on the declaration: the nearest directory, from
the current one up, that holds `clusters/` or `services/`. `status`, `ssh` and `log` run on the
cluster, from the declaration or from any machine of it. `seed` runs anywhere.

`plan` marks each line `+` new, `~` change, `-` removal, `=` unchanged.
`apply` does what `plan` shows and asks nothing. It exits 0 when every host runs its system, 1
when something failed, 75 when it stopped following with hosts still on their way (`locket
status` follows them), and 130 when interrupted.
`status` prints a line per host: `>` on this machine, a mark (`✓` runs the declared system, `◐`
changing, `✗` failed, `○` never reported: `not created` for a guest or cloud host, else `not
reported`), the host, where it runs (`macOS`, the Mac a guest runs on, `GCP`, or the platform), its
roles, and its state: the age of its status, or a bar of the stages build, fetch, switch and
confirm. Where it runs is read from the cluster file, so it is
left out beyond a declaration. `--long` adds each host's system and `description` beneath it, and
`--watch` redraws the table as records arrive.

```
  ✓ laptop   macOS    log, object   2h
> ✓ dev      laptop   builder       4m
  ◐ mail     GCP                    ━━━━ ━━━━ ──── ────  switch
  ✗ web      GCP                    ━━━━ ━━━━ ━━━━ ────  error: activation failed
  ○ new      GCP                    not created
```

`log` takes the topics `declaration`, `deploy`, `status` and `diagnostic`.

### Options

These apply to every command.

| Option | Meaning |
|---|---|
| `-C, --directory <DIR>` | Run as if started in DIR |
| `--cluster <NAME>` | The cluster of `clusters/<NAME>.toml`, when `clusters/` holds several |
| `--seed <PATH>` | Root seed; env `LOCKET_SEED`; default `~/.config/locket/seed` |
| `-h, --help` | Print help |
| `-V, --version` | Print version |

## A declaration

```
declaration/
├── clusters/home.toml             # what you write: inputs, roles, hosts
├── clusters/home.lock             # what locket pins: the flake's inputs
├── modules/shell/default.nix      # a module a host lists, or every host takes
├── users/alice/default.nix        # a user a host lists
└── services/github/acme/          # an account at an outside service
```

`clusters/<name>.toml` names:

- the inputs;
- the roles: `log` one host, `object` a set, `builder` a list of NixOS hosts. A Mac may hold `log`
  and `object`. Moving `log` to an existing host hands the log over to it;
- `[defaults]`: the modules and users every host takes, and the `state-version` of each class of
  host that states none (`{ nixos = "27.05", darwin = 6 }`);
- the hosts. A host has its `system`, an optional one-line `description`, its `modules` and `users`
  after the defaults, and, if the defaults state none for its class, the `state-version` of the release it was first installed
  with. Its `system` is its platform, or the table of the Mac it runs on as a guest
  (`hypervisor`, `memory`, `disk`, optional `shares`, `nested-virtualization` and `sound`) or of
  the Google Cloud project it runs in.

Several clusters share `modules/`, `users/` and `services/`. Here a Mac and a NixOS guest on it:

```toml
[cluster]
nixpkgs    = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin = "github:nix-darwin/nix-darwin"
locket    = "github:something-in-reality/locket"

[defaults]
modules       = ["shell"]
state-version = { nixos = "26.11", darwin = 6 }

[roles]
log     = "dev"
object  = ["dev"]
builder = ["dev"]

[hosts.laptop]
system = "aarch64-darwin"
users  = ["alice"]

[hosts.dev]
system = { hypervisor = "laptop", memory = "8GiB", disk = "64GiB" }
users  = ["alice"]
```

Each `.nix` file is `{ inputs?; nixos?; darwin?; }`. A module, `modules/shell/default.nix`:

```nix
{
  nixos.programs.zsh.enable = true;
  darwin.programs.zsh.enable = true;
}
```

A `home/` directory beside it holds files placed in each user's home, and a module's
`secrets/<name>.secret` a named secret a service reads: on NixOS,
`locket.secrets.<service> = [ "<name>" ]` gives it to the service as a credential. A file ending
in `.secret` is sealed under the root seed; `locket seal` writes one.

Accounts at Cloudflare, GitHub, Resend, Google Workspace and Google Cloud live in
`services/<provider>/<account>/`, one file per resource, beside the provider's sealed token.
`apply` reads what each account holds, then creates, updates and removes: an account named
there is held to the declaration, so what it holds and the declaration does not name is removed.
`plan` shows each removal before `apply` makes it. One repository of the GitHub organisation
`acme`:

```toml
# services/github/acme/website.toml
description = "The website"
visibility  = "public"
has_wiki    = false
```

A cloud host runs on a Compute Engine instance of the Google Cloud project it names, which
`services/google-cloud/<project>/` declares with an empty `default.toml`. `apply` creates the
instance from the base image of its platform, which the project keeps once the first instance
imports it, with its credential on a small second disk, and an address and a firewall rule
opening its `ports`, which any NixOS host may state. The host then joins the cluster and
receives its system. Its platform is its machine type's. Each object is named
`<cluster>-<host>` and marked as the cluster's, so one project holds several clusters, each
seeing its own objects alone. `[cluster] project` names the project of every cloud host that
states none:

```toml
[cluster]
project = "acme-infra"

[hosts.forge]
system = { zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "100GiB" }
ports  = ["443/tcp"]
```

## How it works

`locket apply` publishes each host's system to a log, builders build what it names for the
NixOS hosts, a Mac builds its own, and each host runs `locket daemon` and switches itself.
`locket ssh` is OpenSSH's `ssh` to any host: over the hypervisor's channel from a Mac to its
own guest, over iroh otherwise. [CLAUDE.md](CLAUDE.md) holds the design, the code
map and the invariants.

## Inspired by

locket builds towards den and wasmCloud, on NixOS and Nix.

- **NixOS and Nix**: a machine is a function of its configuration.
- **den**: a feature written once, as a module that configures every class of host it touches.
- **wasmCloud**: programs as stateless WebAssembly components.
- **OpenTofu**: show the plan, then apply it, through each account's own API.

## Where it is going

One loop (declare, plan, apply, converge, observe) covers one more kind of thing at each stage.

1. **Machines**, today: hosts, guests, cloud hosts, modules, users, secrets, `ssh` and provider
   accounts.
2. **Data**: your records and files live in the cluster's log and object store, and follow you
   across machines as configuration does.
3. **Apps**: a program is a pure function from records to records, run by wasmtime, with
   adapters carrying the outside world in and out.

The end state: restore the four kept things onto empty hardware, and everything you run comes
back.

## Development

`nix develop` gives the toolchain; `nix flake check` runs formatting, clippy, the tests and the
package build.

## Stability

From 1.0 these keep their form within a major version: the command line above; the declaration
(`clusters/<name>.toml`, a module's `{ inputs?; nixos?; darwin?; }`, `home/`, `secrets/`, `.secret`,
`services/`); every persisted form (a later 1.x reads what an earlier one wrote; a new form is a
new version of its format); a host's membership at `/etc/locket/cluster.toml`; the ssh
configuration under `~/.ssh/locket/`. The crates' Rust interfaces, the Nix modules' internal
options and the wording of `plan`'s lines may change.

## License

[MIT](LICENSE-MIT).
