# locket

Run your machines and accounts: NixOS hosts, your Mac and your provider accounts, kept in a locket
and opened by one key.

You keep four things: the key (one secret file every other key is derived from), the locket (a
directory of text files in git), its lock file, and your data. Keys, systems, builds and running
state are derived from those four, so each can be erased and rebuilt.

```sh
locket diff        # show what would change
locket deploy      # make the machines and accounts match the locket
locket status      # what each host is and runs
locket ssh dev     # a shell on a host, reached by name
```

## Install

locket needs Nix with flakes enabled.

```sh
nix run github:something-in-reality/locket -- --help    # try it
nix profile add github:something-in-reality/locket      # keep it on your PATH
```

Start a locket in an empty directory. The first `locket new` also creates the key; back it up:
every locket's keys are derived from it.

```sh
locket new         # writes locket.toml, and ~/.config/locket/key if there is none
```

## Commands

`locket <command> --help` gives each command's details.

| Command | Purpose | Example |
|---|---|---|
| `deploy [LOCKET]` | Make the machines and accounts match the locket | `locket deploy` |
| `diff [LOCKET]` | Show what `deploy` would change; changes nothing | `locket diff` |
| `status [LOCKET]` | Show what each host is and the system it runs | `locket status --watch` |
| `ssh <HOST> [-- <COMMAND>...]` | Run a command or open a shell on a host; `USER@HOST` logs in as USER, `LOCKET/HOST` names a host of a chain | `locket ssh root@dev -- journalctl -f` |
| `new [NAME]` | Start a locket, make it a chain (`new chain`), or add a locket to a chain | `locket new` |
| `seal <PATH>` | Seal a secret into a `.secret` file at PATH; `--from OLD` seals a moved one again | `locket seal users/alice/secrets/netrc.secret` |
| `update [INPUT]...` | Update the locket's pinned inputs; writes the lock file only | `locket update nixpkgs` |
| `image <HOST>` | Build the disk image a machine of its own boots, written below `~/.cache/locket/` (`$XDG_CACHE_HOME`), and print its path | `sudo dd if=$(locket image server) of=/dev/sdX` |

The one option, `-C <DIR>`, runs a command as if started in DIR. A command runs on the nearest
locket, from the current directory up: a `locket.toml`, or a `chain/` of several. In a chain,
`deploy`, `diff` and `status` take the locket's name; a command that needs one and is not given
it asks at a terminal. `status`, `ssh` and `log` also run on any host of a locket, with no files.

`diff` marks each line `+` new, `~` change, `-` removal, `=` unchanged.
`deploy` does what `diff` shows and asks nothing. It exits 0 when every host runs its system, 1
when something failed, 75 when it stopped following with hosts still on their way (`locket
status` follows them), and 130 when interrupted.
`status` prints a line per host: `>` on this machine, a mark (`✓` runs the declared system, `◐`
changing, `✗` failed, `○` never reported: `not created` for a guest or cloud host, else `not
reported`), the host, where it runs (`macOS`, the Mac a guest runs on, `GCP`, or the platform), its
roles, and its state: the age of its status, or a bar of the stages build, fetch, switch and
confirm. Where it runs is read from the locket's file, so it is left out on a host with no files.
`--long` adds each host's system and `description` beneath it, and `--watch` redraws the table as
records arrive.

```
  ✓ laptop   macOS    log, object   2h
> ✓ dev      laptop   builder       4m
  ◐ mail     GCP                    ━━━━ ━━━━ ──── ────  switch
  ✗ web      GCP                    ━━━━ ━━━━ ━━━━ ────  error: activation failed
  ○ new      GCP                    not created
```

`seal` asks for the secret without echoing it when run at a terminal, and otherwise reads
standard input to its end, which is how a multi-line secret is sealed.

`locket help --all` also lists the commands hosts and units run, such as `log`, which prints the
locket's log one record per line (`locket log diagnostic --follow`).

The key is `~/.config/locket/key`, or the file `LOCKET_KEY` names.

## A locket

```
infrastructure/
├── locket.toml                         # what you write: name, inputs, roles, hosts
├── locket.lock                         # what locket pins: the flake's inputs
├── modules/                            # each a module a host lists, or every host takes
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
├── users/alice/                        # a user a host lists: one part
│   ├── default.nix
│   ├── home/.gitconfig
│   └── secrets/netrc.secret
└── accounts/
    └── github/
        ├── token.secret                # the provider's sealed token
        └── acme.toml                   # an account at a provider
```

`locket.toml` names:

- `[locket]`: the locket's `name`, `nixpkgs`, and with a Mac `nix-darwin`;
- the roles: `log` one host, `object` a set, `builder` a list of NixOS hosts. A Mac may hold `log`
  and `object`. Moving `log` to an existing host hands the log over to it;
- `[defaults]`: the modules and users every host takes, the `state-version` of each class of
  host that states none (`{ nixos = "27.05", darwin = 6 }`), and the Google Cloud `project` of
  every cloud host that states none;
- the hosts. A host has its `system`, an optional one-line `description`, its `modules` and
  `users` after the defaults, and, if the defaults state none for its class, the `state-version`
  of the release it was first installed with. Its `system` is its platform, or the table of the
  Mac it runs on as a guest (`hypervisor`, `memory`, `disk`, optional `shares` and
  `nested-virtualization`) or of the Google Cloud project it runs in.

Here a Mac and a NixOS guest on it:

```toml
[locket]
name       = "home"
nixpkgs    = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin = "github:nix-darwin/nix-darwin"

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

A guest's devices come from its modules: its NixOS configuration sets `locket.displays`, the
number of windows the Mac shows the desktop in, each covering one of its screens (0, headless, by
default), and `locket.sound`, the Mac's speakers and microphone (off by default). The Mac reads
them from the guest's system, and a change applies when the guest next starts. The Mac powers a
guest with a display off at stop instead of saving it, so it boots at each start, and `diff` says
so where a guest gains one. A host that is not a guest is refused either.

```nix
# modules/desktop/niri.nix
{
  nixos = {
    locket.displays = 1;
    locket.sound = true;
    hardware.graphics.enable = true;
    programs.niri.enable = true;
  };
}
```

A chain is several lockets under one key. `locket new chain` makes the locket a chain by moving
`locket.toml` to `chain/<name>.toml`, and `locket new <NAME>` then adds `chain/<NAME>.toml`. A
file of `chain/` is named by its file name, and the lockets share `modules/`, `users/` and
`accounts/`. Nothing derived from a locket's name changes when it joins a chain.

A module, `modules/<module>/`, is a folder of parts and holds nothing else: each part is a file
`<part>.nix` if it has no data, or a directory `<part>/` with a `default.nix` if it has data. A
part's data sits beside its `default.nix`: a `home/` directory of plain files placed in each
user's home, a `secrets/` directory of the part's own secrets, `secrets/<name>.secret`, each sealed
under the key by `locket seal`, and any other file its `default.nix` reads. A secret's name is
the module's: two parts of one module holding one name are refused, and so is a `default.nix`,
`home/` or `secrets/` directly in the module's folder. A user's folder, `users/<user>/`, is one
part: `default.nix`, its `home/`, placed in that user's home alone, and its `secrets/`.

Each part is `{ inputs?; nixos?; darwin?; }`. A part, `modules/shell/zsh.nix`:

```nix
{
  nixos.programs.zsh.enable = true;
  darwin.programs.zsh.enable = true;
}
```

A host reads a secret only where its configuration names it, and only its listed modules' and
users' own:

```nix
{
  nixos = {
    # A service's: a listed module's sealed file, or derived from the host's key and the name.
    systemd.services.mail.secrets = {
      resend-key = "sealed";       # /run/locket/resend-key, as the credential %d/resend-key
      admin-password = "derived";  # 64 hex digits, the same each time the host is created
    };
    # Each user's: their own users/<user>/secrets/<name>.secret, else a listed module's.
    locket.secrets = {
      git-token = true;                    # /run/locket/<user>/git-token
      docker.path = ".docker/config.json"; # also linked there in the home
    };
  };
}
```

A user's secret is readable by that user alone; a service's by root, which hands it to the
service. `diff` lists each secret a host's services read with its source, and notes a user
without a file `locket.secrets` names and a secret file no host reads.

An account at Cloudflare or GitHub is one file, `accounts/<provider>/<account>.toml`, beside the
provider's sealed token, `accounts/<provider>/token.secret`. An account matches its declaration:
`deploy` reads what each account holds, then creates and updates what the file declares, and
removing a declared thing from the file removes it; `archived = true` keeps a repository and
freezes it. `diff` shows each removal before `deploy` makes it. The GitHub organisation `acme`,
with the settings its repositories share and one repository:

```toml
# accounts/github/acme.toml
[repository]
visibility = "private"

[repositories.website]
description = "The website"
visibility  = "public"
has_wiki    = false
```

A Cloudflare zone's file holds its `settings`, its `bot-management` and its `[[records]]`.

A cloud host runs on a Compute Engine instance of the Google Cloud project it names, which needs
no file: `[defaults] project` and each host's `project` name the projects the locket holds, and
the provider's token is `accounts/google-cloud/token.secret`. `deploy` creates the
instance from the base image of its platform, which the project keeps once the first instance
imports it, with its credential on a small second disk, and an address and a firewall rule
admitting the ports its system's `networking.firewall` admits on every interface
(`allowedTCPPorts`, `allowedUDPPorts` and their ranges); a port `networking.firewall.interfaces`
admits on one interface alone stays closed. The host then joins the locket and
receives its system. Its platform is its machine type's. Each object is named
`<locket>-<host>` and marked as the locket's, so one project holds several lockets, each
seeing its own objects alone. `[defaults] project` names the project of every cloud host that
states none:

```toml
[defaults]
project = "acme-infra"

[hosts.forge]
system = { zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "100GiB" }
```

A NixOS module also states what its host needs from the accounts, and `deploy` derives it: the
names the host answers to, the records its zones hold, the ports the cloud firewall admits and
the Resend domains it sends from. Listing the module on a host adds them; removing it removes
them. A mail module:

```nix
# modules/mail/stalwart/default.nix, beside secrets/resend-key.secret
{
  nixos = {
    networking.firewall.allowedTCPPorts = [ 25 465 ];  # the cloud host's firewall rule
    locket.names = [ "mail.example.com" ];              # A records of the host's address
    locket.dns."example.com" = [
      { type = "MX"; content = "mail.example.com"; priority = 10; }
      { type = "TXT"; name = "_dmarc"; content = "v=DMARC1; p=quarantine"; }
      { type = "TXT"; name = "mail._domainkey"; dkim = "dkim"; }  # the key's public half
    ];
    locket.resend."example.com" = { region = "eu-west-1"; key = "resend-key"; };
    systemd.services.mail.secrets = {
      resend-key = "sealed";
      dkim = "ed25519";  # /run/locket/dkim, a PKCS#8 PEM key the host derives
    };
  };
}
```

Each record lands in the Cloudflare zone of `accounts/cloudflare/<zone>.toml` that contains it,
beside the zone's own records, marked by its comment as the locket's and the host's. `diff` names
the host each record comes from; on a new host the address records are pending until `deploy`
reserves its address, and a Resend domain's records until Resend creates the domain, and the
same `deploy` makes them:

```
cloudflare · example.com
  + dns record A mail.example.com  proxied false · ttl 1
                                   from mail
                                   known once google-cloud/acme-infra/address/us-central1/mail exists
  + dns record MX example.com      content mail.example.com · priority 10 · proxied false · ttl 1
                                   from mail
```

A name belongs to one host, and a record to one source: two hosts, a host and a zone's file, or
one host twice fail `deploy`, naming both. Two lockets of a chain each read only their own marked
records, so a record both declare is not caught. A Resend domain carries no mark, so two lockets
that share one Resend team remove each other's domains.

## How it works

`locket deploy` publishes each host's system to a log, builders build what it names for the
NixOS hosts, a Mac builds its own, and each host runs `locket daemon` and switches itself. The
hosts run the `locket` that deployed them: its own source is the locket's input, so upgrading is
installing a new `locket` and deploying. `locket ssh` is OpenSSH's `ssh` to any host: over the
hypervisor's channel from a Mac to its own guest, over iroh otherwise. On a host of the locket,
plain `ssh <host>` reaches the hosts `locket ssh` has reached, whose configuration it keeps
under `~/.ssh/locket/`. [CLAUDE.md](CLAUDE.md)
holds the design, the code map and the invariants.

## Inspired by

locket builds towards den and wasmCloud, on NixOS and Nix.

- **NixOS and Nix**: a machine is a function of its configuration.
- **den**: a feature written once, as a module that configures every class of host it touches.
- **wasmCloud**: programs as stateless WebAssembly components.
- **OpenTofu**: show the diff, then deploy it, through each account's own API.

## Where it is going

One loop (declare, diff, deploy, converge, observe) covers one more kind of thing at each stage.

1. **Machines**, today: hosts, guests, cloud hosts, modules, users, secrets, `ssh` and provider
   accounts.
2. **Data**: your records and files live in the locket's log and object store, and follow you
   across machines as configuration does.
3. **Apps**: a program is a pure function from records to records, run by wasmtime, with
   adapters carrying the outside world in and out.

The end state: restore the four kept things onto empty hardware, and everything you run comes
back.

## Development

`nix develop` gives the toolchain; `nix flake check` runs formatting, clippy, the tests and the
package build.

## Stability

From 1.0 these keep their form within a major version: the command line above; the locket's
files (`locket.toml`, `chain/<name>.toml`, a module's parts, `{ inputs?; nixos?; darwin?; }`,
`home/`, `secrets/`, `.secret`, `locket.secrets`, `systemd.services.<unit>.secrets`, `accounts/`); the key at `~/.config/locket/key`; every persisted form (a later 1.x
reads what an earlier one wrote; a new form is a new version of its format); a host's membership
at `/etc/locket/membership.toml`; the ssh configuration under `~/.ssh/locket/`. The crates' Rust
interfaces, the Nix modules' internal options, the commands `locket help --all` adds and the
wording of `diff`'s lines may change.

## License

[MIT](LICENSE-MIT).
