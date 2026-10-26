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
   deployed commit, evaluates and builds each host's system, and appends one `Deploy` per host.
5. Object hosts are the only durable store for blobs: closures, app artifacts and app data.
6. The log is one totally ordered store of records on one host, reached over iroh. It carries every
   system record and all app data.
7. Every host boots an image carrying its credential, follows the `deploy` topic for its own
   `Deploy`, realises the closure, switches to it, and appends `Status`.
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
- The root signs: `Seed<Root>::sign` makes git's SSH signature (SSHSIG, namespace `git`), and
  `Id<Root>::verify` checks one. The root's key alone has an SSH form, for signing and pushing.
- A read key is an ed25519 key the root derives by a repository's name (`infra`, `belmont`), one
  way, under its own context. `belmont seed keys --seed <path>` prints the root's public key and
  the two read keys', each labelled with its repository and access, for registering once.
- Sealing is `Seed::seal` and `Seed::open`: AES-256-SIV (RFC 5297) under a key derived from the
  seed. Equal inputs seal to equal bytes. Associated data is a list of parts, each an RFC 5297
  header, which binds a sealed file to its source and destination paths. A sealed blob is a
  `Sealed` value, parsed where the file is read.
- The credential holds the host seed and its contents: the cluster and host names, the root's and
  the cluster's ids, and the bootstrap topology (the log and object services' ids). Minting one
  takes the root seed. `Credential::read` reads one from a file, and `Credential::from_boot` from
  systemd's credentials directory.
- The credential is a plain file at the root of the host's ESP, `/boot/belmont`, which the daemon's
  unit loads with `LoadCredential=`. A stamped image holds the host seed in the clear, so it is
  written mode 0600 and never enters the nix store.
- Admission is membership. A host accepts connections only from the endpoint ids its closure names,
  plus the cluster endpoint. A host on the generic image accepts only the cluster endpoint.
- iroh runs with n0's public relays and discovery.

## The lock

- `cluster.toml` is the declaration; `cluster.lock` holds resolutions only: the belmont commit,
  the nixpkgs pin (branch, revision and NAR hash), and the ids of the cluster, its hosts and their
  services. `Declaration::open(dir)` reads both and returns one typed value, as Cargo reads
  `Cargo.toml` and `Cargo.lock`.
- `[cluster]` holds the nixpkgs branch and `state-version`, the NixOS release the hosts' state
  follows, which becomes `system.stateVersion`.
- Rust reads the declaration and walks the tree; nix parses neither.
- A role is a responsibility `cluster.toml` declares once, as a list of hosts under `[roles]`:
  `log = ["dev-3"]`. The log and the builder hold one host each, and object hosts are replicas.
  Each host holding a role runs its service, with the service's own `Id<Service>`. The enum is
  `lock::Role`, which strum derives from `lock::role::Inputs`, the inputs lock resolves for each
  role's service (the builder's repositories, read keys and platforms). Every structure past the
  declaration maps from it: a host's roles, each with its service's id and inputs, and `Topology`,
  each role's services plus the members. Adding a role is a variant of `Inputs`.
- A `Host` holds what it resolves to: its name, id, location and platform, its services by role,
  and the modules, packages, users and files its selections compose.
- belmont's behaviour is defaults in code. A tunable, once one is needed, is declared in
  `cluster.toml`. infra configures NixOS.
- Verification is the commit signature plus coverage, which is exact: every declared host and
  service has an id, every id has a declaration, and every placed secret and read key has a sealed
  copy for each host that receives it.
- `belmont lock` resolves the nixpkgs branch through nix's prefetch. The belmont pin is the
  commit of the belmont that authored the lock.
- Git lives inside `lock`: gix over SSH through russh, keys in memory, and no `git` or `ssh`
  program. `Repository` holds gix's thread-safe handle, opened once, and names git's verbs:
  `commit`, `push`, `fetch`, `verify`. `fetch`, `push` and `Commit::export` are async, and run gix
  on tokio's blocking pool through a clone of the handle. Each repository's url and SSH host key
  are declared in `cluster.toml` (`[repositories.infra]`, `[repositories.belmont]`).
- Infra changes are committed only by `belmont lock`, signed by the root. The root's key is
  infra's write deploy key, and each read key is a read-only deploy key on its repository.
- The builder fetches infra's main with the infra read key, and belmont at the pinned commit
  with the belmont read key, into repositories in its state directory. `Repository::verify`
  accepts a head only if the root signed it and it descends from the newest `Deploy`'s commit, and
  returns it as a `Commit<'repo>`, a handle borrowing its repository as `gix::Commit<'repo>` does;
  otherwise the builder refuses, logs a diagnostic and waits. belmont needs no signature: the signed
  lock pins its commit, and `Commit::belmont` reads that pin from the verified commit's own tree,
  so no other commit becomes belmont's. A tree leaves git only through `Commit::export`.
- Secrets are sealed at rest. `belmont secret` seals plaintext under the root seed with its source
  path as associated data, writing an `Intake` in a placement tree. One parser reads an intake's
  source and refuses every component but a plain name.
- `belmont lock` opens each intake and seals one copy per receiving host under that host's seed,
  with `[source, destination]` as associated data, at `clusters/<c>/secrets/<host>/<source>`. It
  seals the read keys to each builder host the same way, as the builder role's inputs. The daemon
  opens its host's copies: placed files into tmpfs, role inputs into their unit only through
  `LoadCredential=`.

## Build

- A host's system is identified by its toplevel's store path. belmont computes no build hash.
- The remote is the truth, and the chain is typed: `Commit` → `Cluster` → `Derivation<T>` →
  `System` or `Image` → `Disk`, each value made only by the step before it.
  - `build::Cluster::new` takes a verified `Commit`, exports infra's tree at it, opens its
    declaration, fetches belmont at the lock's pin with the read key, and exports belmont's tree.
    Both trees reach the store pinned by their NAR hashes, and evaluation reads them from there.
  - `Cluster` evaluates `system(host)`, `image(host)` and `generic_image(platform)` into a
    `nix::Derivation<T>`, whose `out_path` identifies the output before it is built.
  - `Derivation::build` produces the `T`, which implements `nix::Output`: a `nix::System`, or a
    `build::Image`, which reads its ESP's bounds from systemd-repart's `repart-output.json` when it
    is built.
  - `Image::stamp` writes a `Disk`, the image holding the host's credential, and `Disk::pack`
    writes GCE's tarball.
- A host's platform is nixpkgs' `hostPlatform`: `nix::Platform`. A NixOS system is `nix::System`,
  its toplevel's store path, which records carry and switching takes.
- The flake exports the composition as `lib.compose host infra`. Every build evaluates it
  through one constant expression: the builder and `belmont build` alike. It reads infra one file
  at a time and no revision metadata, so a commit outside a host's selections leaves the host's
  store path unchanged. Evaluation is pure and refuses import-from-derivation.
- Rust resolves one host input per host and passes it as TOML on standard input, which
  `lib.compose` reads with `builtins.fromTOML`: the host's name, platform, nixpkgs pin and state
  version, its modules, packages, users and placed files, its services by role, and on the log's
  host the log's access table. TOML has no null, so an absent field reads as
  `host.<field> or null`, and sealed bytes are base64. Nix derives nothing. The generic system is
  the composition of an input without a host.
- A host builds from the cluster's nixpkgs pin, and belmont's packages are the flake's
  `overlays.default` over that same package set.
- The builder evaluates a host, compares its toplevel with the newest `Deploy`'s, and builds only
  on a difference. `Derivation::build` realises the evaluated derivation, so the built path is the
  evaluated one.
- Each service's input is rendered into its host's closure: the log's access table on the log's
  host, and the topology the daemon reads on every host: the log host, the object hosts, the
  builder and the member endpoint ids. A membership change rebuilds every host.
- Hosts boot as NixOS machines: systemd-boot keeps the newest four generations on the ESP, converge
  switches and installs each one, and a reboot returns to the converged system. `nix.gc` collects
  generations older than a week, daily, so the ESP and `/nix` stay bounded.
- An image is a composed system's own `system.build.image`, from nixpkgs `image.repart`: an ESP
  holding systemd-boot and the system's generation, and one ext4 pool holding the closure and the
  registration its first boot loads. Rust copies an image and writes only the credential into its
  ESP. Stamping and packing write beside their destination and persist without clobbering, at mode
  0600. `build` owns every transformation of a raw image, GCE's `disk.raw` tarball included; the
  provisioner and the CLI only upload and write images.
- `filesystem.nix` declares a tmpfs root, the ESP at `/boot`, and the pool, which the initrd's
  systemd-repart grows to fill its disk at each boot. `/nix`, `/var` and `/etc/machine-id` come
  from the pool. tmpfiles creates the directories of every placed file and links each file placed
  as infra holds it; the daemon writes each sealed copy's contents.
- A host boots the generic image for its architecture plus its credential, then converges. A
  host's own image (`belmont build --with-closure`) boots one of the first hosts into its own
  system. Another architecture builds through emulation, which runs the native derivations, so
  store paths agree.
- Nix's structured log (`--log-format internal-json`) becomes `tracing`: activities as spans
  nested by parent, results and messages as events.

## Object and substitution

- A closure is one iroh-blobs hash sequence whose first blob is its metadata (each store path's
  narinfo), in the layout of iroh-blobs' `Collection`. Path information travels with the bytes.
- The keep rule for blobs is decided in cycle 5's retention pass. Kept blobs are named iroh-blobs
  tags, and iroh-blobs' GC collects the rest.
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
}

impl<T: Payload> Writer<T> {
    pub async fn append(&mut self, payload: &T) -> Result<Offset>;
}

pub struct Record<T> {
    pub offset: Offset,
    pub time: Timestamp,
    pub author: EndpointId,
    pub payload: T,
}
```

- A writer is the capability. `Log::writer` is authorized once, when it opens, and a reconnect
  reopens it and checks it again; appends carry no topic. `Writer::append` returns the payload's
  offset, at least once: a client sends an append whose answer it lost again, so a payload may be
  stored twice, and a fold's `S` must extend idempotently. An append dropped before its answer
  leaves the next append to reopen the writer.
- One global sequence of offsets spans every topic. Each topic is a fjall keyspace keyed by the
  big-endian offset, so a topic's offsets have gaps, and a reader of several topics merges them by
  offset into one order. There are no filters: each consumer keeps what it needs.
- `Log::subscribe` yields a topic's history from an offset, then live records, for `--follow`. It
  resumes after its last record across reconnects. The log mints an id at creation, and a
  subscription ends with an error when the log answering is another: the log was wiped.
- `Log::fold` folds the history within its own future and resolves once it is folded, so its
  receiver holds only complete values. One task then extends it with live records until every
  receiver is dropped, and a wipe refolds from `S::default()`. The catch-up marker that ends the
  history lives only on the wire, and follows the records below the log's end as the subscription
  opens.
- The service, `log::server` behind the `server` feature, speaks irpc over iroh with postcard. It
  admits the cluster's members and the cluster endpoint as a connection opens and closes every
  other, every admitted endpoint reads every topic, and a writer opens only if its author is among
  the topic's writers. A refusal is an access decision; a store failure ends the stream
  unanswered, and the client reopens or resubscribes. It stamps each record's author from the
  connection, and its time from its own clock, which holds or advances along offsets.
- The topic table is data, `log::Access`, and the `log` crate names no topic. build resolves it
  during evaluation from the lock and protocol's topic names: `deploy` is written by the builder's
  services, and `status` by every host. The log's module renders it into the closure as
  `belmont-log`'s input, so what the log enforces is readable in its closure, and a closure that
  changes the table restarts the log.
- Storage is one writer thread that batches the appends waiting for it, writes them, syncs once and
  answers each with its offset: group commit. A watch of the log's end, the offset the next append
  takes, wakes subscriptions, and on restart the counter resumes after the largest stored offset.
  A failed commit stops the writer, since fjall refuses every write after one: `Server::closed`
  completes, and `belmont-log` exits so that systemd restarts it from the journal.
- The log holds every record. Retention gets its own pass in cycle 5's design: compaction,
  archives in the object store that back the log up, and the keep rule blobs share.
- There are two system records: `Deploy { host, commit, system }` from the builder and
  `Status { system, result }` from each host on a change of state. A `Status`'s host is its author,
  the host's own endpoint, which a `Deploy`'s `host` matches. `closure` joins `Deploy` in cycle 5,
  typed by the object crate.
- Records are serde types holding dependency types (`identity`'s `Id<Host>`, gix's `ObjectId`,
  nix's `System`), each a `Format`: the version, then postcard's encoding. A record with one version names itself
  alone, and a second version adds the enum of versions, whose first variant keeps the old bytes.
- Diagnostics go through journald. Every binary logs through `tracing-journald`, and one shipper
  per host forwards the journal to the diagnostic topic from a saved cursor, so nothing is dropped.
  The `log` crate has no tracing layer, and the log host ships to itself like any other host.
- The `log` crate's client is its one API: natively over irpc, inside a component over the
  imported WIT interface, which the apphost implements with the native client.
- Authorship is the authenticated connection. Signatures and hash chains wait until a need appears.

## Hosts

- Hosts are instructed only by the log. Converge is level-triggered: when the running system
  differs from the newest `Deploy`'s system, the daemon realises it, switches, and appends
  `Status`.
- One binary per service, each its own systemd unit. The daemon converges the host and delivers
  service keys and inputs: it writes each service's endpoint key, a `Format`, to
  `/run/belmont/keys/<role>`, and the service's unit loads it with `LoadCredential=` as
  `endpoint-key`.
- Each service's NixOS module renders its input as TOML, which its binary reads with `--config`.
  belmont's module options are read-only, and compose alone sets them. `services.belmont-log`
  keeps its store in its unit's `StateDirectory=`.
- Every binary logs to journald, and the journal reaches the log through one shipper per host,
  in cycle 6.
- NixOS's own `nix.gc` collects `/nix`, and the daemon reads its watchdog interval from systemd.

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

## Later

- **Primary:**
  - embedded hosts, as `[embedded.hosts]` beside `[nixos.hosts]`;
  - darwin hosts, as `[darwin.hosts]`, built from fragments' `system` modules;
  - apps and app-services;
  - replication of the log, as openraft over iroh, whose index the global offset becomes.
- **Noted:** self-hosted relays.

## Code map

```
crates/identity/     seeds and ids, sealing, the credential, the persisted Format
crates/lock/         declaration, tree walk, resolutions, intakes, secret placement; git inside
crates/nix/          StorePath, Platform, System, typed derivations; add, evaluate, build, closure,
                     prefetch; nix's structured log; subprocesses
crates/build/        Cluster, the host input, images and disks; nix/ exports lib.compose
crates/log/          the client; `server`: the irpc service over fjall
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
  bespoke methods. Modules export a few deep types, not a grab bag of functions, with types only
  where they carry a guarantee.
- **Dependencies.** belmont mirrors its dependencies' primitives, with gix's handles as the model:
  `Repository` holds gix's thread-safe handle and a verified `Commit<'repo>` borrows it, the log's
  service is an iroh protocol handler, and a spelling is stated once through `strum` and
  `serde_with`.
- **Names.** A value is named for its type, and an id for what it identifies. Where two values of
  one type meet, nix's words or a qualifier tell them apart: `drv_path` and `out_path`.
- **Formats.** TOML for configuration and service input: `cluster.toml`, the host input, and each
  service's `--config`. Postcard on the wire and at rest: records, the credential, sealed blobs,
  keys. JSON appears only where nix speaks it. Every persisted value is a `Format`, which refuses a
  version newer than it reads, by number.
- **Errors.** One `thiserror` enum per crate, covering its failure modes: what was found, what was
  expected, the fix. Recurring refusals are typed variants.
- **Tests.** A unit test in a file whose logic warrants one, an integration test per unit, and a
  golden test per crate where a known answer exists. The suite grows as crates compose. Tests of
  rebuilt code are replaced, not migrated.
- **Prose.** Comments state what code does, in concise technical English. Standard vocabulary
  only; full names over abbreviations; no em-dashes; no history, alternatives or negation-defined
  terms.
- **Workflow.** Each cycle is a design, a question round, a build, and a report. A cycle writes its
  crates anew from this document; earlier code is read for facts only. Cycles land on
  `main`, gated per crate (`check`, `clippy`, `test`, each `-p`); dependents stay red until their
  own cycle. Iterate in large steps with `cargo check`, and run the full gates once per landing.
  Conventional commits; one workspace semver (pre-1.0: a breaking change bumps the minor version).
