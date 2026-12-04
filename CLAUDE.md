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
3. It reads like what it stands on: nix's, NixOS's, iroh's, systemd's, OpenSSH's, WASI's and
   Rust's names and shapes, used as their maintainers intend.

State is derived: a system is a function of the locket's files, a host of the log, a decision of
the log's folds.

Locket has three layers, each written against the one beneath and nothing else:

| Layer | Is | Written against | Lives in |
|---|---|---|---|
| Core | The key, the declaration, each host's system, the network, the log and the blob store | nix, NixOS, systemd, iroh | `core/`, `bin/` |
| Module | A unit, a program on a host under its own key and grant; or a provider or driver `locket` links | The core: `client`, `provider`, the NixOS options below | `modules/` |
| App | A WebAssembly component | WASI alone | A repository of its own |

- The core depends on no module, a module on no other module, an app on nothing of locket.
- Deleting `modules/` leaves a core that builds, tests and deploys: the check `core`.

Three documents carry everything that crosses a boundary, and a fact travels in exactly one:

| Document | States | Written by | Read by |
|---|---|---|---|
| A host's system | Everything the host runs: its units' programs and their configuration | Evaluation | The host |
| The `Declaration`, a record | What every principal must know of the others: the topology, the units and their grants, each host's build, the relay | `deploy` | Every principal, from the log |
| The requirements | What the locket needs from outside itself: names, DNS records, ports, buckets, machines | Evaluation | Providers and drivers, in `deploy` |

A module's own configuration is in its host's system, and the core never reads it. What one
host's configuration takes from another's is taken in evaluation, through `systems`.

## Vocabulary

| Word | Meaning | In the code |
|---|---|---|
| locket | Hosts that share one log, and the file that states them. | `declaration::Locket`; `control::Declaration`, the log's record of one |
| host | A machine in a locket. | `Seed<Host>`, `declaration::Host` |
| chain | Several lockets under one key, one file each in `chain/`. | `Seed<Locket>` per locket |
| key | The one secret a person holds, `~/.config/locket/key` or `LOCKET_KEY`. | `Seed<Root>` |
| store host | A host of `[locket] store`: holds the log and the blob store; the first leads the log. | `control::Roles` |
| principal | An endpoint the locket admits: an operator, a host, a unit. | `control::admission::Principal` |
| operator | A `locket` process, admitted by the locket key's signature over its endpoint id. | `control::admission::operator` |
| unit | A systemd service of a host that joins the locket under its own key and grant. | `locket.units.<name>`; `control::Unit` |
| requirement | What a host needs from outside the locket. | `provider::Requirements`, gathered as `provider::Required` |
| provider, driver | What holds accounts outside the locket to the requirements; what makes the machines of one kind. | `provider::Provider`, `provider::Driver` |
| app | A WebAssembly component the unit `runner` runs. | `locket.runner.apps.<name>`; `runner::App` |
| edge | The host that sets `locket.gateway.enable`: the locket's public HTTPS and TCP, and its relay. | `modules/gateway` |

## Layout

In dependency order:

```
core/identity/      seeds, ids, names, sealing, Credential<L>, the persisted Format, Report
core/net/           a principal's endpoint from its credential, Alpn, Admit, Backoff; loopback for tests
core/nix/           the nix daemon's protocol, evaluation, flakes, profiles, a Mac's switch
core/log/           the log's client (writer, fold, Table) and its server on fjall, asking an Authorizer; Topic, Prefix, Entry
core/blob/          the blob store over iroh-blobs: fetch, pull only, keeping what the log names (Content, Kept)
core/ssh/           SSH over a stream on a net endpoint: keys a seed derives, sshd per connection, the client session
core/control/       the control plane's state: the core's records, topology, units and grants, admission, jobs, the folds and decisions
core/closure/       a nix closure as a hash sequence: added from nix's store, installed into it
core/client/        a unit's place in the locket: its endpoint, its fold of `declaration`, the log, its blob store
core/provider/      Requirements, Required, Provider and Driver, Existing; Image and the volume that carries a credential
core/declaration/   the locket's file, the tree walk, secrets, accounts/ handed over
core/build/         the generated flake, evaluation, each host's configuration.json, the base image's path
core/build/nix/     lib.compose, lib.outputs, lib.modules, the core's options, the NixOS and darwin modules
core/daemon/        `locket-daemon`: one process over systemd or launchd, and its switch
core/builder/       `locket-builder`, the core's unit `builder`
core/deploy/        `diff`, `deploy` and `status`: one module a stage, and render
bin/locket/         `locket`, the operator's program: its commands, and the providers and drivers its features link
bin/launcher/       `Locket`, launchd's daemon on a Mac: runs the process, forwards SIGTERM; TCC names it
modules/accounts/   the Provider of Cloudflare's, GitHub's, Google Cloud's and Resend's accounts; the Driver `google-cloud`; cost
modules/hypervisor/ the Driver `hypervisor` of guests on a Mac; a guest's NixOS module and its Mac's darwin module
modules/runner/     `locket-runner`, the unit `runner`: the host's apps in one wasmtime engine; `template/`, the app `locket new app` writes; `tests/app/`, the app its tests run
modules/gateway/    `locket-gateway`, the unit `gateway`: the edge, its relay, and the forwarder to a host's loopback ports
nix/                locket's packages, checks and development shell
```

The lockets this locket deploys live in `~/code/infrastructure`, a separate repository.

## Principals

A principal is an ed25519 endpoint id.

| Principal | Key | Named in |
|---|---|---|
| Operator: a `locket` process | A fresh key, its id signed by the locket's key (`control::admission::operator`) | The admission handshake, `locket/admission/1` |
| Host: its daemon | `Seed<Host>` | The `Declaration`'s topology |
| Unit: a systemd service of a host | `Seed<Unit>`, from `Seed<Host>::unit` | The `Declaration`'s units |

```
Seed<Root>           the key
└─ Seed<Locket>      by the locket's name
   └─ Seed<Host>     by the host's name
      └─ Seed<Unit>  by the unit's name; its host derives it
```

Every persistent key derives from the key, each level by BLAKE3 `derive_key` under a context
string that says `locket`; none is generated on a host or copied between hosts.

A principal on a host holds one `identity::Credential<L>`: its seed, the locket's name and id, the
store hosts' ids when it was placed, and the relay. A principal's endpoint is built from its
credential alone (`net::Endpoint::builder`).

| Principal | Holds | Kept current by |
|---|---|---|
| NixOS host | `/boot/locket`, a `Credential<Host>` | `deploy` |
| Unit | Its `Credential<Unit>`, the systemd credential `locket` of its service | Its host, from its own (`Credential::unit`) |
| Mac | `/Library/Application Support/locket/locket`, a `Credential<Host>` (`Credential::DARWIN_PATH`) | `deploy` on it |

No unit holds its host's seed.

## Units and grants

A unit is `control::Unit { host, name, id, grant }`, and its `Grant` is:

| Field | States |
|---|---|
| `append` | The prefixes it appends to, among them the entries naming blobs it keeps. No other unit is granted one of them |
| `read` | The prefixes it reads beside those |
| `serves` | The ALPNs its endpoint serves to the locket's principals |

Every decision is a pure function of the newest `Declaration` and the operators' signatures
(`control::admission::Admission`), taken by the log, the blob store and each endpoint alike:

| Action | Admitted |
|---|---|
| Connect to an endpoint of the locket | An operator, a host, a unit |
| Reach a protocol of a host's endpoint | Any peer the admission handshake; an operator and a host any; a unit the log and the blob store |
| Append to a core topic | `declaration` and `job` an operator, `run` a builder, `status`, `progress` and `diagnostic` a host |
| Append to any other topic, an entry that names a blob included | The one unit granted a prefix of it |
| Read a topic | An operator any; a host the core's; a unit `declaration` and those it is granted, a builder also `job` and `run` |
| Fetch a blob by its hash | Any principal |
| Connect to a unit on an ALPN | Any principal, on an ALPN its grant serves |
| Follow the log | A store host of the newest `Declaration` |

A builder is the core's unit `builder` (`control::Unit::BUILDER`), granted by the core's rule and
no grant of appends. Before any `Declaration`, operators alone are principals. `Topology::new`
refuses two units granted overlapping prefixes, a prefix overlapping a core topic, and a grant of
appends to `builder`: a topic has one writer.

## The network: `net`

`net` is the one place iroh is configured and the one way a principal joins the network: the
daemon and a unit each take an `Endpoint` from their credential (`Endpoint::builder`), and a
`locket` process from a fresh key the locket's key signs (`control::admission::operator`).

- An endpoint's relays are iroh's n0 relays and, where `[locket] relay` states one, the locket's
  relay beside them. It homes on the fastest that answers, as iroh chooses, and peers connect
  directly once a path is found. Its address lookup resolves a peer's id to every relay of its
  own, through each of which iroh sends a connection's first packets, so a peer is reached
  whichever it homes on; n0's relays see the endpoint ids dialled, and no address is published.
  A host binds UDP `net::PORT`, which its firewall admits.
- `Builder::admit` takes an `Admit`, asked of each connection once the handshake names the peer and
  the ALPN; a refused connection closes with `NOT_ADMITTED` before any handler reads it, and the
  peer's request fails `net::Error::Refused`. An endpoint admits none without one.
- `Endpoint::connect` waits no longer than `net::ANSWER`; `Endpoint::router` is iroh's router of
  the endpoint's protocols.
- An operator's endpoint presents the signature on the admission handshake before it connects to
  a peer (`Builder::present`), and to the locket's relay alone as its auth token. A presentation
  belongs to the peer's process: a refusal over one an earlier connection made presents again and
  is not final, as after the peer's daemon restarts; one straight after presenting is final
  (`Endpoint::refused`).

Cryptography is each library's own default: iroh's handshake, rustls's provider, russh's key
exchange; `locket` installs rustls's aws-lc-rs provider as the process default for the dependencies
that take one. `net` knows no record: `control::admission` implements `Admit`.
The log, the blob store and SSH are each one protocol served on a `net` endpoint.

## The log

One totally ordered store of records, each under a topic (`log::Topic`, a path of names), at an
offset of one sequence across every topic, stamped with its author and the log's time.

- It is written one way, `log::Writer::commit` of a `Batch` stored at least once, whole or not at
  all, each record optionally conditional on its topic's newest (`Batch::put_after`), as etcd's
  `Txn` compares. It is read one way, `log::Log::fold`, so every fold is idempotent.
- Every decision is a method of `control::fold::Ref` or a `Declaration`, and reads time only from
  records, so a log replays to the same decisions.
- Every persisted value is an `identity::Format`: a version, then postcard, one encoding per value.
- The server asks a `log::Authorizer`, as Kafka's broker asks its own, of each request:
  `control::Admission` is the locket's.

### Topics

The core's topics are single names whose records are `control`'s (`control::TOPICS`). Every other
topic lies under a granted prefix and holds `log::Entry { key, value: Option<Bytes> }`. The newest
entry of a key is its value: such a topic is a changelog and its fold a table (`log::Table`, from
`Log::table`), as Kafka Streams names the pair. All state a module or an app keeps on the log is a
table, so a unit reads another's topic by a grant and without the other's crate. A topic keeps
every entry; a table is its reader's fold from the topic's first record. `Table::set` and
`Table::delete` return once the table holds the entry.

| Record | Topic | Holds |
|---|---|---|
| `Declaration` | `declaration` | The topology (hosts, store hosts, units with their grants), each host's `Build` (derivation, `.drv` closure, platform), and the relay |
| `Job` | `job` | Derivations to build on one platform, each host's system; or a job's withdrawal, which the fold reads and nothing appends |
| `Run` | `run` | A builder's take of a job, its progress on the target it builds (derivations built, as nix's `Builds` activity reports them, and the newest line of the build log), then its outcome: each output's closure and the log, or why it failed |
| `Status` | `status` | What a host runs, or failed to switch to |
| `Progress` | `progress` | A stage of a host's way to its system (fetch, switch, confirm) with its counts, bytes of the closure held; the build stage's is its run's (`control::fold::Ref::progress`) |
| `Diagnostic` | `diagnostic` | A journal entry of a locket unit |
| `Entry` | `<prefix>/…` | A key's value or its removal on a topic of a unit's prefix |

### Store hosts

The log has no key of its own: each store host serves it at its own id
(`log::server::Server`). The first of `[locket] store` leads and takes appends; the others are
replicas that follow it and serve reads (`log::server::Role`). A principal dials the first store
host it knows, its credential's or its host's membership's. A store that takes no append names
the leader it knows; on no answer the client asks every store host it knows which leader the
newest record names.

- A `Declaration` that names another host first in `store` moves the log: it is the last record
  the leader takes, stored in the batch that stops its appends (`Authorizer::leader`), and the
  former leader then follows the host named, which leads once it holds that record.
- `control::fold::Ref::kept` refuses naming first a host that was not a store host of the newest
  `Declaration`.
- A store host that starts as the leader, or holding a record naming it, asks the other store
  hosts first and follows one that holds a later record naming a leader.

Restoring a store host from a snapshot takes the log back to the snapshot. The store records the
machine it runs on, and opened on another machine it takes a new log id before it serves
(`log::server::Server::machine`), so every replica discards its copy and every fold refolds from
the first offset. Each host then reconciles to the newest `Declaration` the restored log holds,
which may be older than the system it runs; the next `deploy` brings them forward.

A machine a driver made carries whether its host has reported on the log (Compute: the label
`locket-reported`), which it gains in place in the run that made it once `follow` sees the host's
`Status`, or in any later run that sees one. An unmarked machine is replaced as never reported
where the log answers and holds no `Status` of its host, or where no store host answers and its
host is a store host; a marked one never is. A host that reported in a run interrupted before
its mark, whose next run reaches no store host, is the one left: as a store host, its
replacement is offered in the plan and asked for like any other.

## The blob store

The blob store is iroh-blobs' own store on a host's disk (`blob::Store`), served on `blob::ALPN`,
pull only. A closure is one iroh-blobs hash sequence, verified by BLAKE3. A fetch first takes the
content's verified sizes and writes nothing unless the disk has room for it whole
(`blob::Error::Full`). A peer waiting for a host to hold a blob (`Store::await_completion`) sees it
held once that host's disk holds it whole.

A blob is kept while the log names it, and that is the one rule:

- An entry of a topic with the segment `blobs` (`<prefix>/blobs/<name>`) names its value, a
  `blob::Content` (a hash and its format), provided by its author. Appending such an entry is what
  the grant's `append` admits; there is no tag protocol.
- The core's records name the closure of each build of the newest `Declaration`, provided by its
  operator, and each closure a run built of one, provided by its builder
  (`control::fold::Ref::blobs`).
- A store host's daemon folds every record of its own copy of the log into a `blob::Kept`, keeps
  exactly that as one iroh-blobs tag per name (`Store::keep`), and fetches each content from its
  provider; iroh-blobs' collector deletes what no tag or temporary tag holds.
- A blob added and not yet named is held for `blob::UNNAMED` (`Store::keep_unnamed`), in which a
  store host fetches it.

A bucket is a backup, not a store backend: the services a host names write to a bucket it
requires (`locket.requires.buckets`).

## What a unit is written against: `client`

```rust
impl Client {
    pub fn from_systemd() -> Result<Builder>;   // the credential `locket` in $CREDENTIALS_DIRECTORY
    pub fn builder(credential: Credential<Unit>) -> Builder;
    pub fn id(&self) -> Id<Unit>;
    pub fn topology(&self) -> watch::Receiver<Topology>;    // of the newest `Declaration`
    pub fn admission(&self) -> watch::Receiver<Admission>;
    pub fn log(&self) -> &Log;                  // Log::table, Log::writer
    pub fn blobs(&self) -> &blob::Store;
    pub fn endpoint(&self) -> &net::Endpoint;
    pub async fn closed(&self);                 // once the newest `Declaration` drops the unit
}

impl Builder {
    pub fn accept(self, alpn: Alpn, handler: impl ProtocolHandler) -> Builder;
    pub fn blobs(self, dir: impl Into<PathBuf>) -> Builder;   // on disk, else in memory
    pub async fn connect(self) -> Result<Client>;
}
```

The client folds `declaration` itself. Its endpoint admits any peer to the admission handshake, a
principal to its blobs, and a principal to a protocol it accepts only where its grant serves it.
`client` re-exports `blob`, `control`, `identity`, `log` and `net`, so a module names `client`
alone.

A native module is a program whose `main` connects a `Client`, and a NixOS module that installs it
as one systemd service and states its unit. It runs as its own user, never root.

## What an app is written against: WASI

An app is a component of standard WASI worlds. Locket defines no interface of its own for one, so
an app is written, built and run with any WASI toolchain and host. The runner (`modules/runner`,
the unit `runner`) runs every app of its host in one process and one wasmtime engine, each
instance in a store of its own bounded by its app's memory and yielding at each epoch:

| An app that | Uses | Which the runner backs with |
|---|---|---|
| Serves HTTP | exports `wasi:http/handler` | The names its ingress states, on `locket/http/1`: HTTP/1.1 per stream, routed by `Host`, a new instance per request |
| Keeps state | imports `wasi:keyvalue/{store, atomics, batch}` | The log: bucket `notes` of app `site` is the table of topic `site/notes` |
| Reacts to state | exports `wasi:keyvalue/watcher` | Each entry of the buckets it watches, in order, one at a time |
| Keeps files | imports `wasi:blobstore` | Container `c` of app `a` is the table of topic `a/blobs/c`, each object's entry its `blob::Content` |
| Reads settings and secrets | imports `wasi:config/store` | Its `config`, and its secrets as the runner's credentials |
| Logs | `wasi:cli`'s stdout and stderr | Lines to the journal with the field `app` |
| Calls out | imports `wasi:http/client`, `wasi:sockets` | Linked only where its `outgoing` grants them |

- `wasi:keyvalue` and `wasi:blobstore` are `0.2.0-draft`, the versions `wasmtime serve`
  implements, so a component the runner runs runs there too.
- A bucket named with a `/` is that topic, opened read-only where the app's `read` holds it.
- `set` returns once the log holds the entry, and `get` reads the app's own writes.
- A watcher's writes are committed in one batch with its position, the entry of key `<topic>` on
  topic `<app>`: an entry's effects are committed once.
- `locket.runner.apps.<name>` states an app: its `component`, `ingress` names, `config`,
  `secrets`, the buckets it `watch`es, the prefixes it `read`s, and its `outgoing` grants. The
  runner's unit appends to each app's prefix and `runner/<host>`.
- `runner::check` refuses a component that imports what the runner does not implement or its
  options do not grant, or lacks the export its ingress or watches need. The system's build runs
  it, and so does the service's reload, so a component that does not load fails the switch.

## What a module states

NixOS options are the whole surface. `lib.compose` imports every `modules/*/nix/module.nix` into
every NixOS host, as nixpkgs imports its module list, and hands each `systems`, every host's system
by name; each is inert until its own options are set.

```nix
locket.units.<name> = {                 # a unit and its grant
  service = "<service>";                # its systemd service, which takes the credential `locket`
  append = [ "<prefix>" ];
  read = [ ];
  serves = [ "locket/http/1" ];
};
systemd.services.<service>.secrets.<name> = "sealed";   # or "derived", "ed25519", "p256", "credential"
locket.secrets.<name> = true;                           # a user's secret, or { path; }
locket.persistence = { directories; files; exclude; users; mounted; };

locket.requires = {                     # what the host needs from outside the locket
  names = [ "mail.example.com" ];       # a name that resolves to the host
  records = [ { name; type; value; } ]; # a DNS record; value = { public-key = "<secret>"; } for a DKIM key
  buckets.<name>.services = [ "<service>" ]; # object storage the services write
  buckets.<name>.every = "1d";          # how often they write a snapshot, if they do
};                                      # and the ports of networking.firewall

locket.ingress = {                      # what the host offers through the locket's edge
  http.<name>.unit = "<unit>";          # HTTPS for the name, to the unit on `locket/http/1`
  tcp = [ { name; port; local; implicit-tls; } ];   # a public port, to a port of its loopback
  controller = "<module>";              # set by the module that implements every host's ingress
};

locket.builder.enable = true;           # the core's unit `builder`
```

| Option | States |
|---|---|
| `systemd.services.<service>.secrets` | `sealed`: a listed module's `secrets/<name>.secret`; `derived`, `ed25519`, `p256`: derived from the host's seed by name; `credential`: the unit's `Credential<Unit>`, which `locket.units` sets as `locket` of each unit's service |
| `locket.requires.records.*.value = { public-key = "<name>"; }` | A record of the public key of the host's `ed25519` secret `<name>`, as a DKIM record publishes it (`provider::Value::PublicKey`) |
| `locket.persistence` | What a NixOS host keeps across boots of its tmpfs root, bound from `/pool` (impermanence): its own state, its users' `~/.config/locket`, each unit's `StateDirectory=` and what modules add; the base system keeps its own state alone; `mounted`, paths another filesystem holds, below which nothing is kept |
| `locket.ingress.controller` | The core declares `locket.ingress` and a module implements it, as Kubernetes declares Ingress and a controller implements it; that module also serves `[locket] relay` |
| `locket.builder.enable` | The service `locket-builder`, on NixOS or a Mac; on NixOS its user is one of the nix daemon's `trusted-users` |
| `locket.name`, `locket.store`, `locket.machine`, `locket.membership`, … | Read-only: the host's configuration as `build` writes it, one definition every module reads |

Each host's toplevel links `configuration.json` (`build::System`): `units`, `requirements`,
`modules`, `users`, `files`, `secrets`, `user-secrets`, `inputs`, `sources`, and on NixOS `mounts`
and `persistence`. A refusal is an assertion, evaluated by the toplevel and `configuration.json`
alike: a unit name or prefix out of its grammar, two units of one service, an ingress to a unit the
host lacks, an ingress or a relay no host implements, a record of the public key of no `ed25519`
secret, and each module's own. A module's evaluation
checks are `modules/<module>/nix/checks.nix`.

## What is outside the locket: `provider`

```rust
/// Holds accounts outside the locket to what it requires.
pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    async fn plan(&self, required: &Required) -> Result<Plan>;
    async fn apply(&self, required: &Required, plan: &Plan, report: &mut (dyn FnMut(&Change, &Outcome) + Send)) -> Result<()>;
}

/// Owns the whole lifecycle of the machines of one kind.
pub trait Driver: Send + Sync {
    fn kind(&self) -> &'static str;     // as a host's `machine = { <kind> = { .. } }` names it
    async fn plan(&self, required: &Required) -> Result<Machines>;
    async fn apply(&self, required: &Required, host: &Name, change: &Change, boot: Option<Boot<'_>>,
                   report: &mut (dyn FnMut(Stage) + Send)) -> Result<Outcome>;
    async fn reach(&self, host: &Host) -> Result<Reach>;
    async fn console(&self, host: &Host) -> Result<String>;     // the newest output of its console
}

/// What a driver's change is doing: a stage it enters, or the bytes it has sent of a total.
pub enum Stage { Enters(String), Sent { sent: u64, total: u64 } }

/// Commands on the locket's hosts, each over a session `locket ssh` opens.
pub trait Sessions: Send + Sync {
    async fn spawn(&self, host: &Name, argv: &[String]) -> Result<Child>;
}
```

- `Required` gathers each host's `Requirements` (`names`, `records`, `ports`, `buckets`), the
  locket's name and id, and each host's `machine` table. A plan names the requirements it
  satisfies; `Required::unmet` is what none does.
- A driver plans create, update, replace, or delete of a machine of a host the locket no longer
  has that carries the locket's mark; a machine it creates or replaces boots an `Image` stamped
  with the host's credential (`Boot`), reporting each `Stage` it enters. `provider::Existing` is
  the core's driver of a machine that exists already.
- A driver that replaces machines marks in place the machine of a host that has reported on the
  log (`provider::Host::reported`, from `deploy::plan::reported`), and replaces an unmarked one
  whose host has not, so it boots the base image again; a marked machine is never replaced so.
- A host whose machine a driver cannot read, what holds it not answering, is in
  `Machines::unavailable` with that `provider::Error`, and the driver plans the other hosts.
- A driver that acts on another host of the locket does so through `provider::Sessions`, which
  `bin/locket` implements over `locket ssh`'s sessions, as libvirt's `qemu+ssh` reaches a remote
  hypervisor.
- A provider and a driver plan in the same words (`Change`, `Action`, `Outcome`). `deploy` prints
  a provider's plan and counts its changes and never reads into them.
- `bin/locket/src/modules.rs` registers the providers and drivers its cargo features link
  (`accounts`, `hypervisor`, on by default). A requirement no provider satisfies and a machine kind
  no driver makes are refusals of `diff`, each naming the feature.

## The locket's files

`declaration` is the one reader of a locket's files. It keeps five rules:

1. A locket's file states what a command needs to reach the locket without evaluating anything,
   its name, store hosts and relay, and each host's platform and machine: `[locket]` and
   `[hosts.*]`, and no other table. Everything else is a NixOS option, and a role an option of
   the module that implements it (`locket.builder.enable`, `locket.gateway.enable`).
2. Everything else is a folder beside it, each entry one whole thing.
3. A fact lives with the thing it is about.
4. Every name is checked both ways: a name with no entry is refused, naming the file to write, and
   an entry nothing names is a note of `diff` (`declaration::Locket::unnamed`).
5. Nothing is defaulted or guessed.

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
accounts/                           the `accounts` module's directory, read by it alone
```

- `accounts/`, `modules/` and `users/` are shared by a chain's lockets. `declaration::Accounts`
  hands `accounts/` over whole and opens a sealed file there for the module that holds the
  accounts.
- `locket` finds the nearest `locket.toml` or `chain/` from the current directory or `-C`. A
  command on a host with no files reads `/etc/locket/membership.toml`.

| Table | Key | States |
|---|---|---|
| `[locket]` | `name` | The locket's name, in `locket.toml` alone |
| | `store` | The store hosts; the first leads the log |
| | `nixpkgs`, `nix-darwin`, `relay` | The inputs, and the relay, which the edge serves and endpoints use beside iroh's n0 relays; absent, n0's alone |
| | `state-version` | One per class of host the locket has; a host states none |
| `[hosts.<host>]` | `system` | Its platform |
| | `machine = { <kind> = { .. } }` | Where its driver makes it, in the kind's grammar (`provider::Table`); absent for a machine that exists |
| | `modules`, `users` | The modules and users it takes |

A part is `{ inputs?; nixos?; darwin?; }`:

| Attribute | Is | Evaluated by |
|---|---|---|
| `inputs` | Flake inputs, written into the generated flake and handed to each module | `build` |
| `nixos`, `darwin` | The module of a host's class | `lib.compose`, for each part a host takes |

An app is declared in a part like any other configuration: its flake as the part's input, and
`locket.runner.apps.<name>` with its ingress names.

A host reads only the secrets its configuration names, and only its listed modules' and users'
own: `declaration` rekeys each for the host, `build`'s modules keep the named ones in its closure,
and the host's opener places them.

## Programs

| Program | Runs | As |
|---|---|---|
| `locket` | The operator's commands | Whoever holds the key |
| `locket-daemon` | On every host: join, seat, converge, switch, journal, secrets | Root, under systemd or launchd (`daemon::Platform`) |
| `locket-builder` | The core's unit `builder` on a host that sets `locket.builder.enable` | Its own user on NixOS; root under launchd on a Mac |
| `locket-runner`, `locket-gateway` | A module's unit | Its own user |

The programs are built from one source, the one the generated flake names, and are separate
binaries: the operator's holds no switch and a host's no evaluation.

## Hosts

Every host runs `locket-daemon`, on NixOS once `network-online.target` is reached. It joins with the
host's `Credential<Host>`; on one router serves the admission handshake, the blob store, SSH, and on
a store host the log; on a store host holds its seat in the log, leading or following it and keeping
what its copy names; folds the log and converges the host to the newest `Declaration`; and appends
`Status` and `Progress`. A daemon whose seat the newest `Declaration` changes ends, to start again
with it. Its state directory is its alone: the log, the blob store, the sshd files, the trial and
the journal's cursor.

Before a unit's service starts, the opener places the host's secrets and each unit's
`Credential<Unit>` at `units/<unit>`: on NixOS `locket-daemon secrets`, run by
`locket-secrets.service` into a ramfs at `/run/locket`, run again every 30 minutes by
`locket-secrets-refresh.timer` where it opens a token (`identity::token`), valid for an hour; on a
Mac the daemon itself at its start.

### Converge and switch

A host installs the closure a builder's run built (`closure`): a store host from the providers
into its blob store and from there into nix's store; any other host, and a store host whose blob
store holds a closure whole but fails to read a blob, straight into nix's store. It switches, and
appends a `Status`, with a best-effort `Progress` for each stage, which `status` shows until the
`Status` names the system.

A NixOS host switches through a transient unit with a trial, which runs the daemon the system
links at its toplevel (`locket-daemon`). The target's process confirms it in
its reconcile's own switch, reached as the next deploy reaches it: the log folded, the nix daemon
answering, systemd's manager starting a transient unit over the connection it keeps. A process
that cannot confirms nothing; it records why, and the switch fails with that cause and goes back.
A Mac runs nix-darwin's commands as root, in a process group of their own under a lock, with no
trial. A store host creates the log's replica before it switches to a system that names it one.

A system that boots another kernel, initrd or kernel command line than the running one, or drops
or changes a filesystem of it, is committed and booted into, as `configuration.json`'s `boot` and
`mounts` state them; `deploy` names the hosts it reboots so. One
is refused while `/pool` holds an entry no path it keeps holds whose tree holds data, a file of
nonzero length or a link but one into `/nix/store`, naming each; empty directories and files,
which systemd and NixOS create at boot, lose nothing.

### Build jobs

A build is a job, one path: `deploy` submits each host's system as a `control::Job` per platform,
which one builder of that platform takes and runs: a host whose system sets `locket.builder.enable`,
the first to append its `Taken` run. A builder runs as many jobs at once as nix's `max-jobs`, first
those it took and has yet to finish, and takes the oldest open job of its platform with a `Taken`
run conditional on the `run` topic's newest record. For each target in turn it installs the `.drv`
closure unless nix's store holds the output or the `.drv`, and builds through the nix daemon,
appending a `Progress` run at once and at most every two seconds; it then adds the log and each
output's closure to its blob store and appends the `Finished` run, which names them. A `Declaration`
with a host whose platform no builder has is refused (`control::Topology::buildable`), by `deploy`
before anything changes, as is a job for such a platform (`control::Job::submit`). No host builds
outside a job but a Mac `deploy` brings in, its own system.

### How a machine comes to exist

A Mac by `deploy` on it (`deploy::darwin`): run on a Mac that is a host of the locket, its machine
`existing`, named as this machine's host name, and that has not reported, or where no store host
answers, `deploy` builds the host's system here, switches to it once, its activation creating the
daemon's state directory, and writes its credential there, each through `sudo`, before any machine
changes; its plan
line is a new host's, and its daemon then converges it. Any other machine is made by the driver
of its kind. A NixOS host a driver makes boots the base image of its platform, which runs the
daemon and the builder, and converges from the log: its builder takes jobs once the newest `Declaration` names it a builder, its system setting
`locket.builder.enable`; a host that is none waits for a builder of its platform. A new locket's
first store host boots it too and leads a new log from it, reached through n0's relays until the
edge serves the locket's.

The base image is locket's, one per Linux platform, and nothing of a locket enters it:
`packages.<system>.image`, the base system on locket's nixpkgs with its release as state version, as
the raw GPT disk `image.nix` writes, compressed by zstd. The releaser uploads it to the release of
a tag `image-<n>` (Release); locket's flake takes it as the input `image-<system>`, locked by
`flake.lock`, and every locket's flake reads it as `images.<system>`, absent for a platform with no
uploaded image, whose machines `deploy` does not make (`build::Error::Image`). `deploy` evaluates it
(`build::Evaluate::base_image`), which fetches the file into nix's store, so a machine of any
platform is made from any operator's machine with no builder, and decompresses it
(`provider::Image::decompress`), its ESP read from its partition table. An image carries no
credential until the driver stamps the host's onto a copy's ESP (`provider::Image::stamp`). The
image's daemon reads the deploying release's records and wire as release N-1 reads release N's
(Stability), so a release that changes either publishes a new image. A change to the base image is
built as `packages.<system>.image`, published under a new tag `image-<n>` and locked by pointing the
inputs at it, and `nix flake lock --override-input image-<system> path:<file>` locks a local build
for a `locket` built from that tree to deploy.

Each stage of a change, fetching an image, writing or uploading a disk with its bytes sent, and
each wait on a provider, is a line of the run; a made machine that never answers prints its
console's newest lines (`provider::Driver::console`).

- A guest is a host whose `machine = { hypervisor = { host, memory, disk } }` names its Mac
  (`hypervisor::Guest`). The driver (`hypervisor::Hypervisor`) acts on the Mac itself through
  std's filesystem calls and the hypervisor's program alone, and from any other machine by
  commands over the locket's SSH. The disk is the image with the guest's credential on its ESP, its sshd is reached by
  `hypervisor connect`, and its console is the end of the hypervisor's `console.log`. A Mac that
  is not yet a host of the locket is refused, with help to run `locket deploy` on it. The Mac's
  system reads each guest's system through `systems` and writes the hypervisor's file of it and
  its launchd agent.
  A guest's hardware is its `machine` table and nothing of its system: every guest has sound
  output and input and the hypervisor's display device; its displays are opened on its Mac with
  `hypervisor display <guest>`.
- A cloud host is `machine = { google-cloud = { .. } }`, made by `accounts::Compute` from the base
  image, kept in the project as `<locket>-<digest>`, which one instance made imports and every other
  of the same image boots without an upload, or from the snapshot its table restores. Its console is
  the instance's first serial port. It holds a made instance to its table in place, replaces one it
  cannot, and deletes the marked instance of a host the locket no longer has. An instance the locket
  neither names nor marks is never planned.

### Accounts

`modules/accounts` is one `provider::Provider`, `accounts::Accounts`, over every account of
`accounts/` (Cloudflare, GitHub, Google Cloud, Resend), mapping what the locket requires onto them
in one place: a name to an address record of its host's Compute address, in the zone that holds
it; a record to a record there, a `public-key` value as the DKIM key record (RFC 8463) of the
`ed25519` secret's public key; a host's ports to its instance's firewall rule; a bucket to
`<project>-<locket>-<host>-<bucket>`, which its services write through the locket's workload
identity pool with the host's token of the bucket's name, signed with its P-256 key of that name:
each service's secret of kind `token`, at `/run/locket/<bucket>`, which its group
`locket-token-<bucket>` reads.

- What a requirement asks that no account holds is left out of the plan's satisfied
  requirements with why (`provider::Plan::unmet`), which `deploy` refuses naming each reason; what
  no account may hold as stated (one name of two hosts, a record twice) refuses the plan.
- What is declared of an account and is no host's requirement (a zone's settings, an
  organization's repositories, a team's domains) is its account file's own.
- Each kind of object is an engine kind (`accounts`'s `engine`), planned and applied once over
  typed state. The accounts are applied at once, each in its kinds' order, the changes of one
  kind at once up to its provider's `WIDTH`: 1 for GitHub and Resend, which ask for requests in
  series.
- A project holds a chain's lockets: each object is named after its locket and marked with its id;
  everything else of a managed kind is removed, and an object another locket marks is never
  changed, a declared object at its name refused naming that locket.

A host's `google-cloud` table may state `snapshots = { every, keep }`, a schedule on its boot disk,
and `restore = "<snapshot>"`, the snapshot its instance is made from. A snapshot is
crash-consistent. Each store on it recovers as from a crash: the log holds every
batch it acknowledged (each commit syncs); the blob store is consistent and may lack recent blobs,
which it fetches again as the log names them; Stalwart's RocksDB recovers a consistent prefix that
may lack mail accepted in the seconds before.

## Deploy

`deploy` and `diff` are one pipeline (`deploy::Deploy`) over the providers and drivers
`bin/locket` links (`deploy::Linked`) and the locket's evaluation (`build::Evaluate`), a module of
`core/deploy` a stage:

| Stage | Does |
|---|---|
| `evaluate` | Each host's system, the topology, the requirements, and the notes of the files: a user missing a secret `locket.secrets` names, a secret no host reads, an entry nothing names (`Declared`) |
| `observe` | The log's folds and the systems the newest `Declaration` names (`Observed`), and the hosts that never reported on it |
| `machines` | Each driver's plan of its machines once the log is observed (`Driven`), the images the created and replaced ones boot, each change made with its stages, and the consoles of the machines it changed (`Changed`) |
| `provide` | Each provider's plan against the requirements (`Provided`), and its apply |
| `plan` | Pure: one line per host against the newest `Declaration`, its machine's change beside it, and the refusals (`Plan::new`) |
| `publish` | The `Declaration`, the unbuilt systems as jobs, and each closure served until a store host holds it |
| `follow` | Each host's phase until it runs its system, fails, or `deploy::QUIET` passes with no progress, then the console of each made machine that has not answered |
| `render` | The plan, the live table and the summary |

1. `deploy` plans and prints what `diff` prints. It asks once on the terminal when something
   changes, naming the hosts it reboots and the machines it deletes; `--yes` consents to the plan
   as printed, reboots and deletions included, and with no terminal and no `--yes` it is refused.
2. Before anything changes it refuses (`deploy::Refusal`): a requirement no linked provider
   satisfies and a machine kind no linked driver makes, each naming its cargo feature; a driver
   that fails to plan; a host whose platform no builder has; a `Declaration` the log's newest
   refuses, among them a log moved to a host that held none of it; a relay other than the newest
   `Declaration`'s. A machine its driver could not read is skipped, with why, on its plan line and
   after the run; its host's system is declared and not waited for, and the run exits 75.
3. It brings in this machine where it is a Mac's host that has not reported, deletes machines,
   applies each provider's plan, then creates, updates and replaces machines, each stage's
   changes at once, while it fetches and decompresses the image of each machine it creates or
   replaces; a change whose image fails is not made, and the others go on. Each stage prints its
   outcomes in the plan's order.
4. It publishes: appends the `Declaration` conditional on the newest one it planned against
   (`Refusal::Superseded`, or `Refusal::Unread` where the plan read no log), submits each system
   no job has built, queued or runs, or whose job failed, as a `Job` per platform
   (`control::fold::Ref::unbuilt`, by derivation), and serves each closure for up to
   `deploy::HOLD` until a store host holds it. A store host whose machine it changed is asked
   again every 2 seconds, for up to `deploy::QUIET`; any other unanswered log fails the publish,
   and one that never answers prints the consoles of the store hosts it changed.
5. A builder of the platform takes the job and appends its `Run`; each host installs its system,
   switches, and appends a `Status`, which `follow` reads.

The operator reaches the locket through a `deploy::Reach`: an endpoint of
`control::admission::operator`, the log of the store hosts of the locket's membership, and the
blob store in memory it serves its closures from.

The generated flake's input `locket` is the running binary's own source: the package is built
with `LOCKET_SOURCE`, the `path:` reference of this flake's source in the store, which the binary
references and so keeps in its closure (`build::inputs::source`; a cargo build names its own
checkout). The configurations, the records and the hosts' processes are therefore of the
deploying binary's commit, and the lock follows the binary. Upgrading is installing a new `locket`
and deploying. `update` and `deploy` write the lock beside the locket's file; every other command
evaluates against the lock composed in a scratch directory and leaves it as it is.

## Services on a host

| Protocol | ALPN | Served by | To |
|---|---|---|---|
| Admission | `locket/admission/1` (`control::admission::ALPN`) | Every endpoint of the locket | Any peer: an operator presents the locket's signature |
| The log | `locket/log/1` (`log::ALPN`) | Every store host, at its own id; the leader takes appends | Principals, each request by `control::Admission` |
| Blobs | `/iroh-bytes/4` (`blob::ALPN`), iroh-blobs' own | Every host and unit; pull only | Principals |
| SSH | `locket/ssh/1` (`ssh::ALPN`) | Every host (`ssh::Server`) | Operators and hosts |
| HTTP for an ingress name | `locket/http/1` (`gateway::HTTP`) | The unit the name's ingress states; `runner` for an app | Principals, by the unit's grant; the edge forwards to it |
| TCP for an ingress port | `locket/tcp/1` (`gateway::TCP`) | The unit `gateway` of a host with a TCP ingress, not the edge | The edge's unit `gateway` alone |

### SSH

`locket ssh` is the one way into a host: russh's client in the binary speaking to one OpenSSH
`sshd -i` per stream, with keys the host's seed derives and no client file (`ssh`). A guest's sshd
on vsock is `locket-daemon sshd`, one such `sshd -i` on its standard streams.

### Journal

A NixOS host forwards its locket units' journal entries to the log as `Diagnostic`s, each once:
the cursor of the last entry the log took is saved, and the forwarder resumes after it. `locket
logs` reads the `diagnostic` topic; no protocol queries a journal, and journald alone holds the
rest.

### Gateway

The edge is the host that sets `locket.gateway.enable`; its module implements every host's
`locket.ingress`, read through `systems`, and sets `locket.ingress.controller`. One program,
`locket-gateway`, the unit `gateway`, runs on the edge and, as the forwarder, on every other host
with a TCP ingress; its configuration is `gateway::Config`, a JSON file of its host's system.

- The edge binds 80, 443 and each TCP ingress's port with `CAP_NET_BIND_SERVICE` as its only
  ambient capability, requires every ingress name, and admits those ports, which no other module
  of its host opens.
- On 443 it terminates TLS for each HTTP name with a certificate by ACME and forwards each request
  as HTTP/1.1 on one stream of `locket/http/1` to the name's unit, with `Forwarded`, which the
  runner trusts from the unit `gateway` alone; 80 redirects.
- A TCP ingress with `implicit-tls` is routed by its ClientHello's name, a plain one by its port,
  to its host's forwarder on `locket/tcp/1` behind a PROXY protocol version 2 header, which
  delivers it to its loopback port.
- A port is one ingress's, or several's each with `implicit-tls` under a name of its own; 80 is
  the edge's and 443 is shared by the HTTP names. Evaluation refuses otherwise, and an HTTP ingress
  whose unit does not serve `locket/http/1`.
- The edge serves the locket's relay, iroh's relay server, in `locket-gateway` at the name of
  `[locket] relay` wherever the locket states one (`gateway::Relay`); a locket that states a
  relay and has no edge is refused in evaluation (`locket.ingress.controller`). It admits by `control::Admission::relays`: a
  principal of the newest `Declaration`, an endpoint whose relay token is the locket key's
  signature over its id, and the edge's own unit and the store hosts its credential names. The
  edge serves the relay before its unit's client connects.

A third-party service's own outbound connections are not routed by locket: they are its module's
concern.

## Commands

`deploy`, `diff`, `status`, `cost`, `ssh`, `new`, `seal`, `key`, `update` and `logs`,
with `-C <DIR>` the one global option. `diff`, `status`, `cost`, `ssh` and `logs` write nothing. A command takes a locket as an argument where one is needed
(`ssh` as `[USER@][LOCKET/]HOST`, the locket where a host's name is not unique on the chain). `key`
has `export` and `import`, and `new` has `app`. `cost` is the `accounts` module's and `new app`
the `runner` module's, each refused, naming the feature, without it.

## Not built

| Area | Not built |
|---|---|
| Chain | Deploying every locket of a chain in one command; a locket key handed to someone who runs one locket; catching a record two lockets of a chain both derive |
| Log | Recovering a log whose leader is gone for good, which takes no `Declaration` naming another; finding the log for a principal whose known store hosts have all left `store` while it was away, until its credential is placed again; moving the log to a host the same `deploy` creates; compaction, so a topic keeps every entry and the `progress` topic its superseded records |
| Relay | Moving the locket's relay (`Refusal::Relay`); an operator's relay token, which never expires and admits its id until the locket's key changes; an endpoint that uses the locket's relay alone, which iroh does not offer: it homes on the fastest relay that answers and has no preference, and the latencies it measures are behind its unstable `net_report` |
| Hosts | A machine no driver makes that needs a disk written by hand; trial activation on macOS; tunables; moving a host with `snapshots` to another region, whose schedule is replaced while its disk still holds it; a base image built and uploaded by each release rather than per tag `image-<n>` |
| Blobs | A store backed by a bucket, which is iroh-blobs' to provide (its issue 163); locket writes no store backend |
| Mail | Stalwart (`stalwart_1`, RocksDB) acknowledges mail before its write-ahead log is synced, so a snapshot or a power cut can lose mail accepted in the seconds before it; synced commits in Stalwart's store, or a store that syncs each commit (PostgreSQL), would close it |
| Apps | A watcher's commit whose answer the log loses and whose fold lags: committed twice, `increment`s adding again, which a conditional append would close. A watcher's writes to a container committed with its position. An app's outbound HTTP through the gateway |
| Gateway | `status`'s roles column, read from the topology, which does not hold `gateway` |

Stored on purpose: a host's journal cursor, a switch's trial, and the role of a log's store, its
newest record naming a leader, and the machine it runs on.

## Invariants

| Invariant | Held by |
|---|---|
| Decisions are pure | `core/control/clippy.toml` refuses `now()`; `core/control/tests/replay.rs` |
| Illegal states do not compile | `core/*/tests/ui`, held by `trybuild` |
| A persisted value has one encoding | `core/control/tests/golden.rs` and each format's known-answer test |
| Nix reads what Rust writes, and Rust what Nix writes | `core/build/tests/configuration/`, `BLESS=1`; `core/build/tests/composed/<host>/configuration.json`, the `configuration` check's `passthru.composed` |
| A topic has one writer | `Topology::new`; `core/control/tests/admission.rs` |
| Failures are records | `deploy::locket::{failed_build, failed_switch}`; the daemon's `failed_switch_*` and `failures_render`; the builder's failed run |
| A trial confirms only a process that can take the next deploy | `daemon`'s `systemd::platform` tests `trial_is_confirmed_by_the_reconcile_that_reaches_its_switch` and `trial_stays_unconfirmed_while_systemd_refuses_a_call`, over a fake systemd that refuses what systemd refuses |
| Derived, not stored | `deploy::locket::wiped_state`; a store host's tags, exactly what its copy of the log names (`core/daemon/src/kept.rs`) |
| The core stands without its modules | The check `core` |

## Where the next thing goes

| The next | Goes in |
|---|---|
| Place a host runs | A `provider::Driver` of its kind in a module, and its feature in `bin/locket/src/modules.rs` |
| Kind of host | A class in `core/build/nix/compose.nix` with its `core/build/nix/modules/<class>/`, and a `Platform` in `daemon` |
| Role | A NixOS option of the module that implements it, as `locket.gateway.enable` and `locket.builder.enable` are |
| Program on a host | A module: a crate whose `main` connects a `client::Client`, and a NixOS module stating its unit |
| Record | A `log::Payload` on a core topic in `control`, its writers in `control::Admission`'s core rule, and its decisions on `control::fold::Ref`, or, for a topic folded apart as `progress` is, pure functions beside its fold |
| Provider of an account `accounts/` holds | A module of `modules/accounts` implementing `engine::Provider`, a file per `engine::Kind`, its name in `accounts::provider` and its arm where `accounts` builds its engine |
| Kind of object a provider holds | A file implementing `engine::Kind` and its `Kinds::with` line in its provider's `kinds()` |
| Secret a NixOS unit reads | `modules/<module>/<part>/secrets/<name>.secret` and `systemd.services.<service>.secrets.<name> = "sealed"`, or `"derived"`, `"ed25519"` or `"p256"` with no file (`core/build/nix/modules/nixos/secrets.nix`) |
| Kind of value a host derives by name | A context label beside `DERIVED_SECRET` in `core/identity/src/seed.rs`, and its method on `Seed<Host>` beside `derived_secret` |
| Device a guest's hypervisor gives it | Its key in every guest's file, `modules/hypervisor/nix/darwin.nix` |
| A module's evaluation check | `modules/<module>/nix/checks.nix`, a function of `{ self, inputs, lib, pkgs }` to checks by name, which `nix/checks.nix` adds |
| Thing a host's configuration requires of the locket | A field of `provider::Requirements` and its option in `core/build/nix/modules/requires.nix` |
| Decision `diff` or `deploy` takes before it changes anything | A pure function of what `deploy::observe` read, in `deploy::Plan::new` or on `control::fold::Ref`/`Topology`, refusing with a variant of `deploy::Refusal`, tested as a unit |
| App | A repository of its own, written by `locket new app <name>` from `modules/runner/template/`, and a part of the locket taking its flake as an input |
| Command | Its arguments in `bin/locket/src/main.rs`, its settings in `settings.rs`, and its work in the crate it is about; a command of the deploy pipeline's in `core/deploy` |

## Working here

### Build and test

```sh
nix/cg check -p <crate>     # while writing; the workspace's log crate is `-p log@1.0.0`
nix/cg test -p <crate>

# The rapid gate, before every merge, on an aarch64-linux host.
nix build .#checks.aarch64-linux.{treefmt,clippy,tests}

# The build gate: every check.
nix build $(nix eval --json .#checks.aarch64-linux --apply builtins.attrNames |
  jq -r '.[] | ".#checks.aarch64-linux.\(.)"')

# macOS-only code, in a Mac-local clone.
locket ssh laptop -- sh -c 'cd <clone> && nix develop -c cargo check -p locket-daemon -p locket --all-targets'
```

- Tools load through direnv.
- Agents and the owner run cargo through `nix/cg`: in the worktree's dev shell, one run at a time
  on the machine, and a build directory per worktree, `~/.cargo/build/locket-<worktree>`, given
  as `--config build.build-dir`. Plain `cargo` in the dev shell takes neither the lock nor that
  directory.
- Tests are in-process Rust. Design them so the suite runs in seconds; test behaviour that will
  stay, not code likely to be replaced. No VM tests.
- A locket is tested in one process, on Linux and macOS and in the build sandbox:
  `daemon::test_utils::Locket` runs hosts that each run `daemon::serve` on a `Platform` of the
  test's, over a `nix::test_utils::Store` (nix's worker protocol, in memory) and iroh on loopback.
  `core/deploy/src/locket.rs` runs `deploy`'s steps against it, and `core/daemon/tests/locket.rs`
  converges hosts, runs jobs and moves the log across it.
- A unit is tested against `client::test_utils::Locket`: one host's log and blob store on
  loopback, admitting by the `Declaration` its operator appends.
- The real machines alone show NixOS's switch, trial and boot counting, a Mac's launchd and
  switch, `locket ssh` sessions, relays and direct paths across networks, a booted image, and the
  journal's forwarding.

### Tests

- A test states one rule of the interface it exercises; its name is that rule as a clause. It
  lives with the module whose interface it exercises.
- An error is asserted by its type or variant, never by its text.
- Contract text, what a person reads, is an `expect![[...]]` inline snapshot, one rendering test
  per family of messages.
- A message a test finds wrong is fixed; no variant is added for a test.

### Rules

- Never run a locally built `locket deploy` in `~/code/infrastructure`; measure in a scratch
  clone.
- Never read or print a key, token or `*.secret` file.
- A credential a host, a service or a user on it needs is a part's or user's own
  `secrets/<name>.secret` that the host's configuration names, or a derived one: sealed in the
  repository, opened by that host's key, placed at its path, and found there by the tool that
  needs it. Nothing reads a secret out for a caller, and no token is passed by hand or per
  command. The host's P-256 key of a bucket's name signs the token its services write it with,
  a secret of kind `token`; Google holds only the derived public key.
- A provider account changes only through its files under `accounts/` and `deploy`; `diff` reads
  its state. No provider CLI, dashboard or one-off API call changes or inspects what the locket
  holds.
- An account's token under `accounts/` is never placed on a host.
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
| Versions | The release version is the workspace's `version`, which the package passes as `LOCKET_VERSION` (`identity::VERSION`). A persisted form that changes bumps its `Format::VERSION` |
| Commits | Conventional commits; a breaking change carries `!`. No attribution trailers |

### Errors

- A library returns its crate's `thiserror` enum. A variant exists where a caller acts
  differently, states one condition in one sentence, and carries the specific cause as fields and
  `#[source]`, never as an error's text. `# Errors` names variants.
- A message is lowercase with no trailing punctuation, the thing in backticks, and this layer's
  failure only: never the source's text (the chain prints it), never a join of a list that may be
  empty.
- Transience is `is_transient()` on an error a caller retries, an exhaustive match delegating to
  its sources; retries, log levels, records and exit codes read nothing else.
- `anyhow` in `bin/locket`, `deploy` and `daemon` only, `.context` naming the operation and its
  subject; a refusal a caller or test tells apart is a typed error in the chain (`deploy::Refusal`).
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
N, and the `Run` that built its closure. So a change to a record or to the log's wire reaches the
hosts in two releases:

| Release | Reads | Writes |
|---|---|---|
| N | Versions K and K+1; N-1's records and wire | K |
| N+1 | K+1 | K+1 |

`Format::decode` reads its own version alone, so the release that reads K and K+1 decodes each
explicitly. A new topic is off that path: a previous release's daemon never folds it.

## Release

1. The rapid gate, then the build gate: the package, clippy, every test with the compile-fail
   tests and doctests, and the module evaluations, in the sandbox.
2. Bump the workspace's `version` in `Cargo.toml`, commit `chore: release <version>`, tag
   `v<version>`, push both.
3. In the declaration repository: install the release's `locket`, then `locket diff` and
   `locket deploy`, and commit the lock it wrote.

A base image is released once per tag `image-<n>`: the releaser builds `packages.<system>.image` on
a builder of each Linux platform that has one, uploads each `base-<system>.raw.zst` to the tag's
release with `gh release upload`, points the input `image-<system>` of each uploaded platform at
it, and commits the lock. A platform with no uploaded image has no input.
