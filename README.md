# belmont

Run your NixOS machines, your Mac and your service accounts from one declared directory.

You keep four things: a seed (one secret file every key is computed from), a directory of text
files in git, its lock files, and your data. Keys, systems, builds and running state are derived
from those four, so each can be erased and rebuilt.

```sh
belmont plan        # show what would change
belmont apply       # make the machines and accounts match the directory
belmont status      # what each host runs
belmont exec dev    # a shell on a host, reached by name
```

## Install

belmont needs Nix with flakes enabled.

```sh
nix run github:something-in-reality/belmont -- --help    # try it
nix profile add github:something-in-reality/belmont      # keep it on your PATH
```

Create the root seed once, and back it up: every key is computed from it.

```sh
belmont seed        # writes ~/.config/belmont/seed
```

## Commands

`belmont <command> --help` gives each command's details.

| Command | Purpose | Example |
|---|---|---|
| `plan` | Show what `apply` would change; changes nothing | `belmont plan` |
| `apply` | Make the machines and services match the directory | `belmont apply` |
| `update [INPUT]...` | Update the cluster's flake inputs; writes the lock file only | `belmont update nixpkgs` |
| `build <HOST>` | Build a host's disk image, written to `HOST.raw` | `belmont build dev` |
| `secret <PATH>` | Seal standard input into a `.secret` file | `belmont secret modules/backup/password.secret < password.txt` |
| `status` | Show the system each host runs | `belmont status` |
| `exec <[USER@]HOST> [-- <COMMAND>...]` | Run a command or open a shell on a host | `belmont exec root@dev -- journalctl -f` |
| `read <TOPIC>` | Print the cluster's log, one record per line | `belmont read diagnostic --follow` |
| `seed` | Create the root seed | `belmont seed` |

`plan`, `apply`, `update`, `build` and `secret` run from the infrastructure directory: the nearest
directory, from the current one up, that holds `clusters/` or `services/`. `status`, `exec` and
`read` run from there or from any machine of the cluster. `seed` runs anywhere.

`plan` marks each line `+` new, `~` change, `-` removal, `=` unchanged, `?` asked before `apply`
does it. `apply` asks before a change it cannot undo and, without a terminal, leaves it undone.
`read` takes the topics `declaration`, `deploy`, `status` and `diagnostic`.

### Options

These apply to every command.

| Option | Meaning |
|---|---|
| `-C, --directory <DIR>` | Run as if started in DIR |
| `--cluster <NAME>` | Cluster, when the directory declares several |
| `--seed <PATH>` | Root seed; env `BELMONT_SEED`; default `~/.config/belmont/seed` |
| `-h, --help` | Print help |
| `-V, --version` | Print version |

## A declaration

```
infrastructure/
├── clusters/home/cluster.toml     # inputs, roles, hosts
├── hosts/                         # settings for every host, each class, each host
├── modules/shell/default.nix      # a module a host lists
├── users/alice/default.nix        # a user a host lists
└── services/github/acme/          # an account at an outside service
```

`clusters/<name>/cluster.toml` names the inputs, the roles (`log` one host, `object` a set,
`builder` a list) and the hosts. Here a Mac and a NixOS guest on it:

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

Each `.nix` file is `{ inputs?; nixos?; darwin?; }`. A module, `modules/shell/default.nix`:

```nix
{
  nixos.programs.zsh.enable = true;
  darwin.programs.zsh.enable = true;
}
```

A `home/` directory beside it holds files placed in each user's home. A file ending in `.secret` is sealed under the root seed; `belmont secret` writes one.

Accounts at Cloudflare, GitHub, Resend and Google Workspace live in
`services/<provider>/<account>/`, one file per resource, beside the provider's sealed token.
`apply` reads what each account holds, then creates, updates or lists as undeclared. One
repository of the GitHub organisation `acme`:

```toml
# services/github/acme/website.toml
description = "The website"
visibility  = "public"
has_wiki    = false
```

## How it works

`belmont apply` publishes each host's system to a log, builders build what it names for the
NixOS hosts, a Mac builds its own, and each host runs `belmont daemon` and switches itself.
`belmont exec` is `ssh` to any host, over iroh. [ARCHITECTURE.md](ARCHITECTURE.md) holds the
design, the code map and the invariants.

## Inspired by

belmont builds towards den and wasmCloud, on NixOS and Nix.

- **NixOS and Nix**: a machine is a function of its configuration.
- **den**: a feature written once, as a module that configures every class of host it touches.
- **wasmCloud**: programs as stateless WebAssembly components.
- **OpenTofu**: show the plan, then apply it, through each account's own API.

## Where it is going

One loop (declare, plan, apply, converge, observe) covers one more kind of thing at each stage.

1. **Machines**, today: hosts, modules, users, secrets, `exec` and provider accounts.
2. **Data**: your records and files live in the cluster's log and object store, and follow you
   across machines as configuration does.
3. **Apps**: a program is a pure function from records to records, run by wasmtime, with
   adapters carrying the outside world in and out.

The end state: restore the four kept things onto empty hardware, and everything you run comes
back.

## Development

`nix develop` gives the toolchain; `nix flake check` runs formatting, clippy, the tests and the
package build.

## Status and license

Pre-1.0. [MIT](LICENSE-MIT) licensed.
