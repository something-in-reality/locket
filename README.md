# locket

A declarative control plane for macOS and NixOS machines.

- **Locket**: a set of hosts and accounts, declared and deployed as one.
- **Key**: the root secret. Every identity is derived from it.
- **Chain**: several lockets under one key.
- **Host**: a machine in a locket.
- **Account**: a provider account a locket holds.
- **Module**: a unit of configuration a host lists.

## Features

Each feature is one layer, built on the ones above it in this table, and one or two crates.

| Layer | Feature | What it does | Crates |
|---|---|---|---|
| Trust | [Identity](#identity) | Every key is derived from one key; secrets others issue are sealed under it | `identity` |
| Transport | [Network](#network) | Hosts reach each other by key over iroh; OpenSSH runs on top; no host listens for it on a public port | `ssh` |
| State | [Log](#log) | One totally ordered store of records: what was declared, built, switched to and reported | `log`, `protocol` |
| State | [Object store](#object-store) | Built systems as content-addressed blobs, pulled between hosts by hash | `object`, `closure` |
| Control | [Declaration](#declaration) | Reads the locket's files; the one reader | `declaration` |
| Control | [Build](#build) | A locket becomes each host's NixOS or nix-darwin system, and a system a disk image | `build`, `nix` |
| Control | [Hosts](#hosts) | One process per host follows the log, installs its system, switches and reports | `daemon` |
| Control | [Accounts](#accounts) | Provider accounts are read, compared with their files and changed to agree | `provision` |
| Workloads | [Apps](#apps) | WebAssembly components run by hosts | not built |

[CLAUDE.md](CLAUDE.md) holds the design, the code map and the invariants.

## Commands

| Command | Purpose |
|---|---|
| `deploy [LOCKET]` | Make the machines and accounts match the locket |
| `diff [LOCKET]` | Show what `deploy` would change; changes nothing |
| `status [LOCKET]` | Show what each host is and the system it runs; `--watch`, `--long` |
| `ssh <HOST> [-- <COMMAND>...]` | Run a command or open a shell on a host; `USER@HOST`, `LOCKET/HOST` |
| `new [NAME]` | Start a locket, make it a chain (`new chain`), add a locket to a chain, or start an app's repository (`new app <NAME>`) |
| `seal <PATH>` | Seal a secret into a `.secret` file at PATH; `--from OLD` seals a moved one again |
| `update [INPUT]...` | Update the pinned inputs; writes the lock file only |
| `image <HOST>` | Build the disk image a machine of its own boots, and print its path |

`-C <DIR>` runs a command as if started in DIR. A command runs on the nearest locket from the
current directory up. `status`, `ssh` and `log` also run on any host of a locket, with no files.
`locket help --all` lists the commands hosts and units run.

`diff` marks each line `+` new, `~` change, `-` removal, `=` unchanged. `deploy` prints what
`diff` shows, asks once on the terminal when something changes, and does it; `-y` (`--yes`) skips
the question, which a `deploy` whose standard input is no terminal needs. It exits 0 when every
host runs its system, 1 when something failed or the question is declined, 2 when it cannot ask,
75 when hosts are still on their way, and 130 when interrupted.

## Identity

The key is `~/.config/locket/key`, or the file `LOCKET_KEY` names. `locket new` creates it when
there is none and never replaces it.

Keys derive by name, with BLAKE3: the key derives each locket's seed, a locket's seed derives each
host's seed and the log's. A seed's id is the public half of its iroh endpoint key, so a host's
name in a locket fixes its network identity and its ssh keys. No key is generated on a host and
none is copied between hosts.

A NixOS host holds one file, its credential (`/boot/locket`): its seed, the locket's name and id,
the log's id and the relay. A Mac derives its own from the key. `deploy` holds each NixOS host's
credential to the derived one and rewrites one that differs.

A secret is derived wherever locket can choose its value, and sealed only where someone else issues
it. `locket seal <PATH>` seals a value under the key into a `.secret` file in the locket. A host
reads a secret only where its configuration names it, and only its listed modules' and users' own:

```nix
{
  nixos = {
    # A service's: a listed module's sealed file, or derived from the host's seed and the name.
    systemd.services.mail.secrets = {
      resend-key = "sealed";       # /run/locket/resend-key, as the credential %d/resend-key
      admin-password = "derived";  # 64 hex digits, the same each time the host is created
      dkim = "ed25519";            # a PKCS#8 PEM key the host derives
    };
    # Each user's: their own users/<user>/secrets/<name>.secret, else a listed module's.
    locket.secrets = {
      git-token = true;                    # /run/locket/<user>/git-token
      docker.path = ".docker/config.json"; # also linked there in the home
    };
  };
}
```

A sealed secret reaches only the hosts that name it, sealed again for each. A service's secret is
readable by root, which hands it to the service as a systemd credential; a user's by that user
alone. `diff` lists each secret a host's services read with its source, and notes a user without a
file `locket.secrets` names and a secret file no host reads.

## Network

Hosts connect by endpoint id over [iroh](https://iroh.computer): directly where a path exists,
through a relay otherwise. A host admits the hosts the newest declaration names, and any `locket`
the key signed.

`locket ssh <HOST>` is OpenSSH's `ssh` through one `ProxyCommand`: over iroh, or from a Mac to its
own guest over the hypervisor's channel. Each connection is one `sshd -i` with host and user keys
derived from seeds, so there is no `known_hosts` prompt and no `authorized_keys` to manage. On a
host of the locket, plain `ssh <host>` works too.

## Log

The first `store` host holds the log: one totally ordered store of records, each under a topic. It is written
one way (a batch of records stored whole or not at all, each conditional on its topic's newest
record when asked) and read one way (a fold from the first record). A batch is stored at least
once, so every fold is idempotent.

| Record | Says |
|---|---|
| `Declaration` | The hosts, their roles, and each host's system to build |
| `Deploy` | A build's result |
| `Status` | What a host runs, or failed to switch to |
| `Progress` | A stage of a host's way to its system: build, fetch, switch, confirm |
| `Diagnostic` | A journal entry |

Every decision a host makes is a function of the log's records and reads time only from them, so a
log replays to the same decisions. `locket log <topic> --follow` prints records one per line.

Every other `store` host keeps a copy of the log, following it as it is written; hosts read and
write the log at its holder. Naming another host first in `store` hands the log over: the new host
follows it into its own store until the previous holder ends it, then serves it at the same id and
offsets, and a host that kept a copy follows only what it lacks. A holder that stops is not
replaced by a copy until its host is named elsewhere.

## Object store

The `store` hosts keep blobs: a nix closure is one iroh-blobs hash sequence, verified by
BLAKE3 as it arrives. A blob is pulled, never pushed, and kept while the log names it.

## Declaration

```
infrastructure/
├── locket.toml                         # name, inputs, roles, hosts
├── locket.lock                         # the pinned inputs
├── modules/
│   ├── shell/                          # a module: a folder of parts, nothing else
│   │   ├── zsh.nix                     # a part with no data
│   │   └── helix/                      # a part with data
│   │       ├── default.nix
│   │       └── home/.config/helix/config.toml
│   └── mail/
│       └── stalwart/
│           ├── default.nix
│           ├── stalwart.toml           # a file its default.nix reads
│           └── secrets/resend-key.secret
├── users/alice/                        # a user: one part
│   ├── default.nix
│   ├── home/.gitconfig
│   └── secrets/netrc.secret
├── apps/
│   └── website.nix                     # an app: its source and domain
└── accounts/
    └── github/
        ├── token.secret                # the provider's sealed token
        └── acme.toml                   # an account at a provider
```

`locket.toml` states the locket, the roles and the hosts, and nothing else; everything else is an
entry of a folder beside it, one file or folder per thing, which a host or an account names. Every
role is a list of hosts. A host lists all its modules, users and apps; the locket states the `state-version` of each class of host it has,
the release its first hosts of the class were installed with, and `deploy` names the one to state
where it is missing.

```toml
[locket]
name          = "home"
nixpkgs       = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin    = "github:nix-darwin/nix-darwin"
state-version = { nixos = "26.11", darwin = 6 }

[roles]
store   = ["dev"]       # the object store; the first holds the log
builder = ["dev"]       # NixOS hosts, in order

[hosts.laptop]
system  = "aarch64-darwin"
modules = ["shell"]
users   = ["alice"]

[hosts.dev]
system  = { hypervisor = "laptop", memory = "8GiB", disk = "64GiB" }
modules = ["shell"]
users   = ["alice"]
apps    = ["website"]
```

A host's `system` is its platform, or the table of where it runs: on a Mac as a guest
(`hypervisor`, `memory`, `disk`, optional `shares` and `nested-virtualization`), or in a Google
Cloud project (`project`, `zone`, `machine-type`, `disk`), whose `accounts/google-cloud/<project>.toml`
declares it. `users` are the accounts on the host; none means no accounts. `apps` are the apps
the host runs; none means no apps.

The role `gateway` is the locket's public edge, one Google Cloud host. It terminates HTTPS for
each app's `domain`, with certificates from Let's Encrypt, and forwards each request over iroh to
a host that runs the app. A listener, an entry of a NixOS host's `locket.listeners`, is a service
the gateway reaches over TCP: a name, the gateway's port, the service's port on its host's
loopback address, and whether it opens with TLS. The gateway forwards each connection behind a
PROXY protocol header. Beside a gateway, no other host answers to a name or opens a public port.

A module, `modules/<module>/`, is a folder of parts and holds nothing else. A part is `<part>.nix`,
or `<part>/default.nix` beside its data: `home/`, plain files placed in each user's home;
`secrets/<name>.secret`; and any file its `default.nix` reads. A user's folder is one part, whose
`home/` goes to that user alone. Each part is `{ inputs?; nixos?; darwin?; }`, ordinary NixOS and
nix-darwin modules:

```nix
# modules/shell/zsh.nix
{
  nixos.programs.zsh.enable = true;
  darwin.programs.zsh.enable = true;
}
```

An app, `apps/<app>.nix`, states the flake reference of its repository and, optionally, the one
domain it is served at, which a zone of `accounts/cloudflare/` holds. The source is an input of
the generated flake, pinned in the lock and moved by `locket update`:

```nix
# apps/website.nix
{
  source = "github:acme/website";
  domain = "www.example.com";
}
```

Any other shape under `modules/`, `users/`, `apps/` or `accounts/` is refused, naming the path. A
name with no entry is refused, naming the file to write; `diff` notes an entry nothing names.

A chain is several lockets under one key: `locket new chain` moves `locket.toml` to
`chain/<name>.toml`, and the lockets share `modules/`, `users/`, `apps/` and `accounts/`.

## Build

locket generates one flake for a locket, with locket's own source as an input, and evaluates each
host's system through it: NixOS for Linux hosts, nix-darwin for a Mac. The configurations, the
records and the hosts' processes are therefore of the deploying binary's commit. Upgrading is
installing a new `locket` and deploying. `locket update [INPUT]...` moves the pinned inputs.

Every NixOS host has one disk layout: an ESP and one partition that holds what persists (`/nix`,
`/var`, `/home`), under a tmpfs root. `locket image <HOST>` builds the disk image a machine of its
own boots, below `~/.cache/locket/`, and prints its path.

## Hosts

Every host runs `locket daemon`, one process under systemd or launchd. `deploy` appends a
`Declaration` and serves each closure until a store host holds it. From there hosts pull:

1. A builder installs a host's derivations, builds its system, and appends a `Deploy`. A Mac builds
   its own.
2. The host installs its system's closure from the object store.
3. It switches. On NixOS the switch is a trial: it activates, and commits the boot entry once the
   process has folded the log while running the new system; otherwise it reactivates the previous
   system and appends a failed `Status`.
4. It appends a `Status`.

Each kind of machine comes to exist one way:

| Machine | Created by |
|---|---|
| A Mac | `deploy` run on it |
| A guest on a Mac | `deploy` on its Mac, which runs it under the [hypervisor](https://github.com/something-in-reality/hypervisor) |
| A cloud host | `deploy`, in the Google Cloud project its `system` names: an instance, an address, a firewall rule |
| A machine of its own | the image `locket image` writes |

A new NixOS host boots a base image, reaches the log, is admitted once a `Declaration` names it,
and installs its system as from any system to the next.

A guest's devices come from its modules, not from `locket.toml`: its NixOS configuration sets
`locket.displays` (the windows the Mac shows its desktop in; 0, headless, by default) and
`locket.sound`. The Mac reads them from the guest's system.

```nix
# modules/desktop/niri.nix
{
  nixos = {
    locket.displays = 1;
    programs.niri.enable = true;
  };
}
```

`status` prints a line per host: a mark, the host, where it runs, its roles, and the age of its
status or its progress through build, fetch, switch and confirm.

```
  ✓ laptop   macOS    store         2h
> ✓ dev      laptop   builder       4m
  ◐ mail     GCP                    ━━━━ ━━━━ ──── ────  switch
  ✗ web      GCP                    ━━━━ ━━━━ ━━━━ ────  error: activation failed
  ○ new      GCP                    not created
```

## Accounts

An account is one file, `accounts/<provider>/<account>.toml`, beside the provider's sealed token.
The providers are Cloudflare, GitHub, Google Cloud and Resend. An account matches its declaration:
`deploy` reads what the account holds, then creates, updates and removes. Removing a declared thing
from the file removes it. locket keeps no record of an account's state.

```toml
# accounts/github/acme.toml
[repository]                 # what each repository shares
visibility = "private"

[repositories.website]
description = "The website"
visibility  = "public"

[repositories.old]
archived = true              # kept and frozen
```

A Cloudflare zone's file holds its `settings`, its `bot-management` and its `[[records]]`. A Google
Cloud project is an empty `<project>.toml`; each object locket makes in it is named
`<locket>-<host>` and marked as the locket's, so one project holds a chain's lockets. Anything
else in the project of the kinds locket manages is declared by nothing and removed: `diff` lists
each as `- google-cloud/<project>/undeclared <kind> <name>` before `deploy` asks.

A host's NixOS modules also state what the host needs of the accounts, and `deploy` derives it.
Listing the module on a host adds these; removing it removes them:

```nix
# modules/mail/stalwart/default.nix
{
  nixos = {
    networking.firewall.allowedTCPPorts = [ 25 465 ];  # the cloud host's firewall rule
    locket.names = [ "mail.example.com" ];              # A records of the host's address
    locket.dns."example.com" = [
      { type = "MX"; content = "mail.example.com"; priority = 10; }
      { type = "TXT"; name = "mail._domainkey"; dkim = "dkim"; }  # the derived key's public half
    ];
    locket.resend."example.com" = { region = "eu-west-1"; key = "resend-key"; };
  };
}
```

`diff` names the host each derived record comes from. A record that waits on another resource (an
address not yet reserved) is made by the same `deploy`, in a second round:

```
cloudflare · example.com
  + dns record A mail.example.com  proxied false · ttl 1
                                   from mail
                                   known once google-cloud/acme-infra/address/us-central1/mail exists
  + dns record MX example.com      content mail.example.com · priority 10 · proxied false · ttl 1
                                   from mail
```

A name belongs to one host and a record to one source: two that claim one fail `deploy`, naming
both.

## Apps

Declared, not yet run. An app is a WebAssembly component a host runs under wasmtime, declared in
`apps/<name>.nix` and listed on a host; one host takes public traffic and forwards it over iroh.
An app holds only its logic: it is handed records, reads its state and the locket's blobs, and
answers with entries its host appends to the app's own topics. `locket new app <NAME>` writes an
app's repository, its interface `wit/app.wit` among it.

## Limits

- Every locket of a chain is deployed by its own command.
- A log whose host is gone for good is not recovered: a copy on another `store` host is not
  promoted, and hosts read the log at its holder alone.
- A Mac's switch has no trial.
- Two lockets that share one Resend team remove each other's domains.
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
at `~/.config/locket/key`; every persisted form (a later 1.x reads what an earlier one wrote); a
host's membership at `/etc/locket/membership.toml`; the ssh configuration under `~/.ssh/locket/`.
The crates' Rust interfaces, the Nix modules' internal options, the commands `locket help --all`
adds and the wording of `diff`'s lines may change.

## License

[MIT](LICENSE-MIT).
