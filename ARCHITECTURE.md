# Architecture

belmont builds and runs clusters of NixOS hosts from a declaration in a git repository. A cluster
converges on what its repository declares: a builder turns each revision into systems, a log
records what each host should run and what it does run, and every host moves itself to the system
its log names. Apps run as WebAssembly components over the same log.

This document is the design. Crates are built to it cycle by cycle.

## The system

1. The infra repository declares a cluster: its hosts, each host's module selections and placed
   files, its sealed secrets, and which hosts hold which roles (log, object, builder, provisioner,
   apphost).
2. One root seed, held by the operator, derives every key: cluster, host, service, and the read
   keys for git. The fleet never holds the root seed or a cluster seed.
3. `belmont lock` resolves the pins, derives every endpoint id, places sealed secrets, and commits
   and pushes under the root's signature.
4. The builder fetches infra's main, accepts a head the root signed that descends from the last
   deployed revision, evaluates and builds each host's system, and appends one `Deploy` per host.
5. Object hosts are the only durable store for blobs: closures, app artifacts and app data.
6. The log is one totally ordered store of records on one host, reached over iroh. It carries every
   system record and all app data.
7. Every host boots an image carrying its credential, subscribes to its `Deploy`, realises the
   closure, switches to it, and appends `Status`.
8. The provisioner creates and destroys cloud instances to match the lock.
9. The operator reads any topic with `belmont read` and reaches any NixOS host with `belmont ssh`.
10. An app is `function(input) -> output` over log records, run by an apphost.

## Identity

- Seeds form one hierarchy, `Seed<Root>` → `Seed<Cluster>` → `Seed<Host>` → `Seed<Service>`, each
  a BLAKE3 derivation of its parent by name. Every seed has one id, `Id<L>`: the public half of its
  ed25519 endpoint key, typed by level, so a host's id cannot stand where the cluster's belongs.
  Every cluster derives from the root.
- A seed's bytes leave `identity` only inside a credential or a newly created root seed file.
- `belmont lock` computes every host's and every service's id and records them in the lock.
- At boot the daemon derives each service's endpoint key from the host seed, and systemd hands each
  unit only its own key through `LoadCredential=`. A service never holds a seed.
- `belmont seed new <path>` creates the root seed file (mode 0600, never overwriting). The CLI
  takes it as `--seed <path>` and derives the cluster seed per invocation. The operator's endpoint
  is the cluster's.
- The root signs: `Seed::sign` makes git's SSH signature (SSHSIG, namespace `git`) and `Id::verify`
  checks one. Only the root's key has an SSH form for signing and pushing.
- A read key is an ed25519 key the root derives by a repository's name (`infra`, `belmont`), one
  way, under its own context. `belmont seed keys --seed <path>` prints the root's public key and
  the two read keys', each labelled with its repository and access, for registering once.
- Sealing is `Seed::seal` and `Seed::open`: AES-256-SIV (RFC 5297) under a key derived from the
  seed. Equal inputs seal to equal bytes. Associated data is a list of parts, each an RFC 5297
  header, which binds a sealed file to its source and destination paths. A sealed blob is a
  `Sealed` value, parsed where the file is read.
- The credential is a postcard enum, `Credential::V1 { .. }`: the host seed, the cluster and host
  names, the root's and the cluster's ids, and the bootstrap topology (the log and object
  services' ids). Minting one takes the root seed. Every persisted format refuses an unknown
  version by name.
- The credential is a plain file at the root of the host's ESP, `/boot/belmont`, which the daemon's
  unit loads with `LoadCredential=`. A stamped image holds the host seed in the clear, so it is
  written mode 0600 and never enters the nix store.
- Admission is membership. A host accepts connections only from the endpoint ids its closure names,
  plus the cluster endpoint. A host on the generic image accepts only the cluster endpoint.
- iroh runs with n0's public relays and discovery.

## The lock

- `cluster.toml` is the declaration; `cluster.lock` holds resolutions only: the belmont revision,
  the nixpkgs pin (branch, revision and NAR hash), and the ids of the cluster, its hosts and their
  services. `Declaration::open(dir)` reads both and returns one typed value, as Cargo reads
  `Cargo.toml` and `Cargo.lock`.
- Rust reads the declaration and walks the tree; nix parses neither.
- A role is a responsibility `cluster.toml` declares once (`[roles]`: log, object, builder). Each
  host holding a role runs its service, with the service's own `Id<Service>`. The enum is
  `lock::Role`.
- Verification is the commit signature plus coverage, which is exact: every declared host and
  service has an id, every id has a declaration, and every placed secret and read key has a sealed
  copy for each host that receives it.
- `belmont lock` resolves the nixpkgs branch through nix's prefetch. The belmont pin is the
  revision of the belmont that authored the lock.
- Git lives inside `lock`: gix over SSH through russh, keys in memory, and no `git` or `ssh`
  program. `Repository` names git's verbs: `commit`, `push`, `fetch`, `verify`. Each repository's
  url and SSH host key are declared in `cluster.toml` (`[repositories.infra]`,
  `[repositories.belmont]`).
- Infra changes are committed only by `belmont lock`, signed by the root. The root's key is
  infra's write deploy key, and each read key is a read-only deploy key on its repository.
- The builder fetches infra's main with the infra read key, and belmont at the pinned revision
  with the belmont read key, into repositories in its state directory. It accepts a head only if
  the root signed it and it descends from the newest `Deploy`'s revision; otherwise it refuses,
  logs a diagnostic and waits. belmont needs no signature: the signed lock pins its commit.
- Secrets are sealed at rest. `belmont secret` seals plaintext under the root seed with its source
  path as associated data, writing a `.secret` intake in a placement tree.
- `belmont lock` opens each intake and seals one copy per receiving host under that host's seed,
  with `[source, destination]` as associated data, at `clusters/<c>/secrets/<host>/<source>`. It
  seals the read keys to each builder host the same way, as the builder role's inputs. The daemon
  opens its host's copies: placed files into tmpfs, role inputs into their unit only through
  `LoadCredential=`.

## Build

- A host's system is identified by its toplevel's store path. belmont computes no build hash.
- The remote is the truth. belmont fetches and verifies the remote's commits, exports each tree
  with gix and adds it to the store. Nix reads belmont's tree at the lock's revision and infra's
  tree, each a store path pinned by its hash, and the host's document as an argument. Evaluation is
  pure, and no git runs in the build.
- The flake exports the composition as `lib.compose document infra`. Every build evaluates it
  through one constant expression: the builder and `belmont build` alike. It reads infra one file
  at a time and no revision metadata, so a commit outside a host's selections leaves the host's
  store path unchanged.
- Rust resolves one document per host: its system, nixpkgs pin, modules, packages, placed files,
  users, roles and topology. Nix derives nothing. The generic system is the composition of a
  document without a host.
- A host builds from the cluster's nixpkgs pin, and belmont's packages are the flake's
  `overlays.default` over that same package set.
- The builder evaluates a host, compares its toplevel with the newest `Deploy`'s, and builds only
  on a difference. `nix::build` realises the evaluated derivation, so the built path is the
  evaluated one.
- The runtime topology is rendered into the closure: the log host, the object hosts, the builder
  and the member endpoint ids. A membership change rebuilds every host.
- Hosts boot as NixOS machines: systemd-boot keeps the generations, converge switches and installs
  each one, and a reboot returns to the converged system.
- An image is a composed system's own `system.build.image`, from nixpkgs `image.repart`: an ESP
  holding systemd-boot and the system's generation, and one ext4 pool holding the closure and the
  registration its first boot loads. Rust copies an image and writes only the credential into its
  ESP. `build` owns every transformation of a raw image, GCE's `disk.raw` tarball included; the
  provisioner and the CLI only upload and write images.
- `filesystem.nix` declares a tmpfs root, the ESP at `/boot`, and the pool, which the initrd's
  systemd-repart grows to fill its disk at each boot. `/nix`, `/var` and `/etc/machine-id` come
  from the pool.
- A host boots the generic image for its architecture plus its credential, then converges. A
  host's own image (`belmont build --with-closure`) boots one of the first hosts into its own
  system. Another architecture builds through emulation, which runs the native derivations, so
  store paths agree.
- Nix's structured log (`--log-format internal-json`) becomes `tracing`: activities as spans
  nested by parent, results and messages as events.

## Object and substitution

- A closure is one iroh-blobs hash sequence whose first blob is its metadata (each store path's
  narinfo), in the layout of iroh-blobs' `Collection`. Path information travels with the bytes.
- Object hosts keep every blob a live record names, plus superseded ones within grace, measured
  from the superseding record's log time. Kept blobs are named iroh-blobs tags, and iroh-blobs'
  GC collects the rest.
- The builder is a cache: it keeps each host's newest closure. Object hosts fetch new closures from
  the builder.
- Ordinary hosts keep no blob store. A read-through substituter on loopback answers nix from the
  closure's metadata blob and streams each NAR from an object host, BLAKE3-verified; nix writes the
  only copy into `/nix/store`. When no object host holds the closure yet, the fetch fails and
  converge retries on its next pass. Ordinary hosts fetch only from object hosts.
- Topology comes only from artifacts derived from the lock: the credential before a host's first
  switch, the closure after it. Records never carry location.

## The log

```rust
impl Log {
    pub async fn append<T: Payload>(&self, payload: &T) -> Result<Offset>;
    pub fn subscribe<T: Payload>(&self, filter: Filter<T>) -> impl Stream<Item = Result<Item<T>>>;
}

pub enum Item<T> {
    Record(Record<T>),
    CaughtUp,
    Reset,
}

pub struct Record<T> {
    pub offset: Offset,
    pub time: Time,
    pub author: EndpointId,
    pub payload: T,
}
```

- A subscription reads from an offset, optionally filtered by a record's key (a `Deploy` or a
  `Status` by host). It yields the history, one `CaughtUp` once it has read everything that existed
  when it subscribed, then live records. `Reset` says the log was wiped: drop state and refold from
  what follows. The client resumes after a reconnect on its own.
- The log service speaks irpc over iroh, with postcard. It stamps each record's author from the
  connection's endpoint id and its time from the log's clock, and authorizes each (author, topic)
  pair against a table rendered into its closure from the lock.
- fjall is the engine: one keyspace per topic, offsets as big-endian keys dense from zero, and
  group commit. System topics never expire; the diagnostics topic uses fjall's FIFO strategy. The
  log keeps every record; folds live in consumers.
- There are two system records: `Deploy { host, revision, store_path, closure }` from the builder
  and `Status { store_path, outcome }` from each host on a change of state. Everything else is a
  diagnostic: every binary installs a `tracing` layer that appends its events.
- Records are serde types encoded with postcard, holding dependency types (`EndpointId`, iroh's
  `Hash`, gix's `ObjectId`, nix's `StorePath`). A changed record becomes a versioned enum, upgraded
  on read. Every persisted belmont format follows the same rule.
- The `log` crate's client is its one API: natively over irpc, inside a component over the
  imported WIT interface, which the apphost implements with the native client.
- One log host; replication comes later, as openraft over iroh.

## Hosts

- Hosts are instructed only by the log. Converge is level-triggered: when the running system
  differs from the newest `Deploy`'s store path, the daemon realises it, switches, and appends
  `Status`.
- One binary per service, each its own systemd unit. The daemon converges the host and delivers
  service keys and inputs.
- NixOS's own `nix.gc` collects `/nix`. NixOS modules pass configuration to each binary directly,
  and the daemon reads its watchdog interval from systemd.

## CLI and operator

- `belmont seed new` creates the root seed file, and `belmont seed keys` prints the keys to
  register. `belmont secret` seals a secret. `belmont lock` places sealed secrets, resolves,
  commits, signs and pushes. `belmont build` builds images, including
  `--with-closure`. `belmont read <topic> [--follow]` reads records and diagnostics.
  `belmont ssh <host>` opens a shell.
- `ssh` is a Rust SSH server (russh) on every NixOS host behind an iroh ALPN, authenticated by the
  handshake and usable as a `ProxyCommand`. The cluster endpoint may log in as any user the lock
  places. A session is a byte stream between two endpoints; the log carries records, never
  streams.
- The operator subscribes to every topic and appends none. Git moves the system.

## Provisioning

- `belmont-provisioner` reads the lock at remote main and reconciles GCP instances with
  google-cloud-rust, level-triggered. It destroys instances the lock no longer declares, touching
  only those labelled with the cluster and host names. It emits diagnostics only; a new host proves
  itself by appending `Status`. Its GCP credentials are a role input.

## Runtime

- An app is `function(input) -> output`; replaying its input reproduces its state, and it reads
  time from its records.
- WIT types are the schema. An app's world declares what it appends and subscribes to;
  compatibility is checked as component types before deploy, and topics and permissions derive
  from placed worlds.
- Apps speak WASI. The apphost adapts `wasi:messaging` (or `belmont:log` where it lacks offsets and
  replay) and `wasi:logging` onto the native log client. Apps have no endpoint: the apphost vouches
  for them, and the topic identifies the app.
- A projection is an app that folds the log and appends its outputs. Snapshots are keyed by app
  version and offset; topics feeding stateful apps keep their history.

## Code map

```
crates/identity/     seeds and ids, sealing, the credential
crates/lock/         declaration, tree walk, resolutions, secret placement; git inside
crates/nix/          StorePath, narinfo; add, evaluate, build, realise, switch; the log; subprocesses
crates/build/        the per-host document, flake evaluation, images; nix/ exports lib.compose
crates/log/          client and tracing layer; `server`: irpc service and fjall; wit/
crates/object/       closure format and substituter; `server`: blob store and keep rule
crates/protocol/     Deploy, Status
bin/cli/             belmont
bin/host/nixos/      belmont-nixos: converge, switch, secrets, service keys
bin/services/        belmont-log, belmont-object, belmont-builder, belmont-provisioner, belmont-apphost
```

- A boundary to an external tool lives inside its only consumer and becomes a crate once it has
  several: subprocesses inside `nix`, git inside `lock`, sealing inside `identity`.
- Binary packages are `belmont-<name>`. Every crate or binary with nix has `nix/flake-module.nix`,
  plus `nix/module.nix` when it ships a NixOS module; `flake.nix` imports only those.

## Conventions

- **Types.** Parse, don't validate: invalid states are unrepresentable, and dependency types are
  used as they are. Standard traits (`FromStr`, `Display`, `From`, `TryFrom`, `Stream`) over
  bespoke methods. Modules export a few deep types, not a grab bag of functions.
- **Errors.** One `thiserror` enum per crate, covering its failure modes: what was found, what was
  expected, the fix.
- **Tests.** Each cycle's design names what its crates guarantee, and the build proves each
  guarantee with the tool that fits: the type system, known-answer vectors, property tests
  (proptest, default configuration) where the input space matters, and an in-process cluster test
  for the behaviour the cycle delivers. Tests of rebuilt code are replaced, not migrated.
- **Prose.** Comments state what code does, in concise technical English. Standard vocabulary
  only; full names over abbreviations; no em-dashes; no history, alternatives or negation-defined
  terms.
- **Workflow.** Each cycle is a design, a question round, a build, and a report. A cycle writes its
  crates anew from this document; earlier code is read for facts only. Cycles land on
  `main`, gated per crate (`check`, `clippy`, `test`, each `-p`); dependents stay red until their
  own cycle. Iterate in large steps with `cargo check`, and run the full gates once per landing.
  Conventional commits; one workspace semver (pre-1.0: a breaking change bumps the minor version).
