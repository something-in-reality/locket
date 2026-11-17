# Architecture

belmont runs clusters of NixOS hosts from one declared directory. A builder turns each declaration
into systems, an object store holds what they are made of, a log records what every host should
run and does run, and each host moves itself to the system the log names. Hosts reach each other
over iroh, by name. Apps are WebAssembly components that are functions of the log.

This document is the design. Crates are built to it.

## The system

1. The infra directory declares a cluster: its hosts, each host's module selections and placed
   files, its sealed secrets, its roles, its apps and its provider accounts.
2. One root seed, held by the operator, derives every key: the cluster's and each host's.
3. `belmont lock` resolves the pins, derives every id, seals each secret to the hosts that read
   it, checks that every host evaluates, adds the directory to the nix store, serves its closure
   until an object host holds it, and appends a `Declaration` naming it and the cluster's
   topology.
4. Each builder follows the `declaration` topic, installs the declaration, has the belmont it
   pins evaluate the hosts this builder builds for, builds each system that changed, adds its
   closure to its blob store, and appends one `Deploy` per host.
5. Object hosts are the durable store for closures: declarations and systems.
6. The log is one totally ordered store of records on one host, reached over iroh.
7. Every host runs one belmont process on one endpoint. It boots an image carrying its
   credential, follows the `deploy` topic for its own `Deploy`, installs the closure, switches to
   it, and appends `Status`.
8. The provisioner follows the `declaration` topic and reconciles the provider accounts it
   declares: DNS records and a tunnel, derived from the apps that name a domain.
9. `belmont exec` runs a command or opens a session on any host. Sessions outlive their
   connection.
10. A user's home directory syncs between the hosts that select the user, local-first.
11. An app is `function(records) -> records` and HTTP responses, run by the hosts the declaration
    names.

Two layers follow from this. The declared layer is pinned: a system is exactly what its `Deploy`
names. The home layer is live: files a user edits, kept in step in the background.

A running host understands records and nothing else of a declaration. The files of a declaration
are read only by the belmont that declaration pins.

## Identity

- Seeds form one hierarchy, `Seed<Root>` → `Seed<Cluster>` → `Seed<Host>`, each a BLAKE3
  derivation of its parent by name. Every seed has one id, `Id<L>`: the public half of its ed25519
  endpoint key, typed by level.
- A seed's bytes leave `identity` only inside a credential or a newly created root seed file.
  A host holds its own seed. The root seed lives where the operator runs `belmont`, which may be
  a member.
- `Seed::derive_key` returns the 32-byte key a seed derives for a named purpose. A home document's
  keys, a tunnel's secret and the operator's endpoint keys are purpose keys; each consumer
  prefixes its purposes with its own name.
- A host has one endpoint, iroh's standard: its process binds it under the key its seed derives
  and serves every part on it.
- The operator's endpoints are a fixed set of keys the cluster seed derives. Each `belmont`
  process binds one that no other process on its machine holds, so several run at once.
- Sealing is `Seed::seal` and `Seed::open`: AES-256-SIV (RFC 5297) under a key the seed derives.
  Equal inputs seal to equal bytes. Associated data is a list of parts, which binds a sealed file
  to its source and destination.
- The credential holds the host seed, the cluster and host names, the cluster's id, and the
  bootstrap topology: the ids of the log's host, the object hosts and the operator's endpoints,
  which the host uses until it has read a `Declaration`. Minting one takes the root seed.
- The credential is a plain file at the root of the host's ESP, `/boot/belmont`, which the host's
  unit loads with `LoadCredential=`. The ESP mounts with `umask=0077`, and the credential never
  enters the nix store.
- Admission is membership, at the endpoint: the hook after the handshake admits the hosts and the
  operator's endpoints that the newest `Declaration` names, and closes every other connection,
  for every protocol the router serves.
- Authorship is the authenticated connection. The log stamps each record's author from it, and a
  topic admits only its writers. Records carry no signatures.
- iroh runs with n0's relays and discovery, and with mDNS on the local network.

## The declaration

- `cluster.toml` is the declaration; `cluster.lock` holds resolutions only: each pin and each id.
  `lock::Declaration::open(dir)` reads both and returns one typed value, as Cargo reads
  `Cargo.toml` and `Cargo.lock`. Rust reads the declaration and walks the tree; nix parses
  neither.

```toml
[cluster]
nixpkgs       = "nixos-unstable"
belmont       = "github:012-dev/belmont"
state-version = "26.11"

[roles]
log         = "server"
provisioner = "server"
object      = ["server"]
builder     = ["server", "dev"]

[nixos.hosts.server]
location     = "metal"
architecture = "x86_64"
features     = ["shell"]
settings     = ["base"]
users        = ["dyl"]

[apps.status]
source = "github:012-dev/belmont#status"
hosts  = ["server"]
domain = "status.example.dev"
```

- A role held by one host is a string, and a role held by several is a list, so the file states
  each role's cardinality and the types hold it: `log` and `provisioner` name one host, `object`
  names a set, and `builder` names an ordered list.
- A pin is a flake reference the lock resolves once, to a revision and a NAR hash, and keeps
  until its entry leaves `cluster.lock`: nixpkgs and each app's source.
- The belmont pin is the commit of the `belmont` that ran `lock`, fetched from where
  `[cluster] belmont` names. The belmont a declaration pins is therefore the belmont that parsed,
  resolved and checked it.
- A host's system is built by the first builder whose own platform is the host's, and by the
  first builder under emulation when there is none. The assignment is a function of the
  declaration, so every builder computes the same one.
- An app names its source, the hosts that run it, and optionally a domain. An app without a
  domain is reachable from the cluster's hosts only.
- Provider accounts are declared under `clusters/<name>/providers/<provider>/`, in the
  vocabulary of each provider's API. A provider's token is an intake beside its declaration,
  sealed to the provisioner's host.
- Secrets are sealed at rest. `belmont secret` seals plaintext under the root seed with its source
  path as associated data, writing an intake. `belmont lock` opens each intake and seals one copy
  per receiving host under that host's seed, at `clusters/<name>/secrets/<host>/<source>`. The
  host's process opens its copies into `/run/belmont`, a tmpfs, each owned by its user and
  readable by no one else, and each destination is a link to its opened copy.
- `belmont lock` reads the directory as it stands, leaving out what its ignore files exclude, and
  refuses a declaration that fails to parse, lacks a sealed copy or an id, or names a host that
  fails to evaluate. It writes `cluster.lock` and the sealed copies first. When the log's host or
  every object host is unreachable it stops there with an error and publishes nothing; a later
  `lock` publishes. Every `lock` that publishes appends a `Declaration`, changed or not. belmont
  uses no git.
- The operator edits infra in a home that syncs. The directory `lock` read is recorded relative
  to that home, and a file placed in that user's home links into it, so an edit is live on every
  host that holds the home, and a program may write its own configuration. Every other placed
  file links to its store copy.
- belmont's behaviour is defaults in code. A tunable, once one is needed, is declared in
  `cluster.toml`. infra configures NixOS.

## Build

- A host's system is identified by its toplevel's store path. belmont computes no build hash.
- The chain is typed: `lock::Declaration` → `Cluster` → `Derivation<T>` → `System` or `Image` →
  `Disk`, each value made only by the step before it.
  - `build::Cluster::new` opens the declaration of a cluster in a directory of the nix store and
    names belmont by its pin.
  - `Cluster` evaluates `system(host)`, `image(host)` and `generic_image(platform)` into a
    `nix::Derivation<T>`, whose `out_path` identifies the output before it is built.
  - `Derivation::build` realises the `T` through the daemon and roots it at its out-link.
  - `Image::stamp` writes a `Disk`, the image holding the host's credential.
- The belmont a declaration pins evaluates it. `belmont lock` and `belmont build` are that
  belmont. A builder builds the pinned belmont's `belmont-nixos` package, the binary every
  system's closure holds, and runs its `evaluate`, which prints the derivation of each host the
  builder builds for. The grammar, the tree walk, the host input and `lib.compose`
  are always one version's.
- The flake exports the composition as `lib.compose host infra`. Every evaluation goes through
  one constant expression. It reads infra one file at a time, so a change outside a host's
  selections leaves the host's store path unchanged. Evaluation is pure and refuses
  import-from-derivation.
- Rust resolves one host input per host, `build::Input`, and passes it as TOML on standard input,
  which `lib.compose` reads with `builtins.fromTOML`: the host's name, platform, pins and state
  version, its modules, packages, users and placed files, the apps it runs, and the inputs of the
  roles and users it holds. Nix derives nothing. The generic system is the composition of an
  input without a host.
- The host input is rendered into the host's closure as `services.belmont`'s input, which the
  host's process reads back as the same type. It holds what this host is, and nothing about the
  rest of the cluster: the topology reaches a host through the log, so adding a host rebuilds no
  other.
- An app's package builds to one file, its component. `lib.compose` builds each app a host runs
  from its pinned source, so a component is a store path in the host's closure, and a host's
  system and its apps cannot disagree.
- Hosts boot as NixOS machines: systemd-boot with boot counting keeps the newest generations on
  the ESP, and `belmont.service` is required by `boot-complete.target`, so a boot whose belmont
  process fails returns to the generation before. `nix.gc` collects old generations, so the ESP
  and `/nix` stay bounded.
- An image is a composed system's own `system.build.image`, from nixpkgs `image.repart`: an ESP
  holding systemd-boot and the system's generation, and one ext4 pool holding the closure and its
  nix database. Rust copies an image and writes only the credential into its ESP.
- `filesystem.nix` declares a tmpfs root, the ESP at `/boot`, and the pool, which the initrd's
  systemd-repart grows to fill its disk. `/nix`, `/var`, `/home` and `/etc/machine-id` come from
  the pool.
- A host boots the generic image for its architecture plus its credential, then converges. A host
  whose first closure no running host can build or serve boots its own image, which carries its
  closure: the log's host, an object host, and a builder that builds its own system.
  `belmont build <host>` decides which from the declaration, and builds through the local nix
  daemon and its remote builders.
- `nix` speaks to nix in two ways. `nix::Daemon` speaks nix's worker protocol to the daemon that
  holds the store, and every store operation goes through it. The `nix` command runs evaluation
  and prefetches pins.

## The object store

- A blob store is iroh-blobs. `object::server::Store` is the one store a host runs, on disk, and
  the store the operator's `belmont` holds in memory.
- A closure is one hash sequence, `object::Closure`: a metadata blob holding each store path's
  `nix::PathInfo`, references first, then one NAR blob per path. A declaration is published as
  the closure of its store path, and a system as the closure of its toplevel. Equal closures add
  as equal hash sequences, and closures that share a path share its blob.
- Blobs are pulled, never pushed: the store refuses a push request. A record's author serves the closure the record names until an
  object host holds it: `belmont lock` returns once one does, and a builder keeps what it built.
- A holder tags what it keeps before it fetches it, and fetches from the other holders and from
  the author of the record that names it. BLAKE3 verifies every blob as it streams.
- The keep set is one pure function of the folds and the topology, with no clock. An object host
  keeps the newest declaration's closure, and for each host the topology names, the closure of
  its newest successful `Deploy` and of the system it runs. A builder keeps the same for the
  hosts it builds for. iroh-blobs' collector takes every blob that no tag names and no home
  document protects.
- A host installs a closure only when its nix store lacks the closure's root. A holder installs
  from its own blob store; any other host streams each NAR from a holder into the daemon, each
  path a temporary root first. No host dials its own endpoint.

## The log

```rust
pub trait Payload: Format + Send + 'static {
    const TOPIC: &'static str;
}

impl Log {
    pub fn new(endpoint: Endpoint, log: EndpointId) -> Log;
    pub async fn writer<T: Payload>(&self) -> Result<Writer<T>>;
    pub fn subscribe<T: Payload>(&self, from: Offset) -> impl Stream<Item = Result<Record<T>>>;
    pub async fn fold<T: Payload, S>(&self) -> Result<watch::Receiver<S>>
    where
        S: Default + Extend<Record<T>> + Send + Sync + 'static;
    pub async fn history(&self, topic: &str, from: Offset) -> Result<Vec<Record<Vec<u8>>>>;
    pub fn follow(&self, topic: &str, from: Offset) -> impl Stream<Item = Result<Record<Vec<u8>>>>;
}

pub struct Record<T> {
    pub offset: Offset,
    pub time: Timestamp,
    pub author: EndpointId,
    pub payload: T,
}
```

- `history` and `follow` read a topic named at run time, each payload as stored: `belmont read`.
- A writer is the capability, authorized once when it opens. Appends are at least once, so a
  fold's `S` extends idempotently.
- One global sequence of offsets spans every topic. The log holds every record.
- The service speaks irpc over iroh with postcard, on fjall, with group commit. Every admitted
  endpoint reads every topic.
- There are four system records, each a `Format`:

| Record | Topic | Writers | Holds |
|---|---|---|---|
| `Declaration` | `declaration` | the operator's endpoints | `source`, `closure`, `belmont`, `topology` |
| `Deploy` | `deploy` | the builders | `host`, `declaration`, `result`: `system` and `closure`, or the error |
| `Status` | `status` | every host | `system`, `result` |
| `Provision` | `provision` | the provisioner | `declaration`, `result` |

- A `Declaration` names the store path of the published directory, its closure, the belmont pin,
  and the topology: each host's name and id, the hosts of each role, each app's hosts and domain,
  and the operator's endpoints. A `Deploy` and a `Provision` name their declaration by its offset.
- The newest `Declaration` is the cluster's declaration: the log's order is the only order. Every
  role's authority comes from it. The log's host derives its writer table, `log::Access`, from
  it, and before the first, from its credential. Every host derives admission and the set of
  holders from it. A host's closure decides only which parts the host runs.
- An app's topics are those under `app/<name>/`, written by the hosts that run the app.
- `protocol` owns the records, the topology, their folds and the pure decisions over them: the
  system each host should run, the keep set, and what a builder has yet to build. A fold keeps a
  host's `Deploy` from the newest declaration, so a late pass over an older one changes nothing.
- A record's format changes readers first. A fold logs and skips a record whose version is newer
  than it reads.
- Every consumer is a fold plus pure decisions that read time only from records, so a recorded
  log replays to the same decisions. Golden tests replay a recorded log through each decision.
- Diagnostics go to journald.

## The host process

- `belmont-nixos` is each NixOS host's one process. It reads the host input from `--config` and
  its credential from systemd, binds the host's endpoint, and composes its parts on one
  `iroh::protocol::Router` and one task set. The interface between `main` and a part is iroh's
  `ProtocolHandler` and a future; belmont adds no trait of its own.
- Every host runs converge, exec, the home sync and the HTTP listener. A host runs the log, the
  blob store, a builder, the provisioner and the component host when its input gives it that
  part.
- Converge is level-triggered and pure in its decision. When the system the host runs differs
  from the one its newest successful `Deploy` names, and the log holds no failed `Status` for
  that system newer than that `Deploy`, it installs the closure and starts the switch as a
  transient systemd unit. A new `Deploy` of the same system, which a repeated `belmont lock`
  brings, is therefore how a failed switch is tried again. The
  unit sets the system profile, switches, and waits a bound for the new process to confirm that
  it serves; a switch that fails or goes unconfirmed switches back to the generation before. The
  process appends `Status` when the system it runs, or a failed switch, is one the log does not
  yet hold.
- A builder's pass is a function of the newest `Declaration` and the `Deploy` fold: install the
  declaration, run the pinned evaluator, and for each host whose evaluated system differs from
  its `Deploy` for this declaration, build it, add its closure, and append `Deploy`. A failed
  build appends a `Deploy` that holds the error. A failed pass retries on a doubling backoff and
  appends again only when its result changes.
- The provisioner's pass is a function of the newest `Declaration`: install it, read the provider
  accounts it declares, add what the topology's apps derive, reconcile, and append `Provision`.
  It retries as a builder does. It runs the tunnel's connector as a child, with the tunnel id it
  observed and the secret its input holds.
- State lives in the unit's `StateDirectory=`. Every event goes to the journal. The process exits
  when a part fails, and systemd restarts it.

## Exec

- `belmont exec <host> -- <command>` runs the argument vector on the host in the user's home,
  with its input and output piped and its exit status returned. It ends with its connection.
- `belmont exec <host>` opens the user's login shell in a terminal as a session. A session
  outlives its connection: `belmont exec <host>` attaches to the most recently detached session
  when there is one and starts a new one otherwise. `belmont exec` alone lists each host's
  sessions.
- The wire is typed streams over one iroh connection: a request that starts a command or attaches
  a session, input and terminal sizes one way, output and the exit status the other. Exec answers
  the operator's endpoints only; there is no second authentication.
- A session runs as a unix user the host declares, or root: the client's own user name unless it
  names another, as `user@host`.
- shpool holds the sessions, as each user's own systemd service, so a terminal keeps its own
  scrollback and keys, and a session survives a restart of the host process.

## Home

- A user's home syncs between the hosts that select the user. Every host holds real files, edits
  are local, and changes travel in the background. A host that was away reconciles when it
  returns.
- A home is one iroh-docs document per user. Its key is a purpose key the cluster seed derives by
  the user's name, sealed to each host that selects the user; each host writes as its own author.
  The document's protocols answer only the user's other hosts.
- An entry's key is a path below the home, and its content is a version: a regular file's
  content hash, size and permission bits, a link's target, or a removal, with the file's time and
  a version vector over the hosts. File content is a blob in the host's store, which `home`
  fetches and protects from the collector.
- Each host writes the version it holds: its own edits, and its acknowledgement of a version it
  applied. A version that dominates the one a host holds applies to the disk. Two concurrent
  versions resolve the same way on every host: a present file over a removal, then the later
  time; the other is kept beside the path as `<name>.conflict-<host>`.
- One reconcile serves every cause: a file watcher's event, a remote entry, the start, and a
  periodic full pass, which is the backstop for whatever the live events miss.
- A host syncs the document with each of the user's other hosts by iroh-docs' set
  reconciliation: at the start, after every entry it writes, and with each full pass. A failed
  sync runs again after a doubling wait.
- What syncs is what the home's ignore file admits, `.belmontignore` at its root, in gitignore
  syntax, with every `.gitignore` below respected. Without that file nothing syncs. The
  destination of a sealed file never syncs.
- A selected user's whole home survives a reboot; the admitted part of it also exists on the
  user's other hosts.

## Apps

- An app is a WebAssembly component built to WASI 0.3. Its world is its whole interface: it
  exports the HTTP handler, it may import `belmont:log`, and it reaches nothing its world does
  not import. A component has no clock and no randomness unless it imports them.
- `belmont:log` reads a topic's records from an offset and appends to the app's own topics. An
  app's state is a fold of the records it reads, so replaying them reproduces it. Each request
  runs in a fresh instance.
- The component host is part of the host process on each host an app names. It loads each
  component from the closure and calls its handler for each request.
- Every host listens on loopback for HTTP and routes `<app>.localhost` to the app, in process
  when the host runs it and over iroh to the first host that does when not. An app is therefore
  reachable by name from every host of the cluster and from nowhere else.
- An app that names a domain is public: the provisioner routes the domain through the tunnel to
  its own host's listener, which routes it like any other request.
- The first app is `status`: it folds the system topics and serves what each host should run and
  does run.

## Provisioning

- A resource is one kind of object an API holds. A plan is pure: a declared object the API lacks
  is created, one whose declared fields differ is updated, and an owned object no declaration
  names is deleted when its kind prunes. A pass observes, plans, applies, observes again, and
  requires an empty plan.
- Clients are used as their maintainers intend: an SDK's models are the observed objects.
- The provisioner holds no state: its tokens are sealed role inputs, and the tunnel's secret is a
  purpose key the cluster seed derives, sealed to the provisioner's host.
- The first provider is Cloudflare: zones and their records, and one tunnel with its routes.

## CLI

```
belmont                    each host: declared, deployed, running
belmont lock               check, resolve, seal, publish
belmont build <host>       the image for a new machine
belmont exec [[<user>@]<host> [-- <command>]]
belmont read <topic> [--follow]
belmont secret <path>      seal a secret from standard input
belmont seed new           create the root seed
```

- The CLI finds the declaration in the current directory, or where `BELMONT_INFRA` names, and the
  root seed in belmont's configuration directory, or where `BELMONT_SEED` names. With one cluster
  declared it needs no cluster name, and `BELMONT_CLUSTER` names one otherwise.
- Each `belmont` process binds the first operator key no other process on its machine holds, by
  an exclusive lock on the key's file in the user's runtime directory.
- The operator appends `Declaration` and nothing else.

## Later

- darwin hosts, declared under `[darwin.hosts]` and composed from the same fragments. A darwin
  host is declared and is not a member: it runs no belmont process.
- Moving the log to another host.
- Home content on demand, over the document's download policy and a filesystem layer.
- A diagnostics topic fed from each host's journal.
- Replication of the log; self-hosted relays; embedded hosts; apps with long-lived state.

## Code map

```
crates/identity/     seeds and ids, purpose keys, sealing, the credential, the persisted Format
crates/nix/          store types, the daemon client, evaluation and prefetch, nix's structured log
crates/log/          the client; `server`: the irpc service over fjall
crates/object/       Closure; `server`: the blob store
crates/protocol/     the records, the topology, their folds, the keep set
crates/lock/         the declaration, the tree walk, resolutions, intakes, secret placement
crates/build/        Cluster, the host input, images and disks; nix/ exports lib.compose
crates/exec/         the exec protocol, its client, and `server`: commands and sessions
crates/home/         the home document and its directory
crates/apps/         the component host, `belmont:log`, the HTTP listener
crates/provision/    resources, the plan, the providers
apps/status/         the status app
bin/cli/             belmont
bin/host/nixos/      belmont-nixos: admission, the router, converge, the builder, the parts
```

- Dependencies point one way: `identity`, then `nix`, then `log` and `object`, then `protocol`,
  then `lock`, then `build`, then the binaries. `exec`, `home`, `apps` and `provision` depend on
  none of `lock` and `build`, and on each other not at all.
- A boundary to an external tool lives inside its only consumer: nix's daemon and command inside
  `nix`, sealing inside `identity`. A part of the host process deep enough to test alone is a
  crate with a `server` feature, as `log` and `object` are.
- Binary packages are `belmont` and `belmont-<name>`. Every crate or binary with nix has
  `nix/flake-module.nix`, plus `nix/module.nix` when it ships a NixOS module; `flake.nix` imports
  only those.

## Conventions

- **Types.** Parse, don't validate: invalid states are unrepresentable, and dependency types are
  used as they are. Standard traits (`FromStr`, `Display`, `From`, `TryFrom`, `Stream`) over
  bespoke methods. Modules export a few deep types, with types only where they carry a guarantee.
- **Dependencies.** belmont mirrors its dependencies' primitives: the log's service, the blob
  store and exec are iroh protocol handlers, the daemon client names nix's own operations, a home
  is an iroh-docs document, and a component is wasmtime's.
- **Names.** A value is named for its type, and an id for what it identifies. Standard vocabulary
  only; full names over abbreviations. Two types of one name are told apart by their paths:
  `lock::Declaration` is an opened directory, and `protocol::Declaration` the record naming a
  published one.
- **Formats.** TOML for configuration and input. Postcard on the wire and at rest. JSON only
  where nix or a provider's API speaks it. Every persisted value is a `Format`, which refuses a
  version newer than it reads.
- **Errors.** One `thiserror` enum per library crate: what was found, what was expected.
- **Lints.** `clippy::all` is denied; `unsafe_code` is forbidden.
- **Tests.** A unit test where logic warrants one, an integration test per crate over its real
  behaviour, a golden test for every persisted format and every pure decision, and one end-to-end
  test that boots a cluster of virtual machines from belmont's own images.
- **Prose.** Comments state what code does, in concise technical English, and are rewritten when
  the code changes. No history, alternatives or negation-defined terms.
- **Versions.** Conventional commits; one workspace semver (pre-1.0: a breaking change bumps the
  minor version).
