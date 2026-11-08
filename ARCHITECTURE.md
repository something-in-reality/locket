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
2. One root seed, held by the operator, derives every key: cluster, host, and the read keys for
   git. The fleet never holds the root seed or a cluster seed.
3. `belmont lock` resolves the pins, derives every endpoint id, places sealed secrets, and commits
   and pushes under the root's signature.
4. The builder fetches infra's main, accepts a head the root signed that descends from the last
   deployed commit, evaluates and builds each host's system, adds its closure to the object store,
   and appends one `Deploy` per host.
5. Object hosts are the durable store for blobs: closures, app artifacts and app data.
6. The log is one totally ordered store of records on one host, reached over iroh. It carries every
   system record and all app data.
7. Every host runs one belmont process on one endpoint, boots an image carrying its credential,
   follows the `deploy` topic for its own `Deploy`, installs the closure, switches to it, and
   appends `Status`.
8. The provisioner reconciles what the lock declares across APIs: git hosting, DNS, mail and cloud
   instances.
9. The operator reads any topic with `belmont read` and reaches any NixOS host with `belmont ssh`.
10. An app is `function(input) -> output` over log records, run by an apphost.

## Identity

- Seeds form one hierarchy, `Seed<Root>` → `Seed<Cluster>` → `Seed<Host>`, each a BLAKE3
  derivation of its parent by name. Every seed has one id, `Id<L>`: the public half of its ed25519
  endpoint key, typed by level, so a host's id cannot stand where the cluster's belongs. Every
  cluster derives from the root.
- A seed's bytes leave `identity` only inside a credential or a newly created root seed file.
- `belmont lock` computes every host's id and records them in the lock.
- A host has one endpoint, iroh's standard: its process binds it under the key the host seed
  derives, from the credential systemd hands it through one `LoadCredential=`, and serves every
  role the host holds on it.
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
  the cluster's ids, and the bootstrap topology: the id of the log's host, which the host's
  process reaches until its closure names one, and the ids of the object hosts, which cycle 6's
  install fetches the host's first closure from. Minting one takes the root seed.
  `Credential::read` reads one from a file, and `Credential::from_boot` from systemd's credentials
  directory.
- The credential is a plain file at the root of the host's ESP, `/boot/belmont`, which the host's
  unit loads with `LoadCredential=`. A stamped image holds the host seed in the clear, so it is
  written mode 0600 and never enters the nix store.
- Admission is membership, at the host's endpoint: its hook after the handshake admits the members
  its closure names and the cluster endpoint, and closes every other connection, for every
  protocol the host's router serves. A host on the generic image, whose topology is empty, admits
  only the cluster endpoint.
- iroh runs with n0's public relays and discovery.

## The lock

- `cluster.toml` is the declaration; `cluster.lock` holds resolutions only: the belmont commit,
  the nixpkgs pin (branch, revision and NAR hash), and the ids of the cluster and its hosts.
  `Declaration::open(dir)` reads both and returns one typed value, as Cargo reads `Cargo.toml` and
  `Cargo.lock`.
- `[cluster]` holds the nixpkgs branch and `state-version`, the NixOS release the hosts' state
  follows, which becomes `system.stateVersion`.
- Rust reads the declaration and walks the tree; nix parses neither.
- A role is a responsibility `cluster.toml` declares once, as a list of hosts under `[roles]`:
  `log = ["dev-3"]`. The log and the builder hold one host each, and object hosts are replicas,
  which the types state: `[roles]` reads into one host at most for the log and the builder and a
  list for objects, refusing a second host for either, and `Topology` holds the log's host's id,
  the builder's, the object hosts' ids, and the members. A host holding a role carries it out on
  its own endpoint. The enum is `lock::Role`, which strum derives from `lock::role::Inputs`, the
  inputs lock resolves for each role (the builder's repositories, read keys and platforms). A
  host's roles map from it, each with its inputs, and `Topology::roles` returns the roles a host
  holds. Adding a role is a variant of `Inputs` and a field of `Topology`.
- A `Host` holds what it resolves to: its name, id, location and platform, its roles with their
  inputs, and the modules, packages, users and files its selections compose.
- belmont's behaviour is defaults in code. A tunable, once one is needed, is declared in
  `cluster.toml`. infra configures NixOS.
- Verification is the commit signature plus coverage, which is exact: every declared host has an
  id, every id has a declaration, and every placed secret and read key has a sealed copy for each
  host that receives it.
- `belmont lock` resolves the nixpkgs branch through nix's prefetch. The belmont pin is the
  commit of the belmont that authored the lock.
- Git lives inside `lock`: gix over SSH through russh, keys in memory, and no `git` or `ssh`
  program. `Repository` holds gix's thread-safe handle, opened once, and names git's verbs:
  `commit`, `push`, `fetch`, `verify`. `fetch`, `push` and `Commit::tree` are async, and run gix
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
  so no other commit becomes belmont's. A tree leaves git only through `Commit::tree`, as nix's
  store models one: a `nix::FileSystemObject`, which the daemon adds as its NAR.
- Secrets are sealed at rest. `belmont secret` seals plaintext under the root seed with its source
  path as associated data, writing an `Intake` in a placement tree. One parser reads an intake's
  source and refuses every component but a plain name.
- `belmont lock` opens each intake and seals one copy per receiving host under that host's seed,
  with `[source, destination]` as associated data, at `clusters/<c>/secrets/<host>/<source>`. It
  seals the read keys to each builder host the same way, as the builder role's inputs. The host's
  process opens its host's copies with the seed its credential holds: placed files into tmpfs,
  and the builder's read keys in memory.

## Build

- A host's system is identified by its toplevel's store path. belmont computes no build hash.
- The remote is the truth, and the chain is typed: `Commit` → `Cluster` → `Derivation<T>` →
  `System` or `Image` → `Disk`, each value made only by the step before it.
  - `build::Cluster::new` takes a verified `Commit`, adds infra's tree at it to the store through
    the daemon, opens its declaration there, fetches belmont at the lock's pin with the read key,
    and adds belmont's tree. Both trees reach the store pinned by their NAR hashes, and evaluation
    reads them from there.
  - `Cluster` evaluates `system(host)`, `image(host)` and `generic_image(platform)` into a
    `nix::Derivation<T>`, whose `out_path` identifies the output before it is built.
  - `Derivation::build` realises the `T` through the daemon and roots it at its out-link: a
    `nix::System`, or a `build::Image`, which reads its ESP's bounds from systemd-repart's
    `repart-output.json` when it is built.
  - `Image::stamp` writes a `Disk`, the image holding the host's credential, and `Disk::pack`
    writes GCE's tarball.
- A host's platform is nixpkgs' `hostPlatform`: `nix::Platform`. A NixOS system is `nix::System`,
  its toplevel's store path, which records carry and switching takes.
- The flake exports the composition as `lib.compose host infra`. Every build evaluates it
  through one constant expression: the builder and `belmont build` alike. It reads infra one file
  at a time and no revision metadata, so a commit outside a host's selections leaves the host's
  store path unchanged. Evaluation is pure and refuses import-from-derivation.
- Rust resolves one host input per host, `build::Input`, and passes it as TOML on standard input,
  which `lib.compose` reads with `builtins.fromTOML`: the host's name, platform, nixpkgs pin and
  state version, its modules, packages, users and placed files, the cluster's topology, and on the
  builder's host the builder's repositories, sealed read keys and platforms. TOML has no null, so an
  absent field reads as `host.<field> or null`, and sealed bytes are base64. Nix derives nothing.
  The generic system is the composition of an input without a host, whose topology is empty.
- The host input is rendered into the host's closure as `services.belmont`'s input, which the
  host's process reads back as the same type. A membership change rebuilds every host.
- A host builds from the cluster's nixpkgs pin, and belmont's packages are the flake's
  `overlays.default` over that same package set.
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
  as infra holds it; the host's process writes each sealed copy's contents.
- A host boots the generic image for its architecture plus its credential, then converges. A
  host's own image (`belmont build --with-closure`) boots one of the first hosts into its own
  system. Another architecture builds through emulation, which runs the native derivations, so
  store paths agree.
- `nix` speaks to nix in two ways. `nix::Daemon` speaks nix's worker protocol 1.38 to the daemon
  that holds the store, over its socket or any stream `nix daemon --stdio` serves, and every store
  operation goes through it: adding a tree as its NAR, building, rooting, reading a closure's path
  info, and carrying a path between stores as its NAR. The `nix` command runs evaluation and the
  prefetch of nixpkgs' branch alone.
- Each operation holds the daemon's connection while it runs. An operation the daemon completes or
  refuses leaves the connection ready for the next; any other failure, or dropping the operation,
  closes it, and every later operation fails. The handshake records whether the daemon trusts the
  client, and adding a path without a signature takes that trust.
- Nix's structured log becomes `tracing`, from the daemon's activity, result and message frames
  and from evaluation's `--log-format internal-json` alike: activities as spans nested by parent,
  results and messages as events.

## The builder

- The builder role follows infra's main, level-triggered: each poll of infra's head and each
  change to the `Deploy` fold runs a pass over both, and a pass whose head and fold match the last
  completed one is skipped. A change to the fold runs a pass once the fold holds the builder's
  last append, and each poll runs one regardless, which covers a log wiped before the fold held
  it.

```rust
let commit = infra.verify(head, root, deploys.borrow().commit())?;
let cluster = Cluster::new(commit, &name, &belmont, &key, &mut daemon).await?;
for host in cluster.declaration().hosts() {
    let derivation = cluster.system(host).await?;
    if changed(&deploys.borrow(), host.id(), derivation.out_path()) {
        let system = derivation.build(&mut daemon, &roots.join(host.name().as_str())).await?;
        let closure = Closure::from(store.add(&system, &mut daemon).await?.hash());
        writer.append(&Deploy { host: host.id(), commit: commit.id(), system, closure }).await?;
    }
}
```

- The core is pure: `deploys` is the `Deploy` fold, `Deploys`, and `changed` looks up the system a
  host's newest `Deploy` names and compares it with the evaluated output path. A head that fails
  `verify` is refused: the builder logs it, and the pass decides nothing until the head moves.
- Its state lives in the host's state directory: infra's and belmont's bare repositories, one
  out-link per host as the GC root of its system, and the blob store, which holds each closure it
  adds until the log references it. The root's id and the cluster's name come from the
  credential, and the read keys open under the host's seed.
- Other platforms build through emulation: the host's module sets `boot.binfmt.emulatedSystems`
  for each platform the builder builds for beside its own.

## Object and closures

- A closure is one iroh-blobs hash sequence, `object::Closure`. Its first blob is the metadata:
  each store path's `nix::PathInfo` (store path, NAR hash, NAR size and references), a postcard
  `Format`, ordered so that references come first. One NAR blob per path follows, in the same
  order. Equal closures add as equal hash sequences, and closures that share a path share its
  blob.
- The trust chain is one path: the builder authors the `Deploy` over its authenticated log writer,
  the `Deploy` names the closure's hash, and BLAKE3 verifies every blob against it as it streams.
  The daemon recomputes each NAR's hash as it adds the path.
- `Closure::install` adds a closure to a host's store: it reads the metadata from an object host,
  and streams each NAR the store lacks from the object host into nix's daemon through
  `AddToStoreNar`, in order. Each path is a temporary root of the daemon's connection from before
  the store is asked for it, so the collector keeps every path a later path refers to. The host's
  process is root, which the daemon trusts to add a path without a signature. Converge calls it in
  cycle 6.
- The builder and object hosts run one blob store, `object::server::Store`, and one keep rule. A
  host runs the system of its newest successful `Status`, and only the hosts the topology names
  count: for each, the store holds the closure of its newest `Deploy` and the closure of its
  newest `Deploy` of the system it runs, and a host the topology drops holds nothing. The keep set
  is one pure function over the `Deploys` and `Statuses` folds and the topology, with no clock: a
  lookup per host.
- Each holder tags exactly the closures the keep set names, and iroh-blobs' collector takes every
  blob no tag holds. The builder holds what it added, so it serves first fetches and bootstrap;
  every holder fetches what the keep set names and it lacks from the other holders, and a disk
  without room for a closure refuses its fetch, which the next change to the log retries. The
  router's shutdown closes the store.
- Ordinary hosts keep no blob store: nix writes the only copy of each path into `/nix/store`. When
  no object host holds the closure yet, the fetch fails and converge retries on its next pass.
  Ordinary hosts fetch only from object hosts.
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
- The service, `log::server` behind the `server` feature, speaks irpc over iroh with postcard,
  mounted on the log's host's router. Every endpoint the host admits reads every topic, and a
  writer opens only if its author is among the topic's writers. A refusal is an access decision; a
  store failure ends the stream unanswered, and the client reopens or resubscribes. It stamps each
  record's author from the connection, and its time from its own clock, which holds or advances
  along offsets. The log's own host reaches it in process, as its own endpoint, through
  `Server::client`: an endpoint dials every other host's but not its own.
- The topic table is data, `log::Access`, each topic with the host ids that write it, and the `log`
  crate names no topic. The log's host derives it from the topology its closure carries and
  protocol's topic names: `deploy` is written by the builder's host, and `status` by every host. A
  closure that changes the topology restarts the log.
- Storage is one writer thread that batches the appends waiting for it, writes them, syncs once and
  answers each with its offset: group commit. A watch of the log's end, the offset the next append
  takes, wakes subscriptions, and on restart the counter resumes after the largest stored offset.
  A failed commit stops the writer, since fjall refuses every write after one: `Server::closed`
  completes, and the host's process exits so that systemd restarts it from the journal.
- The log holds every record.
- There are two system records: `Deploy { host, commit, system, closure }` from the builder and
  `Status { system, result }` from each host on a change of state. A `Status`'s host is its author,
  the host's own endpoint, which a `Deploy`'s `host` matches. A host runs the system of its newest
  successful `Status`.
- Records are serde types holding dependency types (`identity`'s `Id<Host>`, gix's `ObjectId`,
  nix's `System`, object's `Closure`), each a `Format`: the version, then postcard's encoding. A
  record with one version names itself alone, and a second version adds the enum of versions,
  whose first variant keeps the old bytes.
- Every consumer is a fold, `S: Default + Extend<Record<T>>`, plus pure decisions that read time
  only from records, so a recorded log replays to the same states and decisions. Golden tests
  replay a recorded log, under the topology it states, through the builder's `changed` and the
  blob store's keep set.
- Diagnostics go through journald. Every binary logs through `tracing-journald`, and one shipper
  per host forwards the journal to the diagnostic topic from a saved cursor, so nothing is dropped.
  The `log` crate has no tracing layer, and the log host ships to itself like any other host.
- The `log` crate's client is its one API: natively over irpc, inside a component over the
  imported WIT interface, which the apphost implements with the native client.
- Authorship is the authenticated connection. Signatures and hash chains wait until a need appears.

## Hosts

- Hosts are instructed only by the log. Converge is level-triggered: when the running system
  differs from the newest `Deploy`'s system, the host's process installs its closure, switches,
  and appends `Status`. Converge joins the process in cycle 6.
- Each NixOS host runs one belmont process, `belmont-nixos`, on one iroh endpoint, iroh's
  standard. Its endpoint key derives from the host seed, read from the credential `/boot/belmont`
  through one `LoadCredential=`. One `iroh::protocol::Router` mounts an ALPN handler for each role
  the host input gives the host: the log's server, and on the builder's and object hosts the blob
  store; the blob store's keep loop and the builder's loop run as tasks beside it.
- One read-only NixOS module, `services.belmont`, renders the host input as TOML, which the process
  reads with `--config`; compose alone sets it. The process keeps its state in the unit's
  `StateDirectory=`, `/var/lib/belmont`: the log's store, the blob store, and the builder's
  repositories and out-links.
- Every binary logs to journald, and the journal reaches the log through one shipper per host,
  in cycle 6.
- NixOS's own `nix.gc` collects `/nix`, and the host's process reads its watchdog interval from
  systemd.

## CLI and operator

- `belmont seed new` creates the root seed file, and `belmont seed keys` prints the keys to
  register. `belmont secret` seals a secret. `belmont lock` places sealed secrets, resolves,
  commits, signs and pushes. `belmont build` builds images, including
  `--with-closure`. `belmont read <topic> [--follow]` reads records and diagnostics.
  `belmont ssh <host>` opens a shell.
- `belmont ssh` follows iroh-ssh's model: an ALPN handler on the host's router forwards to the
  host's own sshd, the client is a `ProxyCommand`, `authorized_keys` holds the cluster endpoint's
  key in SSH form, and admission is the host endpoint's. It is built in cycle 7, on the iroh-ssh
  crate if it then supports iroh 1.0, and on its pattern otherwise. A session is a byte stream
  between two endpoints; the log carries records, never streams.
- The operator subscribes to every topic and appends none. Git moves the system.

## Provisioning

- The provisioner is rebuilt in its cycle, designed three times there. It is generic over APIs:
  git hosting, DNS, mail and cloud instances alike, each reconciled with the lock, level-triggered,
  and the spike's shape guides it. It emits diagnostics only; a new host proves itself by
  appending `Status`.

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
- **Noted:**
  - self-hosted relays;
  - the log's backup through archives in the object store.

## Code map

```
crates/identity/     seeds and ids, sealing, the credential, the persisted Format
crates/lock/         declaration, tree walk, resolutions, intakes, secret placement; git inside
crates/nix/          StorePath, Platform, System, PathInfo, FileSystemObject, typed derivations;
                     the daemon client; evaluation and prefetch; nix's structured log
crates/build/        Cluster, the host input, images and disks; nix/ exports lib.compose
crates/log/          the client; `server`: the irpc service over fjall
crates/object/       Closure, its format and install; `server`: the blob store
crates/protocol/     Deploy, Status
bin/cli/             belmont
bin/host/nixos/      belmont-nixos: the host's one process, its router, admission, roles and folds
```

- A boundary to an external tool lives inside its only consumer and becomes a crate once it has
  several: nix's daemon and command inside `nix`, git inside `lock`, sealing inside `identity`.
- Binary packages are `belmont-<name>`. Every crate or binary with nix has `nix/flake-module.nix`,
  plus `nix/module.nix` when it ships a NixOS module; `flake.nix` imports only those.

## Conventions

- **Types.** Parse, don't validate: invalid states are unrepresentable, and dependency types are
  used as they are. Standard traits (`FromStr`, `Display`, `From`, `TryFrom`, `Stream`) over
  bespoke methods. Modules export a few deep types, not a grab bag of functions, with types only
  where they carry a guarantee.
- **Dependencies.** belmont mirrors its dependencies' primitives, with gix's handles as the model:
  `Repository` holds gix's thread-safe handle and a verified `Commit<'repo>` borrows it, the log's
  service and the blob store are iroh protocol handlers, the daemon client names nix's own
  operations, and a spelling is stated once through `strum` and `serde_with`.
- **Names.** A value is named for its type, and an id for what it identifies. Where two values of
  one type meet, nix's words or a qualifier tell them apart: `drv_path` and `out_path`.
- **Formats.** TOML for configuration and input: `cluster.toml`, and the host input, which is the
  host's process's `--config`. Postcard on the wire and at rest: records, the credential, sealed
  blobs, keys, a closure's metadata. JSON appears only where nix speaks it. Every persisted value is
  a `Format`, which refuses a version newer than it reads, by number.
- **Errors.** One `thiserror` enum per crate, covering its failure modes: what was found, what was
  expected, the fix. Recurring refusals are typed variants.
- **Tests.** A unit test in a file whose logic warrants one, an integration test per unit, and a
  golden test per crate where a known answer exists, recorded logs replayed through each role's
  decisions among them. The store tests run `nix daemon --stdio` over a store in a temporary
  directory. The suite grows as crates compose. Tests of rebuilt code are replaced, not migrated.
- **Prose.** Comments state what code does, in concise technical English. Standard vocabulary
  only; full names over abbreviations; no em-dashes; no history, alternatives or negation-defined
  terms.
- **Workflow.** Each cycle is a design, a question round, a build, and a report. A cycle writes its
  crates anew from this document; earlier code is read for facts only. Cycles land on
  `main`, gated per crate (`check`, `clippy`, `test`, each `-p`); dependents stay red until their
  own cycle. Iterate in large steps with `cargo check`, and run the full gates once per landing.
  Conventional commits; one workspace semver (pre-1.0: a breaking change bumps the minor version).
