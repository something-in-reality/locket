# Locket

Run your machines and accounts: NixOS hosts, a Mac and provider accounts, kept in a locket and
opened by one key.

| Document | Holds |
|---|---|
| `README.md` | What a user starts from: terms, the file `locket new` writes, roles, components, commands |
| Crate-level rustdoc | How a component works (`cargo doc --no-deps --workspace`); a command's behaviour is its help |
| This file | The design across crates and the rules for working here |

A fact a test pins is stated by that test. Update a line here when a change makes it false.

## Intent

One key owns one person's lockets. Three measures decide a design, in order:

1. It fits in one head. A change that adds a concept removes one where it can.
2. A part can be changed alone. Each crate has a deep interface and its own tests.
3. It reads like what it stands on: nix's, NixOS's, iroh's, systemd's, OpenSSH's and Rust's names
   and shapes, used as their maintainers intend.

State is derived: a system is a function of the locket's files, a host of the log, a decision of
the log's folds.

## Vocabulary

| Word | Meaning | In the code |
|---|---|---|
| locket | Hosts that share one log, and the file that states them. | `declaration::Locket`, resolved onto its hosts; `Declaration`, the log's record of one |
| host | A machine in a locket. | `Seed<Host>` |
| chain | Several lockets under one key, one file each in `chain/`. | `Seed<Locket>` per locket |
| account | A provider account the lockets hold: a DNS zone, a cloud project. | `provision::Declared` |
| key | The one secret a person holds, `~/.config/locket/key` or `LOCKET_KEY`. | `Seed<Root>` |

## Layout

In dependency order:

```
crates/identity/      seeds, ids, names, sealing, the credential, the persisted Format, Report
crates/ssh/           SSH over a stream: keys a seed derives, sshd per connection, the client session
crates/nix/           the nix daemon's protocol, evaluation, flakes, profiles, a Mac's switch
crates/log/           the log's client (writer and fold) and its server on fjall
crates/object/        the blob store over iroh-blobs: fetch, per-consumer tags, pull only
crates/protocol/      the records, the topology, admission, the relay preset, the folds and decisions
crates/provision/     accounts/: the accounts, the plan, each provider, cloud hosts
crates/closure/       a nix closure as a hash sequence: added from nix's store, installed into it
crates/declaration/   the locket's file, the tree walk, secrets, accounts/
crates/build/         the locket's flake, evaluation, each host's configuration, images and disks
crates/build/nix/     lib.compose, lib.locket, lib.outputs, options.locket, the NixOS and darwin modules
crates/app/           the runtime apps run in: wasmtime, `wasi:http/service`, `locket:app`'s handler
crates/app/template/  the repository `locket new app` writes: `app-template`, `wit/app.wit`
crates/gateway/       the public edge: HTTPS by ACME and TCP to listeners, over iroh to their hosts
crates/daemon/        `locket daemon`: one process over a platform, systemd's or launchd's, and its switch
bin/locket/           the commands: deploy's pipeline, discovery, how a machine is created, settings
bin/launcher/         `Locket`, launchd's daemon on a Mac: runs the process, forwards SIGTERM; TCC names it
nix/                  locket's package, checks and development shell
```

The lockets this locket deploys live in `~/code/infrastructure`, a separate repository.

## Declaration

`declaration` is the one reader of a locket's files. It keeps five rules:

1. A locket's file states machines only: `[locket]`, `[roles]` and `[hosts.*]`, and no other
   table.
2. Everything else is a folder beside it, each entry one whole thing.
3. A fact lives with the thing it is about.
4. Every name is checked both ways: a name with no entry is refused, naming the file to write, and
   an entry nothing names is a note of `diff` (`declaration::Locket::unnamed`).
5. Nothing is defaulted or guessed.

### Files

```
locket.toml                         a locket, which states its `name`
chain/<name>.toml                   a locket of a chain, named by its stem; `chain` is no locket's name
locket.lock, chain/<name>.lock      the generated flake's lock, beside the locket's file
modules/<module>/                   parts and nothing else; a host's `modules` names it
  <part>.nix                        a part
  <part>/default.nix                a part beside its data, and any file it reads
  <part>/home/                      plain files placed in homes
  <part>/secrets/<name>.secret      the part's own secrets, each sealed under the key
users/<user>/                       one part; a host's `users` names it
apps/<app>.nix                      an app; a host's `apps` names it
accounts/<provider>/<account>.toml  an account; a cloud host's `project` or a domain in use names it
accounts/<provider>/token.secret    the provider's one sealed token
```

- `accounts/`, `apps/`, `modules/` and `users/` are shared by a chain's lockets.
- `locket` finds the nearest `locket.toml` or `chain/` from the current directory or `-C`. A
  command on a host with no files reads `/etc/locket/membership.toml`.
- `locket new` writes `locket.toml`; `new chain` moves it to `chain/<name>.toml`, and nothing
  derived from the name changes.

### The locket's file

| Table | Key | States |
|---|---|---|
| `[locket]` | `name` | The locket's name, in `locket.toml` alone |
| | `nixpkgs`, `nix-darwin`, `relay` | The inputs and the relay |
| | `state-version` | One per class of host the locket has; a host states none |
| | `modules` | Modules whose parts' `locket` module states what the locket holds beside its hosts; none when absent |
| `[roles]` | `store` | Hosts that hold the object store; the first holds the log. A Mac may be one |
| | `builder` | NixOS hosts, in order |
| | `gateway` | The public edge: one Google Cloud host at most |
| `[hosts.<host>]` | `system` | Its platform, or the table of the Mac (`hypervisor`) or Google Cloud project it runs in |
| | `description` | |
| | `modules`, `users`, `apps` | Every one it takes; absent is none |

The topology keeps the log's host and the object set, derived from `store`;
`store = { log = [...], object = [...] }` is the form a later split takes.

### Parts

```nix
{ inputs?; nixos?; darwin?; locket?; }
```

| Attribute | Is | Evaluated by |
|---|---|---|
| `inputs` | Flake inputs, written into the generated flake and handed to each module | `build` |
| `nixos`, `darwin` | The module of a host's class | `lib.compose`, for each part a host takes |
| `locket` | What the locket holds beside its hosts | `lib.locket`, by `lib.evalModules`, for each part of `[locket] modules` |

`declaration::tree` walks the parts and refuses any other shape, naming the path. `build`
evaluates each host through the generated flake.

### Apps

```nix
{ source = "<flake reference>"; domain = "<domain>"; }   # `domain` optional
```

- `declaration::app` reads the file with rnix and refuses any other shape. A domain no zone of
  `accounts/cloudflare/` holds is refused.
- Each app a host lists is the generated flake's input `app-<app>`, pinned in the lock like a
  module's input and moved only by `locket update`.
- locket never creates or changes an app's repository.

### Options a module sets

| Option | States | Becomes |
|---|---|---|
| `systemd.services.<unit>.secrets.<name>` | A secret the unit reads at `%d/<name>` | See "Secrets" |
| `locket.secrets.<name>` | A user's secret, `true` or `{ path; }` | See "Secrets" |
| `locket.names` | Names the host answers to | Address records |
| `locket.dns` | Records; in a `locket` module, those that use no host's name | Records in the zone that contains each |
| `locket.resend` | Each Resend domain the host sends from | A Resend domain, managed with the sealed key its `key` names |
| `networking.firewall` ports | The ports the host admits | A cloud host's firewall rule |
| `locket.listeners` | TCP services behind the gateway | See "Gateway" |
| `locket.displays`, `locket.sound` | A guest's devices | Its hypervisor's file for it |

`crates/build/nix/modules/nixos/accounts.nix` reads a host's into `locket.requirements.accounts`;
`Declared::with_requirements` derives the resources.

### Secrets

A host reads only the secrets its configuration names, and only its listed modules' and users'
own. One kind per name per host.

| Kind | Value | File |
|---|---|---|
| `"sealed"` | The own `<part>/secrets/<name>.secret` of exactly one listed module, unique across the module's parts | Yes |
| `"derived"` | `Seed<Host>::derived_secret(name)`: a BLAKE3 label, 64 hex digits | None |
| `"ed25519"` | `Seed<Host>::ed25519_key(name)`, PKCS#8 v1 PEM (RFC 8410). A `locket.dns` record with `dkim = "<name>"` publishes its public key (RFC 8463) | None |

`locket.secrets.<name>` gives each user the host lists their own
`users/<user>/secrets/<name>.secret`, else a listed module's, and nothing without either.

1. `declaration` rekeys every candidate for each host (`Readable`, with associated data
   `[source, placement]`).
2. The class's secrets module keeps the named ones in `locket.process.secrets`, each service
   secret once by name as `process::Secret`; no other reaches the closure.
3. The opener refuses a secret whose placement is not where it writes it.

| Secret | Placed at | Readable by |
|---|---|---|
| A service's | `/run/locket/<name>` | root; loaded as the unit's credential, and the unit restarts when a sealed one changes |
| A user's | `/run/locket/<user>/<name>`, linked at `path` in the home | The user alone |

On NixOS the oneshot `locket-secrets.service` alone opens them, on a ramfs behind `/run/locket`.
A Mac's process opens its primary user's at its start. `diff` notes missing and unread files.

### Accounts

- One file per account. A directory under `accounts/<provider>/` is refused, naming the file.
- A Google Cloud project is an empty `<project>.toml`; a cloud host names its own, and one the
  accounts do not declare is refused.
- A zone's file holds its settings and bot management. Its records are stated only by what uses
  each name, and `[[records]]` there is refused.
- An account matches its declaration: removing a declared thing removes it. `archived = true`
  keeps a repository and freezes it. `diff` is where a removal is seen before it happens.
- `deploy` reads what each account holds and creates, updates, replaces and removes. Each kind
  states its rules once as a `kind::Info`; each provider implements `Provider`.
- The host of the owner's source is a forge (`provision::forge::Forge`: its owner's file, kinds,
  steps and client). GitHub is the one forge, and nothing outside `provision::github` names it. An
  app's `source` and every input are flake references, which name no forge.

Records and Resend domains derive from the options above:

| Rule | Detail |
|---|---|
| Ownership | A record's comment marks it: `locket <id> <host>`, or `locket <id>` for the locket's own |
| What a zone's client reads | Its unmarked records and the locket's own; other lockets' stay theirs |
| Unstated | A record nothing states is removed; an unmarked one that becomes stated is marked by an update |
| Ordering | A record that waits on another resource (an address, a Resend domain) is `Change::Pending`, made in a second round |
| Resend | Nothing is stored: the configuration of each host's system in the newest `Declaration` holds its domains with their keys rekeyed for it. A domain no host states is removed with that key |
| Failed evaluation | No zone or Resend account is read when a host or the locket's modules fail to evaluate |

## Identity

```
Seed<Root>           the key
└─ Seed<Locket>      by the locket's name
   ├─ Seed<Host>     by the host's name
   └─ Seed<Log>      apart from any host; sealed to the first `store` host; its id names the log
```

Derivation, the credential each host holds and how `deploy` keeps it current are `identity`'s.

## Hosts

Every host runs `locket daemon`, one process over its service manager (systemd on NixOS, launchd
on a Mac), which follows the log, switches the host and reports what it runs.

### How a machine comes to exist

One way each (`bin/locket/src/create.rs`):

| Machine | Created by |
|---|---|
| A Mac | `deploy` on it |
| A machine of its own | The image `locket build image` writes below `~/.cache/locket/` |
| A guest | `deploy` on its Mac; the hypervisor, an input of locket's flake, runs it |
| A cloud host | `deploy`'s accounts section, in the project its `system` names |

A cloud host holding `builder` needs about 8 GB of memory, to build locket, as
`declaration::Role::Builder`'s definition states.

### Images

| Image | Carries | Booted by |
|---|---|---|
| Base | No host: the same for every host of its platform and state version | A new NixOS host the locket can then deliver a system to: another host holds the log, and a builder other than the host builds its system |
| Own | The host's whole system | The bootstrap alone: the host that holds the log, and a host no builder but itself builds (`build::boots_own_image`) |

A host on the base image boots, reaches the log, is admitted once a `Declaration` names it,
installs its system and switches, as from any system to the next.

An image carries no credential until it is given one:

- `Image::stamp` writes it into the ESP of a guest's or a machine of its own's disk.
- Otherwise the system takes it at boot, when `/boot/locket` is absent, from the file `locket` of
  a FAT volume labelled `locket` (`build::volume`), writes it to `/boot/locket` and removes it
  from the volume. A USB stick serves a machine of its own; a second disk, a cloud host.

### Guests

- A Mac's system writes each guest's file for the hypervisor
  (`crates/build/nix/modules/darwin/guests.nix`; the keys are in the hypervisor's CLAUDE.md
  "Interface") from the guest's `system` table (`memory`, `disk`, `shares`,
  `nested-virtualization`) and from the guest's own system's devices
  (`crates/build/nix/modules/devices.nix`): `locket.displays`, the windows of its desktop, a `u32`
  as the hypervisor reads it, and `locket.sound`. A host that is not a guest is refused them.
- `lib.compose` takes the locket's systems by name. A darwin host reads each guest's devices of
  them; a guest's system reads nothing of its hypervisor's.
- The hypervisor powers a guest with a display off at stop instead of saving it. `diff` names a
  change of a guest's memory, disk, displays or sound, and that power-off where a guest gains a
  display.
- A guest's vsock socket runs `locket sshd` (`hypervisor connect` from its Mac): the one way into
  a guest whose process does not serve, as a guest listens on no TCP port.

### Google Cloud objects

| Rule | Detail |
|---|---|
| Name | `<locket>-<host>`; the network `<locket>`; an image `<locket>-<digest>` |
| Mark | The locket's id in the object's `description` (a staging bucket's labels) |
| Read | Lists the locket's marked objects as their kinds and leaves those of its chain's other lockets, so a project holds a chain's lockets |
| Undeclared | Everything else of a managed kind (network, subnet of a custom-mode network, address, firewall rule, instance, a disk no instance uses, image, bucket) is removed: `diff` shows `- google-cloud/<project>/undeclared <kind> <location>/<name>`, and `deploy` deletes in reverse step order |
| Another locket's | An object marked by a locket outside the chain fails the read, named |
| Google's own | An object Google made for a service of its own (`goog-*` labels, a managed instance group's `created-by`, `gke-*`/`k8s-*` rules) is a note and left |
| Image | Kept in the project for every instance of it, imported by the first creation that needs it from the machine running `deploy`, which refuses an image the project lacks and it cannot build before it changes the project |

## The log

One totally ordered store of records, each under a topic.

| Operation | One way | Guarantee |
|---|---|---|
| Write | `Writer::commit` of a `log::Batch` | Records of any topics stored whole or not at all, each conditional on its topic's newest when asked, held to the log as it stood before the batch, as etcd's `Txn` compares |
| Read | `Log::fold` | Batches are stored at least once, so every fold is idempotent |

- Every decision is a method of `protocol::fold::Ref` and reads time only from records, so a log
  replays to the same decisions.
- Every persisted value is an `identity::Format`: a version, then postcard.

### Records

| Record | Holds |
|---|---|
| `Declaration` | The topology, and each host's derivation, closure and builder |
| `Deploy` | A build's result |
| `Status` | What a host runs, or failed to switch to |
| `Diagnostic` | A journal entry |
| `Progress` | A stage of a host's way to its system (build, fetch, switch, confirm) with its counts: derivations built, as nix's `Builds` activity reports them, and bytes of the closure held |
| `Entry` | An app's key and value on its own topic `<app>/<name>`, the newest entry of a key as a Kafka Streams changelog topic holds it, and the blobs it names |
| `Position` | The newest record of one input an app's host has handled, committed in the batch of its entries, and the topics they wrote |
| `Job` | Derivations `locket build` submits, or its withdrawal |
| `Run` | A builder's take of a job, then its outcome |

### Moving the log

Naming another host first in `store` moves the log: the log's id is `Seed<Log>`'s, not a host's,
and the store hands the log over to the named host. The modes and the hand-over are `log`'s; where
a process holding the seed starts is `daemon`'s `seat`.

## Deploy

### By pull

1. `deploy` plans and prints what `diff` prints. It asks once on the terminal when something
   changes; `-y` skips the question, and with no terminal and no `-y` it is refused.
2. It builds what the machine running it builds, before anything changes: its Mac's system, and
   the images of the machines it creates.
3. It creates absent machines.
4. It publishes: appends the `Declaration` and serves each derivation's closure until a store
   host holds it.
5. A builder installs the derivation closure, builds, and appends a `Deploy`. A Mac has no
   builder: it builds its own.
6. A host installs its system's closure, switches, and appends a `Status`.

- A closure is one iroh-blobs hash sequence, verified by BLAKE3. One path installs it: the blob
  protocol (`object::ALPN`) from the providers, the closure's producer among them, into a store
  host's blob store and from there into nix's store. Any other host, and a store host whose blob
  store holds a closure whole but fails to read a blob (a data file lost under it), installs
  straight into nix's store.
- Each appends a `Progress` as its stage changes and at coarse steps within one, best-effort
  through one task per process (`daemon`'s `tasks::progress`), so an append never delays or fails
  a deployment. `status` shows the furthest toward the newest `Declaration` until the host's
  `Status` names its system.

### The tool deploys itself

The generated flake's input `locket` is the running binary's own source: the package is built
with `LOCKET_SOURCE`, the `path:` reference of this flake's source in the store, which the binary
references and so keeps in its closure (`build::inputs::source`; a cargo build names its own
checkout). The configurations, the records and the hosts' processes are therefore of the
deploying binary's commit, and the lock follows the binary. No input pins locket and no schema
number is compared. Upgrading is installing a new `locket` and deploying.

### The switch

A NixOS host switches through a transient unit with a trial, confirmed once its process folds the
log on the target; a Mac runs `darwin-rebuild`'s commands with no trial (`daemon`).

### Build jobs

`locket build` submits derivations as a `Job` that one builder of their platform takes and runs
(`protocol::job`, `daemon`); with no such builder, or no answer from the log, the asking machine
builds them. A host's system is not a job.

## Services on a host

| Protocol | ALPN | Served by | To |
|---|---|---|---|
| The log and admission | `log::ALPNS` | The log's host, under `Seed<Log>`'s key | Endpoints admission admits |
| Blobs | `object::ALPN`, iroh-blobs' own | Every host; pull only | |
| An app's HTTP origin | `locket/http/0` | Every host (`gateway::Origin`) | Hosts of the locket |
| A TCP listener | `locket/tcp/0` | Every host (`gateway::Listeners`) | Hosts of the locket |
| The journal | `locket/journal/0` | A NixOS host (`daemon::systemd::journal::Server`) | Endpoints admission admits |

### SSH

`locket ssh` is the one way into a host: russh's client in the binary speaking to one OpenSSH
`sshd -i` per stream, with keys the host's seed derives and no client file (`ssh`).

### Journal

`locket logs` queries a NixOS host's journal over `locket/journal/0`, and the host forwards its
entries as `Diagnostic`s; journald alone holds them (`daemon`).

### Apps

```nix
{ source = "<flake reference>"; domain = "<domain>"; }   # `domain` optional
```

- `declaration::app` reads the file with rnix and refuses any other shape. A domain no zone of
  `accounts/cloudflare/` holds is refused.
- Each app a host lists is the generated flake's input `app-<app>`, pinned in the lock like a
  module's input and moved only by `locket update`.
- locket never creates or changes an app's repository.

### Options a module sets

| Option | States | Becomes |
|---|---|---|
| `systemd.services.<unit>.secrets.<name>` | A secret the unit reads at `%d/<name>` | See "Secrets" |
| `locket.secrets.<name>` | A user's secret, `true` or `{ path; }` | See "Secrets" |
| `locket.names` | Names the host answers to | Address records |
| `locket.dns` | Records; in a `locket` module, those that use no host's name | Records in the zone that contains each |
| `locket.resend` | Each Resend domain the host sends from | A Resend domain, managed with the sealed key its `key` names |
| `networking.firewall` ports | The ports the host admits | A cloud host's firewall rule |
| `locket.listeners` | TCP services behind the gateway | See "Gateway" |
| `locket.displays`, `locket.sound` | A guest's devices | Its hypervisor's file for it |

`crates/build/nix/modules/nixos/accounts.nix` reads a host's into `locket.requirements.accounts`;
`Declared::with_requirements` derives the resources.

### Secrets

A host reads only the secrets its configuration names, and only its listed modules' and users'
own. One kind per name per host.

| Kind | Value | File |
|---|---|---|
| `"sealed"` | The own `<part>/secrets/<name>.secret` of exactly one listed module, unique across the module's parts | Yes |
| `"derived"` | `Seed<Host>::derived_secret(name)`: a BLAKE3 label, 64 hex digits | None |
| `"ed25519"` | `Seed<Host>::ed25519_key(name)`, PKCS#8 v1 PEM (RFC 8410). A `locket.dns` record with `dkim = "<name>"` publishes its public key (RFC 8463) | None |

`locket.secrets.<name>` gives each user the host lists their own
`users/<user>/secrets/<name>.secret`, else a listed module's, and nothing without either.

1. `declaration` rekeys every candidate for each host (`Readable`, with associated data
   `[source, placement]`).
2. The class's secrets module keeps the named ones in `locket.process.secrets`, each service
   secret once by name as `process::Secret`; no other reaches the closure.
3. The opener refuses a secret whose placement is not where it writes it.

| Secret | Placed at | Readable by |
|---|---|---|
| A service's | `/run/locket/<name>` | root; loaded as the unit's credential, and the unit restarts when a sealed one changes |
| A user's | `/run/locket/<user>/<name>`, linked at `path` in the home | The user alone |

On NixOS the oneshot `locket-secrets.service` alone opens them, on a ramfs behind `/run/locket`.
A Mac's process opens its primary user's at its start. `diff` notes missing and unread files.

### Accounts

- One file per account. A directory under `accounts/<provider>/` is refused, naming the file.
- A Google Cloud project is an empty `<project>.toml`; a cloud host names its own, and one the
  accounts do not declare is refused.
- A zone's file holds its settings and bot management. Its records are stated only by what uses
  each name, and `[[records]]` there is refused.
- An account matches its declaration: removing a declared thing removes it. `archived = true`
  keeps a repository and freezes it. `diff` is where a removal is seen before it happens.
- `deploy` reads what each account holds and creates, updates, replaces and removes. Each kind
  states its rules once as a `kind::Info`; each provider implements `Provider`.
- The host of the owner's source is a forge (`provision::forge::Forge`: its owner's file, kinds,
  steps and client). GitHub is the one forge, and nothing outside `provision::github` names it. An
  app's `source` and every input are flake references, which name no forge.

Records and Resend domains derive from the options above:

| Rule | Detail |
|---|---|
| Ownership | A record's comment marks it: `locket <id> <host>`, or `locket <id>` for the locket's own |
| What a zone's client reads | Its unmarked records and the locket's own; other lockets' stay theirs |
| Unstated | A record nothing states is removed; an unmarked one that becomes stated is marked by an update |
| Ordering | A record that waits on another resource (an address, a Resend domain) is `Change::Pending`, made in a second round |
| Resend | Nothing is stored: the configuration of each host's system in the newest `Declaration` holds its domains with their keys rekeyed for it. A domain no host states is removed with that key |
| Failed evaluation | No zone or Resend account is read when a host or the locket's modules fail to evaluate |

## Identity

```
Seed<Root>           the key
└─ Seed<Locket>      by the locket's name
   ├─ Seed<Host>     by the host's name
   └─ Seed<Log>      apart from any host; sealed to the first `store` host; its id names the log
```

Derivation, the credential each host holds and how `deploy` keeps it current are `identity`'s.

## Hosts

Every host runs `locket daemon`, one process over its service manager (systemd on NixOS, launchd
on a Mac), which follows the log, switches the host and reports what it runs.

### How a machine comes to exist

One way each (`bin/locket/src/create.rs`):

| Machine | Created by |
|---|---|
| A Mac | `deploy` on it |
| A machine of its own | The image `locket build image` writes below `~/.cache/locket/` |
| A guest | `deploy` on its Mac; the hypervisor, an input of locket's flake, runs it |
| A cloud host | `deploy`'s accounts section, in the project its `system` names |

A cloud host holding `builder` needs about 8 GB of memory, to build locket, as
`declaration::Role::Builder`'s definition states.

### Images

| Image | Carries | Booted by |
|---|---|---|
| Base | No host: the same for every host of its platform and state version | A new NixOS host the locket can then deliver a system to: another host holds the log, and a builder other than the host builds its system |
| Own | The host's whole system | The bootstrap alone: the host that holds the log, and a host no builder but itself builds (`build::boots_own_image`) |

A host on the base image boots, reaches the log, is admitted once a `Declaration` names it,
installs its system and switches, as from any system to the next.

An image carries no credential until it is given one:

- `Image::stamp` writes it into the ESP of a guest's or a machine of its own's disk.
- Otherwise the system takes it at boot, when `/boot/locket` is absent, from the file `locket` of
  a FAT volume labelled `locket` (`build::volume`), writes it to `/boot/locket` and removes it
  from the volume. A USB stick serves a machine of its own; a second disk, a cloud host.

### Guests

- A Mac's system writes each guest's file for the hypervisor
  (`crates/build/nix/modules/darwin/guests.nix`; the keys are in the hypervisor's CLAUDE.md
  "Interface") from the guest's `system` table (`memory`, `disk`, `shares`,
  `nested-virtualization`) and from the guest's own system's devices
  (`crates/build/nix/modules/devices.nix`): `locket.displays`, the windows of its desktop, a `u32`
  as the hypervisor reads it, and `locket.sound`. A host that is not a guest is refused them.
- `lib.compose` takes the locket's systems by name. A darwin host reads each guest's devices of
  them; a guest's system reads nothing of its hypervisor's.
- The hypervisor powers a guest with a display off at stop instead of saving it. `diff` names a
  change of a guest's memory, disk, displays or sound, and that power-off where a guest gains a
  display.
- A guest's vsock socket runs `locket sshd` (`hypervisor connect` from its Mac): the one way into
  a guest whose process does not serve, as a guest listens on no TCP port.

### Google Cloud objects

| Rule | Detail |
|---|---|
| Name | `<locket>-<host>`; the network `<locket>`; an image `<locket>-<digest>` |
| Mark | The locket's id in the object's `description` (a staging bucket's labels) |
| Read | Lists the locket's marked objects as their kinds and leaves those of its chain's other lockets, so a project holds a chain's lockets |
| Undeclared | Everything else of a managed kind (network, subnet of a custom-mode network, address, firewall rule, instance, a disk no instance uses, image, bucket) is removed: `diff` shows `- google-cloud/<project>/undeclared <kind> <location>/<name>`, and `deploy` deletes in reverse step order |
| Another locket's | An object marked by a locket outside the chain fails the read, named |
| Google's own | An object Google made for a service of its own (`goog-*` labels, a managed instance group's `created-by`, `gke-*`/`k8s-*` rules) is a note and left |
| Image | Kept in the project for every instance of it, imported by the first creation that needs it from the machine running `deploy`, which refuses an image the project lacks and it cannot build before it changes the project |

## The log

One totally ordered store of records, each under a topic.

| Operation | One way | Guarantee |
|---|---|---|
| Write | `Writer::commit` of a `log::Batch` | Records of any topics stored whole or not at all, each conditional on its topic's newest when asked, held to the log as it stood before the batch, as etcd's `Txn` compares |
| Read | `Log::fold` | Batches are stored at least once, so every fold is idempotent |

- Every decision is a method of `protocol::fold::Ref` and reads time only from records, so a log
  replays to the same decisions.
- Every persisted value is an `identity::Format`: a version, then postcard.

### Records

| Record | Holds |
|---|---|
| `Declaration` | The topology, and each host's derivation, closure and builder |
| `Deploy` | A build's result |
| `Status` | What a host runs, or failed to switch to |
| `Diagnostic` | A journal entry |
| `Progress` | A stage of a host's way to its system (build, fetch, switch, confirm) with its counts: derivations built, as nix's `Builds` activity reports them, and bytes of the closure held |
| `Entry` | An app's key and value on its own topic `<app>/<name>`, the newest entry of a key as a Kafka Streams changelog topic holds it, and the blobs it names |
| `Position` | The newest record of one input an app's host has handled, committed in the batch of its entries, and the topics they wrote |
| `Job` | Derivations `locket build` submits, or its withdrawal |
| `Run` | A builder's take of a job, then its outcome |

### Moving the log

Naming another host first in `store` moves the log: the log's id is `Seed<Log>`'s, not a host's,
and the store hands the log over to the named host. The modes and the hand-over are `log`'s; where
a process holding the seed starts is `daemon`'s `seat`.

## Deploy

### By pull

1. `deploy` plans and prints what `diff` prints. It asks once on the terminal when something
   changes; `-y` skips the question, and with no terminal and no `-y` it is refused.
2. It builds what the machine running it builds, before anything changes: its Mac's system, and
   the images of the machines it creates.
3. It creates absent machines.
4. It publishes: appends the `Declaration` and serves each derivation's closure until a store
   host holds it.
5. A builder installs the derivation closure, builds, and appends a `Deploy`. A Mac has no
   builder: it builds its own.
6. A host installs its system's closure, switches, and appends a `Status`.

- A closure is one iroh-blobs hash sequence, verified by BLAKE3. One path installs it: the blob
  protocol (`object::ALPN`) from the providers, the closure's producer among them, into a store
  host's blob store and from there into nix's store. Any other host, and a store host whose blob
  store holds a closure whole but fails to read a blob (a data file lost under it), installs
  straight into nix's store.
- Each appends a `Progress` as its stage changes and at coarse steps within one, best-effort
  through one task per process (`daemon`'s `tasks::progress`), so an append never delays or fails
  a deployment. `status` shows the furthest toward the newest `Declaration` until the host's
  `Status` names its system.

### The tool deploys itself

The generated flake's input `locket` is the running binary's own source: the package is built
with `LOCKET_SOURCE`, the `path:` reference of this flake's source in the store, which the binary
references and so keeps in its closure (`build::inputs::source`; a cargo build names its own
checkout). The configurations, the records and the hosts' processes are therefore of the
deploying binary's commit, and the lock follows the binary. No input pins locket and no schema
number is compared. Upgrading is installing a new `locket` and deploying.

### The switch

A NixOS host switches through a transient unit with a trial, confirmed once its process folds the
log on the target; a Mac runs `darwin-rebuild`'s commands with no trial (`daemon`).

### Build jobs

`locket build` submits derivations as a `Job` that one builder of their platform takes and runs
(`protocol::job`, `daemon`); with no such builder, or no answer from the log, the asking machine
builds them. A host's system is not a job.

## Services on a host

| Protocol | ALPN | Served by | To |
|---|---|---|---|
| The log and admission | `log::ALPNS` | The log's host, under `Seed<Log>`'s key | Endpoints admission admits |
| Blobs | `object::ALPN`, iroh-blobs' own | Every host; pull only | |
| An app's HTTP origin | `locket/http/0` | Every host (`gateway::Origin`) | Hosts of the locket |
| A TCP listener | `locket/tcp/0` | Every host (`gateway::Listeners`) | Hosts of the locket |
| The journal | `locket/journal/0` | A NixOS host (`daemon::systemd::journal::Server`) | Endpoints admission admits |

### SSH

`locket ssh` is the one way into a host: russh's client in the binary speaking to one OpenSSH
`sshd -i` per stream, with keys the host's seed derives and no client file (`ssh`).

### Journal

`locket logs` reads a host's journal as a query, not as records: journald holds the entries, so
nothing is stored twice. `protocol::journal::Protocol` is one irpc request (unit, since, until,
follow) answered by a stream of `Diagnostic`s, the record a forwarded entry is. A Mac serves
none. The forwarder and the query read the journal one way, `journal::Read` (matches; a start at
the head, after a cursor or at a time; an end time; follow), on a thread of their own through
libsystemd's sd-journal.

### Apps

An app is a component of the world `locket:app/app` (`crates/app/template/wit/app.wit`, the one
copy, which `app` binds and `new app` writes), exporting `wasi:http/handler`, the handler, or
both.

| The app | Through |
|---|---|
| Is handed a record, one per instance | `app::App::handle_record` |
| Reads its state: the newest entry of a key of its own topics | `state.get` |
| Reads and adds blobs as streams, so a blob of any size passes through bounded memory | `blobs.read`, `blobs.add` |
| Answers done with its outputs, retry or reject | An output names a topic of the app's, and only blobs the call named or added |

- The instance's memory is a setting of `app::Apps`.
- `daemon`'s `tasks::apps::Runner` hands an app its inputs' records in offset order, a failure or
  a retry again after a backoff, and commits the outputs and the app's `Position` in one batch.
- A blob an output names stays tagged `produced/` on the running host, set before the commit,
  until a store host holds it; the next record waits for that.
- Each store host's `Keeper` tags `app/` the blobs of each key's newest entry and fetches them
  from its author, so a superseded entry's blobs are released.
- An app's logic is plain functions that its own `cargo test` tests on the native target, with
  the bindings a shim over them. The template depends on nothing of locket. The flake builds its
  component, its tests passing, which locket's in-process tests load
  (`LOCKET_TEMPLATE_COMPONENT`).

### Gateway

`[roles] gateway` names the locket's public edge. `declaration::Role::Gateway`'s definition
states what it does, requires, enables and when it is needed, and a refusal prints it.

| Rule | Reason |
|---|---|
| Needed by a host running an app with a `domain` or stating `locket.listeners` | |
| Its host is a cloud host | The one kind whose address locket knows |
| A second gateway is refused | A name has one address, and TLS-ALPN-01 validates at whichever it reaches |
| Beside it, `deploy` refuses a name on another host, and a public port on another cloud host but its endpoint's UDP port | The gateway is the one edge |
| Evaluation refuses a port two services claim unless each opens with TLS under a name of its own; a listener name that is an app's domain; a listener in a locket with no gateway | 80 is the gateway's, 443 its apps' too |

The role lives in the locket's file alone; no record or wire carries it.

- `build::configuration::process` renders the gateway's `process::Gateway` (each host's id by
  name, each app's domain with the app and its hosts) into its closure.
- `crates/build/nix/modules/nixos/gateway.nix` adds every host's `locket.listeners`, read through
  `lib.compose`'s `systems`; opens 80, 443 and each listener's port, which no other module opens;
  and adds each domain and listener name to `locket.names`, so the cloud firewall rule and the
  address records derive as any host's.
- Given `process.gateway`, the daemon serves `gateway::Gateway` on each port.

| Traffic | Routed by | Carried as |
|---|---|---|
| HTTPS | The ClientHello's name, TLS per app domain. Each certificate by ACME (TLS-ALPN-01 on 443, Let's Encrypt), cached with the account key below the state directory's `gateway/` and issued again when lost | HTTP/1.1 over one iroh stream to the first host of its app that answers, or in process on the gateway's own host, with `Forwarded: for="<client>"`, which an origin believes from a host of the locket alone (`app::Caller::Client`) |
| TCP | The listener the ClientHello names where the port's listeners open with TLS, else the port's one listener | To its loopback port on its host, behind a PROXY protocol v2 header naming the client, the gateway's port and, as `PP2_TYPE_AUTHORITY`, the listener; the service trusts the header from 127.0.0.1 |

## Commands

`deploy`, `diff`, `status`, `ssh`, `new`, `seal`, `update`, `build` and `logs`: flat, with
`-C <DIR>` the one option. A command takes a locket as an argument where one is needed (`ssh` as
`<locket>/<host>` when a host's name is not unique on the chain). The plumbing a unit or host
runs (`log`, `daemon`, `switch`, `sshd`) is hidden and listed by `locket help --all`.

## Not built

| Area | Not built |
|---|---|
| Chain | Deploying every locket of a chain in one command; a locket key handed to someone who runs one locket; catching a record two lockets of a chain both derive |
| Log | Recovering a log whose named host is gone for good, as promoting a replica without the holder's hand-over; reads served by a replica; moving the log to a host the same `deploy` creates; compaction of the `progress` topic, whose superseded records the log keeps |
| Hosts | Trial activation on macOS; tunables |
| Accounts | Removing a Resend domain whose host's previous system the machine running `deploy` does not hold or whose key no longer opens; a mark on a Resend domain, so two lockets sharing one Resend team remove each other's domains |
| Apps | Hosts running apps: an origin has no apps and answers 404. It needs the process configuration to name each app's component and inputs. Authority over the apps' topics: any host writes `position` and `<app>/<name>` until the `Declaration`'s next version lists each host's apps. One host per app, which a conditional commit on the app's position would hold. An app's outbound HTTP through the gateway, the host's `wasi:http` outgoing hook dialling the gateway over iroh |
| Gateway | `status`'s roles column, read from the topology, which does not hold `gateway`. Once the relay or outbound traffic need the role in the log, it enters the `Topology` over two releases |

A third-party service's own outbound connections are not routed by locket: they are its module's
concern.

Stored on purpose: a host's journal cursor, a switch's trial, and the mode of a log's store.

## Invariants

| Invariant | Held by |
|---|---|
| Decisions are pure | `crates/protocol/clippy.toml` refuses `now()`; `protocol/tests/replay.rs` |
| Illegal states do not compile | `crates/*/tests/ui`, held by `trybuild` |
| A persisted value has one encoding | `protocol/tests/golden.rs` and each format's known-answer test |
| Nix reads what Rust writes, and Rust what Nix writes | `build/tests/configuration/`, `BLESS=1`; `build/tests/composed/`, the `configuration` check's `composed` |
| Failures are records | `deploy::locket::{failed_build, failed_switch}`; the log client's and the daemon's tests |
| Derived, not stored | `deploy::locket::wiped_state`; the builder's out-link test |

## Where the next thing goes

| The next | Goes in |
|---|---|
| Place a host runs | A variant of `declaration::Machine`, and its row in `bin/locket/src/create.rs` |
| Kind of host | A class in `crates/build/nix/compose.nix` with its `modules/<class>/`, and a `Platform` in `daemon` |
| Role | A variant of `declaration::Role`, its `Definition` (what it does, what it requires of a host and of the locket, what it enables, when it is needed) and the hosts it admits; a refused host prints that definition |
| Record | A `log::Payload` with its topic, its writers in `protocol`'s `Writers::of`, and its decisions on `protocol::fold::Ref`, or, for a topic folded apart as `job` and `run` are, pure functions beside its fold |
| Provider | A module of `provision` implementing `Provider`, each kind with its `Info` |
| Forge | A variant of `provision::forge::Forge`, with its module's owner file, kinds and client |
| Secret a NixOS unit reads | `modules/<module>/<part>/secrets/<name>.secret` and `systemd.services.<unit>.secrets.<name> = "sealed"`, or `"derived"` or `"ed25519"` with no file (`crates/build/nix/modules/nixos/secrets.nix`) |
| Device a guest's hypervisor gives it | An option of `crates/build/nix/modules/devices.nix`, its key in `crates/build/nix/modules/darwin/guests.nix`, and its words in `SystemConfiguration::changes` |
| Kind of value a host derives by name | A context label beside `DERIVED_SECRET` in `identity::seed`, through `Seed<Host>::derived` |
| Thing a host's configuration requires of the locket | A field of `build::Requirements`, read by `diff` |

## Working here

### Build and test

```sh
cargo check -p <crate>      # while writing; the workspace's log crate is `-p log@0.0.0`
cargo test -p <crate>

# The rapid gate, before every merge, on a builder of the locket.
locket build .#checks.aarch64-linux.{treefmt,clippy,tests}

# The build gate: every check.
locket build $(nix eval --json .#checks.aarch64-linux --apply builtins.attrNames |
  jq -r '.[] | ".#checks.aarch64-linux.\(.)"')

# macOS-only code, in a Mac-local clone.
locket ssh laptop -- sh -c 'cd <clone> && nix develop -c cargo check -p daemon -p locket --all-targets'
```

- Tools load through direnv.
- Tests are in-process Rust. Design them so the suite runs in seconds; test behaviour that will
  stay, not code likely to be replaced. No VM tests.
- A locket is tested in one process, on Linux and macOS and in the build sandbox:
  `bin/locket/src/deploy/locket.rs` runs `deploy`'s steps against hosts that each run
  `daemon::test_utils::serve` on a `Platform` of the test's, over a `nix::test_utils::Store`
  (nix's worker protocol, in memory) and iroh on loopback.
- The real machines alone show NixOS's switch, trial and boot counting, a Mac's launchd and
  switch, `locket ssh` sessions, relays and direct paths across networks, a booted image, and the
  journal's forwarding.

### Rules

- Never run a locally built `locket deploy` in `~/code/infrastructure`; measure in a scratch
  clone.
- Never read or print a key, token or `*.secret` file.
- A credential a host, a service or a user on it needs is a part's or user's own
  `secrets/<name>.secret` that the host's configuration names, or a derived one: sealed in the
  repository, opened by that host's key, placed at its path, and found there by the tool that
  needs it. Nothing reads a secret out for a caller, and no token is passed by hand or per
  command.
- A provider account changes only through its files under `accounts/` and `deploy`; `diff` reads
  its state. No provider CLI, dashboard or one-off API call changes or inspects what the locket
  holds.
- An account's token under `accounts/` is never placed on a host. A module's own sealed secret
  may also be what `deploy` uses for a provider resource the module declares (Resend).
- A value one account requires of another, such as the DNS records a mail provider asks of a
  zone, is derived by the tool, not copied by a person; where that is not built, `diff` prints
  the value in full.
- A command or flag is added only when a declared file and `deploy` cannot do the thing.

## Conventions

| Subject | Convention |
|---|---|
| Writing | Rust RFC and std rustdoc idioms. Comments state what the code does: concise, technical, affirmative; never history or alternatives |
| Types | Parse, don't validate. Standard traits (`FromStr`, `Display`, `From`, `TryFrom`) over bespoke methods |
| Formats | TOML for configuration, postcard on the wire and at rest, JSON where nix speaks it |
| Versions | The release version is one line in `nix/package.nix`; the crates are `0.0.0`. A persisted form that changes bumps its `identity::Format` version |
| Commits | Conventional commits; a breaking change carries `!`. No attribution trailers |

### Errors

- A library returns its crate's `thiserror` enum. A variant exists where a caller acts
  differently, states one condition in one sentence, and carries the specific cause as fields and
  `#[source]`, never as an error's text. `# Errors` names variants.
- A message is lowercase with no trailing punctuation, the thing in backticks, and this layer's
  failure only: never the source's text (the chain prints it), never a join of a list that may be
  empty.
- Transience is `is_transient()` on each error, an exhaustive match delegating to its sources;
  retries, log levels, records and exit codes read nothing else.
- `anyhow` in `bin/locket` and `daemon` only, `.context` naming the operation and its subject.
- An expected condition is a plan line or a warning, never `error:`. A timeout or a lost
  observation is unknown, not failed: once the `Declaration` is appended, records decide.
- An error is dropped only where its absence is the meaning, said in a comment; a cleanup's error
  never replaces the primary one; an answer carrying an error in-band is checked before use.
- Panics are `expect("<the invariant>")`, never on input.

| Where an error shows | Form |
|---|---|
| A terminal | `{:?}`: the message, then `Caused by:` |
| One line (journal, table, record) | The chain joined: `{:#}` or `identity::Report` |
| A library's log of a handled error | `%Report::new(&error)` |

| Exit code | Meaning |
|---|---|
| 0 | Converged |
| 1 | Failed |
| 2 | Usage |
| 75 | Unfinished: transient, or hosts pending |
| 130 | Interrupted |

## Stability

Hosts upgrade through the log: a host on release N-1 reads release N's `Declaration` to switch to
N, its `Deploy` for the closure, and on a move a holder reads its successor's `Status`. So every
change to a record or to the log's wire reaches the hosts in two releases:

| Release | Reads | Writes |
|---|---|---|
| N | Versions K and K+1; N-1's records and wire | K |
| N+1 | K+1 | K+1 |

- N-1's daemon reads enough of N's records to switch to N.
- `log::ALPNS` lists this release's ALPN and the previous one's: a server accepts both and a
  client offers both. The previous one's requests (`locket/log/3`'s `Append`, one record at a
  time) go one release later.
- `protocol/tests/golden.rs`'s `previous_release_reads_what_this_build_appends` holds the records
  on that path to the last tagged release's bytes, and is updated at each release.
- A new topic is off that path: a previous release's daemon never folds it, and its log host
  takes it from a signed process alone. So the apps' `position` and `<app>/<name>` topics are
  written once the log's host runs a release that admits hosts to them; likewise a builder's
  `run` records, so `locket build` refuses a job no builder took until the log's host and a
  builder run a release with jobs.

In flight, the credential's relay:

| Release | Does |
|---|---|
| This | Reads a `Declaration` stating its relay (version 2) and writes version 1 |
| Next | `deploy` states the relay (`Declaration::with_relay`), publishes a relay change through the old relay and has `diff` wait on each host's `Status` on the new one; deletes `bin/locket/src/credentials.rs`, its `Remote`, and the `credential` change of `diff` |
| After | Reads version 2 alone and drops version 1's `Fields`/`First` |

## Release

1. The rapid gate, then the build gate: the package, clippy, every test with the compile-fail
   tests and doctests, and the module evaluations, in the sandbox.
2. Bump `version` in `nix/package.nix`, commit `chore: release <version>`, tag `v<version>`, push
   both.
3. In `~/code/infrastructure`: install the release's `locket`, then `locket diff` and
   `locket deploy`, and commit the lock it wrote.

