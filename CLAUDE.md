# Locket

Run your machines and accounts: NixOS hosts, a Mac and provider accounts, kept in a locket and
opened by one key.

| Document | Holds |
|---|---|
| `README.md` | What a user starts from: terms, the file `locket new` writes, roles, components, commands |
| Crate-level rustdoc | How a component works (`cargo doc --no-deps --workspace`); a command's behaviour is its help |
| This file | The design across crates and the rules for working here |

A fact a test pins is stated by that test. Update a line here when a change makes it false.

## The rebuild

This section is the target the workspace is rebuilt to and the order it is built in. Where it and
a later section disagree, this section holds: a later section describes the tree on `main`, which
is the reference to read and copy from, and is rewritten as its crate lands. It is a clean break:
record formats, ALPNs and the layout are new, nothing is kept for compatibility, and the locket is
initialised again at the cutover.

### The picture

Locket is one key that controls a set of machines and their secrets. It has three layers, each
written against the one beneath and nothing else.

| Layer | Is | Written against | Lives in |
|---|---|---|---|
| Core | The key, the declaration, each host's system, the network, the log and the blob store | nix, NixOS, systemd, iroh | `core/`, `bin/` |
| Module | A unit, a program on a host under its own key and grant; or a provider or driver the operator's `locket` links | The core: `client`, `provider`, the NixOS options below | `modules/` |
| App | A WebAssembly component | WASI alone | a repository of its own |

- The core depends on no module, a module on no other module, an app on nothing of locket.
- Deleting a module's directory leaves a core that builds, tests and deploys: the check `core`.

Three documents carry everything that crosses a boundary, and a fact travels in exactly one.

| Document | States | Written by | Read by |
|---|---|---|---|
| A host's system, its closure | Everything the host runs: its units' programs and their configuration | evaluation | the host |
| The `Declaration`, a record | What every principal must know of the others: the topology, the units and their grants, each host's build | `deploy` | every principal, from the log |
| The requirements | What the locket needs from outside itself: names, DNS records, ports, buckets, machines | evaluation | providers and drivers, in `deploy` |

A module's own configuration is in its host's system, and the core never reads it. What one host's
configuration takes from another's is taken in evaluation, through `systems`.

### Principals

A principal is an ed25519 endpoint id.

| Principal | Key | Named in |
|---|---|---|
| Operator: a `locket` process | The locket's key, pending the test of two processes at one id; else its own, signed by the locket's key | Its id is the locket's; else the admission handshake |
| Host: its daemon | `Seed<Host>` | The `Declaration`'s topology |
| Unit: a systemd service of a host | `Seed<Unit>`, from `Seed<Host>::unit(name)` | The `Declaration`'s units |

```
Seed<Root>           the key
└─ Seed<Locket>      by the locket's name
   └─ Seed<Host>     by the host's name
      └─ Seed<Unit>  by the unit's name
```

`deploy` computes a unit's id from its host's seed, as it computes the host's. A principal on a
host holds one `identity::Credential<L>`: its seed, the locket's name and id, the store hosts' ids when it was
placed, and the relay. The host's is `Credential<Host>`, as on `main`; a unit's is `Credential<Unit>`, which the
host derives from its own and places with its secrets as the systemd credential `locket` of the
unit's service. No unit holds its host's seed. Every derivation label says `locket`.

### Units and grants

```rust
/// A systemd service of a host that joins the locket under its own key.
pub struct Unit {
    pub host: Id<Host>,
    pub name: Name,
    pub id: Id<Unit>,
    pub grant: Grant,
}

/// What a unit may do in the locket.
pub struct Grant {
    /// The prefixes it appends to. No other unit is granted one of them.
    pub append: Vec<Prefix>,
    /// The prefixes it reads beside those.
    pub read: Vec<Prefix>,
    /// The protocols its endpoint serves to the locket's principals.
    pub serves: Vec<Alpn>,
}
```

Every decision is a pure function of the newest `Declaration` (`control::Admission`), taken by the
log, the blob store and each endpoint alike:

| Action | Admitted |
|---|---|
| Connect to an endpoint of the locket | An operator, a host, a unit |
| Append to a core topic | By the core's rule for the topic: `declaration` and `job` an operator, `run` a builder, `status`, `progress` and `diagnostic` a host |
| Append to any other topic, an entry that names a blob included | The one unit granted a prefix of it |
| Read a topic | An operator, any; a host, the core's; a unit, `declaration` and those it is granted |
| Fetch a blob by its hash | Any principal |
| Connect to a unit on an ALPN | Any principal, on an ALPN its grant serves |

`Declaration::new` refuses two units granted one prefix, a prefix within another unit's, and a core
topic granted for appending: a topic has one writer.

### The network: `net`

`net` is the one place iroh is configured and the one way a principal joins the network: the
daemon, a unit and a `locket` process each take an endpoint from a credential.

```rust
/// A principal's endpoint in the locket: its key and the locket's relay, on iroh's own handshake.
pub struct Endpoint { /* iroh's, and what admits its peers */ }

impl Endpoint {
    pub fn builder<L: Level>(credential: &Credential<L>) -> Builder;
    /// Connects to `peer` on `alpn`, waiting no longer than `net::ANSWER`.
    pub async fn connect(&self, peer: EndpointId, alpn: &Alpn) -> Result<Connection>;
    /// The router of this endpoint's protocols, each served to the peers it admits.
    pub fn router(&self) -> RouterBuilder;
}

impl Builder {
    /// Admits the peers `admit` admits, decided in the handshake, before any handler runs.
    pub fn admit(self, admit: impl Admit) -> Builder;
    pub async fn bind(self) -> Result<Endpoint>;
}

/// Decides whether a peer may reach a protocol of this endpoint.
pub trait Admit: Send + Sync + 'static {
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool;
}
```

`net` holds `Alpn`, `Backoff` and, for tests, the loopback endpoint. Cryptography is each library's
own default: iroh's handshake, rustls's provider, russh's key exchange. Locket configures none, bans
no provider and tests no negotiated group. It knows no
record: `control::Admission` implements `Admit`. `log`, `blob` and `ssh` are each one protocol
served on a `net` endpoint and build none of their own.

### Topics

A topic is a path of names (`log::Topic`). The core's are single names (`declaration`, `status`,
`progress`, `diagnostic`, `job`, `run`) and their records are `control`'s. Every other
topic lies under a granted prefix and holds entries (`log::Entry`):

```rust
/// A key's value on a topic, or its removal.
pub struct Entry {
    pub key: String,
    pub value: Option<Bytes>,
}
```

The newest entry of a key is its value: such a topic is a changelog and its fold is a table, as
Kafka Streams names the pair. All state a module or an app keeps on the log is a table. A unit
therefore reads another's topic by a grant and without the other's crate, and what a value means is
its writer's to state.

`log::Log::table` folds such a topic (`log::Table`). The entry's format is the log's own, so its
server reads each entry's key: a later server keeps a topic's newest entry of each key, answers a
key without the reader's replay and compacts the rest, with no change of format. Until then a
table is its reader's fold from the topic's first record, and a topic keeps every entry.

### What a unit is written against: `client`

```rust
/// A unit's place in the locket.
pub struct Client { /* .. */ }

impl Client {
    /// A client of the unit whose credential systemd passes, `locket` in its credentials directory.
    pub fn from_systemd() -> io::Result<Builder>;
    pub fn builder(credential: Credential<Unit>) -> Builder;
    pub fn id(&self) -> Id<Unit>;
    /// The hosts and units of the newest `Declaration`, kept current.
    pub fn topology(&self) -> watch::Receiver<Topology>;
    /// The admission of the newest `Declaration`, with the operators it has verified.
    pub fn admission(&self) -> watch::Receiver<Admission>;
    /// The log: a topic's table, and a batch across topics.
    pub fn log(&self) -> &Log;
    /// The blob store: fetch by hash and add; an entry of a `blobs` topic keeps a blob.
    pub fn blobs(&self) -> &blob::Store;
    /// The unit's endpoint, to dial a principal.
    pub fn endpoint(&self) -> &net::Endpoint;
}

impl Builder {
    /// Serves `handler` on `alpn` to the locket's principals, as `net::Builder::accept` does.
    pub fn accept(self, alpn: Alpn, handler: impl ProtocolHandler) -> Builder;
    pub async fn connect(self) -> Result<Client>;
}

// log
impl Log {
    /// The table of `topic`.
    pub async fn table(&self, topic: Topic) -> Result<Table>;
}

impl Table {
    pub fn get(&self, key: &str) -> Option<Bytes>;
    pub fn keys(&self) -> Vec<String>;
    pub async fn set(&self, key: &str, value: Bytes) -> Result<Offset>;
    pub async fn delete(&self, key: &str) -> Result<Offset>;
    /// Each entry after `offset`, in the log's order.
    pub fn entries(&self, after: Option<Offset>) -> impl Stream<Item = Result<(Offset, Entry)>>;
}
```

A native module is a program whose `main` connects a `Client`, a NixOS module that installs it as
one systemd service and states its unit, and nothing else. It runs as its own user, never root.

### What an app is written against: WASI

An app is a component of standard WASI worlds. Locket defines no interface of its own for one, so
an app is written, built and run with any WASI toolchain and host. The runner (`modules/runner`:
the unit `runner`, one process per host, one wasmtime engine holding every app of the host, each
with its own store limits and epoch deadline) implements each interface over its `Client`:

| An app that | Uses | Which the runner backs with |
|---|---|---|
| Serves HTTP | exports `wasi:http/service` | The names its ingress states, reached on `locket/http/1` |
| Keeps state | imports `wasi:keyvalue/{store, atomics, batch}` | The log: bucket `notes` is the table of topic `<app>/notes` |
| Reacts to state | exports `wasi:keyvalue/watcher` | Each entry of the buckets it watches, in order, one at a time |
| Keeps files | imports `wasi:blobstore` | The blob store, container `c` the table of topic `<app>/blobs/c`, an object's name to its hash |
| Reads settings and secrets | imports `wasi:config/store` | Its `config`, and its secrets as the runner's credentials |
| Logs | `wasi:cli`'s stdout and stderr | The journal |
| Calls out | imports `wasi:http/client`, `wasi:sockets` | Linked only where its options grant them |

- A bucket named with a `/` is a topic of another prefix, opened to read where the app's `read`
  names it and never to write.
- `set` returns once the log holds the entry, and `get` reads the app's own writes.
- The entries a watcher sets while it handles an entry are committed in one batch with its
  position, itself an entry: an entry's effects are committed once.
- A component that imports what the runner does not implement, or what its options do not grant,
  is refused when its host's system is built, by a check of the system, and again at load.
- A failed load fails the runner's reload and so the host's switch, which goes back.

### What a module states to the core

NixOS options are the whole surface.

```nix
locket.units.<name> = {                 # a unit and its grant
  service = "<name>";                   # its systemd service
  append = [ "<prefix>" ];
  read = [ ];
  serves = [ "locket/http/1" ];
};
systemd.services.<service>.secrets.<name> = "sealed";   # or "derived", "ed25519", "p256"
locket.persistence.{directories,files,exclude}          # what the host keeps across boots

locket.requires = {                     # what the host needs from outside the locket
  names = [ "mail.example.com" ];       # a name that resolves to the host
  records = [ { name; type; value; } ]; # a DNS record
  buckets.<name>.services = [ "<service>" ]; # object storage services write
  buckets.<name>.every = "1d";          # how often they write a snapshot, if they do
};                                      # and the ports of networking.firewall

locket.ingress = {                      # what the host offers through the locket's edge
  http.<name>.unit = "<unit>";          # HTTPS for the name, to the unit on `locket/http/1`
  tcp = [ { name; port; local; implicit-tls; } ];   # a public port, to a port of its loopback
};
```

- The core declares `locket.ingress` and a module implements it, as Kubernetes declares Ingress and
  a controller implements it. The host that enables `gateway` reads every host's ingress through
  `systems`, routes it, and requires the names and ports of its own host. An ingress no host
  implements is refused in evaluation.
- A module's NixOS module is `modules/<module>/nix/module.nix`. `lib.compose` imports every one
  into every host, as nixpkgs imports its module list; each is inert until its own options are set
  (`locket.gateway.enable`, `locket.runner.apps`).
- An app is declared in a part like any other configuration: its flake as the part's input, and
  `locket.runner.apps.<name> = { component; config; read; watch; ... }` with its
  `locket.ingress.http` names.

### What is outside the locket: `provider`

```rust
/// What a host, or the locket beside its hosts, needs from outside the locket.
pub struct Requirements {
    pub names: BTreeSet<DomainName>,
    pub records: Vec<Record>,
    pub ports: Ports,
    pub buckets: BTreeMap<Name, Bucket>,
}

/// Holds accounts outside the locket to what it requires.
#[async_trait]
pub trait Provider {
    /// Reads what the accounts hold and returns the changes that make them what `required` states.
    async fn plan(&self, required: &Required) -> Result<Plan>;
    /// Makes the changes of `plan`, one the owner saw, reporting each as it ends.
    async fn apply(&self, required: &Required, plan: &Plan, report: &mut dyn FnMut(&Change, &Outcome)) -> Result<()>;
}

/// Owns the whole lifecycle of the machines of one kind.
#[async_trait]
pub trait Driver {
    /// The kind, as a host's `machine = { <kind> = { .. } }` names it.
    fn kind(&self) -> &'static str;
    /// Reads the machines of its kind and returns the change of each host's: create, update,
    /// replace, or delete one of a host the locket no longer has that carries the locket's mark.
    async fn plan(&self, required: &Required) -> Result<Machines>;
    /// Makes one planned change; a machine it creates or replaces boots `boot`.
    async fn apply(&self, required: &Required, host: &Name, change: &Change, boot: Option<Boot<'_>>) -> Result<Outcome>;
    async fn reach(&self, host: &Host) -> Result<Reach>;
}
```

A provider and a driver plan in the same words (`provider::Change`, `Action`, `Outcome`).
`deploy` prints a provider's plan and counts its changes and never reads into them; a machine's
change is shown on its host's line. `bin/locket`
registers the providers and drivers its cargo features link, on by default. A requirement no
provider satisfies and a machine kind no driver makes are refusals of `diff`, each naming the
feature. The core holds the driver of a machine that exists already.

### The locket's file

| Table | Key | States |
|---|---|---|
| `[locket]` | `name`, `nixpkgs`, `nix-darwin`, `relay`, `state-version`, `modules` | As on `main` |
| `[roles]` | `store` | The hosts that hold the log and the blob store: known before anything is evaluated, so stated here. Every other role is a NixOS option |
| `[hosts.<host>]` | `system` | Its platform |
| | `machine = { <kind> = { .. } }` | Where its driver makes it; absent for a machine that exists |
| | `description`, `modules`, `users` | As on `main` |

A table under a kind is the provider's or driver's grammar: the core reads the kind and hands the
table over. `accounts/` is the `accounts` module's directory, read by it alone; the core opens a
sealed token there for it. `apps/`, `[roles] gateway` and a host's `apps` are gone: the edge is the
host that enables `gateway`, and an app is a part.

### Programs

| Program | Runs | As |
|---|---|---|
| `locket` | The operator's commands: `deploy`, `diff`, `status`, `ssh`, `build`, `logs`, `new`, `seal`, `key`, `update` | Whoever holds the key |
| `locket-daemon` | On every host: join, seat, converge, switch, journal, secrets | Root, over systemd or launchd (`daemon::Platform`) |
| `locket-builder` | On a host that sets `locket.builder.enable`: takes jobs, builds through the nix daemon, appends each run | The core's own unit `builder` |
| `locket-runner`, `locket-gateway` | A module's unit | Its own user |

The programs are built from one source, the one the generated flake names, and are separate
binaries: the operator's holds no switch and a host's no evaluation.

A build is a job (`control::Job`, `control::Run`), and there is one path: `deploy` submits each
host's system as a job and `locket build` submits what it is given; a builder of the job's platform
takes it and appends its outcome. A builder is a host that sets `locket.builder.enable`, on Linux
or a Mac, and builds for its own platform; a `Declaration` with a host whose platform no builder
has is refused, as is a job for such a platform. No host builds outside a job.

The blob store is iroh-blobs' own store on a store host's disk, sized by the machine's table. A
bucket is a backup: a service on the store host copies the log's and the blob store's directories
to a bucket it requires with `locket.requires.buckets`. A store backed by a bucket is iroh-blobs'
to provide (its issue 163); locket writes no store backend. A host's journal entries of the locket's units reach the locket
one way, forwarded to `diagnostic`, which `locket logs` reads; no protocol queries a journal.
The log has no key of its own: it is served by the store hosts at their own ids, the first of
`roles.store` leading and the others replicas that follow it and serve reads. A principal dials the
first store host of the newest `Declaration` it holds, and on a refusal that names another leader,
or no answer, reads `declaration` from the other store hosts it knows. The `Declaration` that names
a new first store host is the last record the old leader accepts; the old leader then follows the
new one, which leads once it holds that record. A host is named first only after a declaration that
had it as a store host. A store host that starts reads `declaration` from the other store hosts
before it leads.

A blob is kept while the log names it, and that is the one rule: the closures of the newest
declarations and of the runs the core keeps, and every hash an entry holds in a topic with the
segment `blobs` (`<prefix>/blobs/<name>`, an entry's value a hash and its format). Appending such
an entry is what the grant's `append` admits; there is no tag protocol. A blob added and not yet
named is kept for a bounded time.

### Layout

```
core/identity      seeds (with Seed<Unit>), ids, names, sealing, Credential<L>, Format
core/net           a principal's endpoint, Alpn, Admit, Backoff
core/nix           kept
core/log           kept, served on net, with Topic, Entry and Table
core/blob          `main`'s object, served on net: the blob store
core/ssh           kept, served on net
core/control       the control plane's state: the core's records, topology, units, grants,
                   admission, jobs, and the pure decisions folded from them
core/closure       kept
core/client        a unit's place in the locket
core/provider      Requirements, Provider, Driver
core/declaration   the locket's file, the tree walk, secrets
core/build         the generated flake, evaluation, each host's configuration and requirements, images
core/build/nix     lib.compose, the core's options, the NixOS and darwin modules
core/daemon        `locket-daemon`
core/builder       `locket-builder`
core/deploy        one module a stage: observe, plan, provide, create, publish, follow; render
bin/locket         the operator's composition: commands, and the modules its features link
bin/launcher       kept
modules/runner     `locket-runner`; the flake template `app`
modules/gateway    `locket-gateway`: the edge, and the forwarder to a host's loopback ports
modules/accounts   Provider of Cloudflare, GitHub, Google Cloud and Resend; Driver `google-cloud`; `cost`
modules/hypervisor Driver `hypervisor`; a guest's and its Mac's modules
```

### The path

Built bottom-up along the dependency order, in waves: the steps of a wave run together, each on
crates whose dependencies have landed, so every step is written against code that compiles. A step
is written fresh against this section, with `main`'s tree open beside it to copy from where its
code fits the new interface. It lands on `rebuild` when its tests and clippy pass and its public
interface has been read against this section; the gate (`treefmt`, `clippy`, `tests`, `deny`, and
the packages once they exist) runs on a builder behind it and is fixed on the step's branch if it
fails.

| Wave | Step | Builds | Checkpoint |
|---|---|---|---|
| 0 | ground | `rebuild` holds the kept crates alone | Their tests pass (landed) |
| A | network | `Seed<Unit>`, `Credential<L>`; `net`; `log`, `blob` and `ssh` served on it; `log`'s `Topic`, `Entry`, `Table`; `control`; `closure` | The table of principal and action as a test; golden formats; replay; a log server that admits a host and a unit and refuses a stranger |
| A | declare | `provider`, `declaration`, `build` and its Nix | A fixture locket evaluates: its `configuration.json` holds its units and requirements; an ingress with no implementer is refused; Rust reads what Nix writes |
| B | client | `client` | A unit sets and gets in its table, is refused outside its grant, a second unit reads it by a grant, a handler is reached by principals alone |
| B | daemon | `daemon`, `builder` | Three nodes on a fake platform: converge, trial and confirm, the log handed over, a job taken and run, a unit's `Client` joined with the credential the node placed |
| B | accounts | `modules/accounts` | Its fakes: plan and apply as `Provider`, an instance as `Driver` |
| B | hypervisor | `modules/hypervisor` | A guest's driver over a fake hypervisor |
| C | operator | `deploy`, `bin/locket` | A deploy from files to switched hosts in process; the check `core`; the packages build |
| C | runner | `modules/runner` | The template app serving HTTP over its table under the runner and under `wasmtime serve` |
| C | gateway | `modules/gateway` | Edge to forwarder to a loopback port; edge to a unit on `locket/http/1` |
| D | whole | The pieces together; the declaration repository rewritten | A deploy onto a daemon, a runner and a gateway on separate endpoints, the app answering through the edge; `locket diff` evaluates every host and plans no change to an account it cannot explain |
| E | scratch, then cutover | A scratch locket on real machines; then the lockets initialised again and deployed | With the owner |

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
| locket | Hosts that share one log, and the file that states them. | `declaration::Locket`, resolved onto its hosts |
| host | A machine in a locket. | `Seed<Host>` |
| chain | Several lockets under one key, one file each in `chain/`. | `Seed<Locket>` per locket |
| unit | A systemd service of a host that joins the locket under its own key and grant. | `locket.units.<name>`; `build::Unit` |
| requirement | What a host, or the locket beside its hosts, needs from outside the locket. | `provider::Requirements`, gathered as `provider::Required` |
| provider, driver | What holds accounts outside the locket to the requirements; what makes the machines of one kind. | `provider::Provider`, `provider::Driver` |
| key | The one secret a person holds, `~/.config/locket/key` or `LOCKET_KEY`. | `Seed<Root>` |

## Layout

In dependency order; "The rebuild" lists the crates still to land:

```
core/identity/      seeds (`Seed<Unit>` among them), ids, names, sealing, `Credential<L>`, the persisted Format, Report
core/net/           a principal's endpoint from its credential, `Alpn`, `Admit`, Backoff, loopback for tests
core/ssh/           SSH over a stream on a net endpoint: keys a seed derives, sshd per connection, the client session
core/nix/           the nix daemon's protocol, evaluation, flakes, profiles, a Mac's switch
core/log/           the log's client (writer, fold, `Table`) and its server on fjall, asking an `Authorizer`; `Topic`, `Prefix`, `Entry`
core/blob/          the blob store over iroh-blobs: fetch, pull only, and keeping what the log names (`Content`, `Kept`)
core/control/       the control plane's state: the records, the topology with units and grants, admission, jobs, the folds and decisions
core/closure/       a nix closure as a hash sequence: added from nix's store, installed into it
core/client/        a unit's place in the locket: its endpoint from its credential, its fold of `declaration`, the log, its blob store
core/provider/      Requirements, Required, Provider and Driver, Existing; `Image`, stamped with a host's credential, and the volume that carries one
core/declaration/   the locket's file, the tree walk, secrets, accounts/ handed over
core/build/         the generated flake, evaluation, each host's configuration.json, images
core/build/nix/     lib.compose, lib.locket, lib.outputs, lib.modules, the core's options, the NixOS and darwin modules
core/deploy/        `diff` and `deploy`, a module a stage: evaluate, provide, observe, plan, create, publish, follow, render; `status` and build jobs
modules/gateway/    `locket-gateway`, the unit `gateway`: the edge, HTTPS by ACME and TCP by name or port, and the forwarder to a host's loopback ports
modules/hypervisor/ the driver `hypervisor` of guests on a Mac; a guest's NixOS module and its Mac's darwin module
modules/runner/     `locket-runner`, the unit `runner`: the host's apps, WASI components, in one wasmtime engine over its client; `template/`, the app a person starts from
bin/locket/         `locket`, the operator's program: its commands, and the providers and drivers its features link
bin/launcher/       `Locket`, launchd's daemon on a Mac: runs the process, forwards SIGTERM; TCC names it
modules/accounts/   the Provider of Cloudflare's, GitHub's, Google Cloud's and Resend's accounts; the Driver `google-cloud`; cost; `locket-token`
nix/                locket's packages, checks and development shell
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
accounts/                           the `accounts` module's directory, read by it alone
```

- `accounts/`, `modules/` and `users/` are shared by a chain's lockets.
- `declaration::Accounts` hands `accounts/` over whole and opens a sealed file there
  (`accounts/<names>/<name>.secret`) for the module that holds the accounts.
- `locket` finds the nearest `locket.toml` or `chain/` from the current directory or `-C`. A
  command on a host with no files reads `/etc/locket/membership.toml`.

### The locket's file

| Table | Key | States |
|---|---|---|
| `[locket]` | `name` | The locket's name, in `locket.toml` alone |
| | `nixpkgs`, `nix-darwin`, `relay` | The inputs and the relay |
| | `state-version` | One per class of host the locket has; a host states none |
| | `modules` | Modules whose parts' `locket` module states what the locket requires beside its hosts |
| `[roles]` | `store` | The hosts that hold the log and the blob store; the first leads the log. Every other role is a NixOS option |
| `[hosts.<host>]` | `system` | Its platform |
| | `machine = { <kind> = { .. } }` | Where its driver makes it; absent for a machine that exists |
| | `description`, `modules`, `users` | A line on what it is for; the modules and users it takes |

A table under a kind (`provider::Table`) is that provider's or driver's grammar: the core reads
the kind and hands the table over.

### Parts

```nix
{ inputs?; nixos?; darwin?; locket?; }
```

| Attribute | Is | Evaluated by |
|---|---|---|
| `inputs` | Flake inputs, written into the generated flake and handed to each module | `build` |
| `nixos`, `darwin` | The module of a host's class | `lib.compose`, for each part a host takes |
| `locket` | What the locket requires beside its hosts, `locket.requires` | `lib.locket`, by `lib.evalModules`, for each part of `[locket] modules` |

### What a module states

The options of "What a module states to the core", with these the core adds:

| Option | States |
|---|---|
| `systemd.services.<service>.secrets.<name> = "credential"` | The unit's `Credential<Unit>`, which the core sets as `locket` of each unit's service, placed at `/run/locket/units/<unit>` |
| `locket.ingress.controller` | Set by the module that implements every host's ingress, on its host; an ingress while no host sets it is refused |
| `locket.builder.enable`, `locket.builder.package` | The core's unit `builder`, the service `locket-builder`, on NixOS or a Mac; it builds for its host's platform. On NixOS its user is one of the nix daemon's `trusted-users`, which `AddToStoreNar` of a job's closure needs |
| `locket.requires.records.*.value = { public-key = "<name>"; }` | A record of the public key of the host's `ed25519` secret `<name>`, as a DKIM record publishes it (`provider::Value::PublicKey`); `build::required` derives the key into `provider::Host::public_keys`, and the provider writes the record's text |
| `locket.roles.store` | Read-only: the store hosts' names, `[roles] store`, the same on every host; empty on the base system |
| `locket.persistence.mounted` | Absolute paths another filesystem holds, such as a guest's shares: no directory or file at or below one is kept, the users' included, in `environment.persistence` and `kept` alike |
| `locket.secrets.<name>` | A user's secret, `true` or `{ path; }` |
| `locket.gateway.enable` | The host is the edge: the module `gateway` sets `locket.ingress.controller` and runs the unit `gateway`; see "Gateway" |
| `locket.gateway.relay.enable` | On the edge: the locket's relay, iroh's relay server in `locket-gateway`, at the name of `[locket] relay`; see "Gateway" |

`lib.compose` imports every `modules/*/nix/module.nix` of locket's source into every NixOS host
and hands each module `systems`, every host's system by name. Each host's toplevel links
`configuration.json` (`build::System`): `units`, `requirements`, `modules`, `users`, `files`,
`secrets`, `user-secrets`, `inputs`, `sources`, and on NixOS `mounts` and `persistence`. A refusal is an
assertion, evaluated by the toplevel and by `configuration.json` alike (`lib.asserts.checkAssertWarn`),
on either class: a unit name or prefix out of its grammar, two units of one service, an ingress to
a unit the host lacks, an unimplemented ingress, a host whose platform no builder has, a record of
the public key of no service's `ed25519` secret, and each module's own. Every NixOS host's firewall
admits its endpoint's UDP port, `net::PORT`, so its required ports hold it.

### Secrets

A host reads only the secrets its configuration names, and only its listed modules' and users'
own: `declaration` rekeys each for the host, `build`'s modules keep the named ones in its closure,
and the host's opener places them.

## Identity

```
Seed<Root>           the key
└─ Seed<Locket>      by the locket's name
   └─ Seed<Host>     by the host's name
      └─ Seed<Unit>  by the unit's name; its host derives it
```

Derivation and the credential each principal holds (`Credential<L>`, of which a host's derives
each of its units') are `identity`'s; a principal's endpoint is built from its credential alone
(`net::Endpoint::builder`). The log has no key: a credential carries the store hosts' ids when it
was placed, and a host's membership those of the system it runs.

## Hosts

Every host runs `locket-daemon` as root, one process over its service manager behind
`daemon::Platform` (systemd on NixOS, launchd on a Mac). It joins with the host's
`Credential<Host>`; holds its seat in the log, leading or following it on a store host
(`daemon::seat`); serves the blob store, and ssh to operators and hosts alone; folds the log and
converges the host to the newest `Declaration`; and appends `Status` and `Progress`. Before a
unit's service starts it opens the host's secrets and places the unit's `Credential<Unit>` at
`units/<unit>`: on NixOS `locket-daemon secrets`, under `locket-secrets.service`; on a Mac the
daemon itself at its start, below `/Library/Application Support/locket/secrets`. The daemon's
state directory (`daemon::Layout`) is the daemon's alone: the log, the blob store, the sshd files,
the trial and the journal's cursor.

### How a machine comes to exist

One way for each place a host runs: a Mac by `deploy` on it, a machine of its own from
`locket build image`, a guest by `deploy` on its Mac, a cloud host by the driver of its machine's
kind (`accounts::Compute` for `google-cloud`). A new NixOS host boots the base image and converges
from it, unless it is the bootstrap: the first store host, or a host no other host builds for
(`build::boots_own_image`); images are `build`'s.

A guest is a host whose `machine = { hypervisor = { host, memory, disk } }` names its Mac,
`nested-virtualization` optional (`hypervisor::Guest`). Its Mac alone makes and reaches it (`hypervisor::Hypervisor`): the disk is
the image copied with the guest's credential on its ESP, at `/var/lib/locket/guests/<name>/disk.raw`,
and the guest's sshd is reached by `hypervisor connect`; elsewhere the guest is reached on the
locket's network alone. The Mac's system reads each guest's system through `systems` and writes
the hypervisor's file of it and its launchd agent (`modules/hypervisor/nix/darwin.nix`); the
guest's system imports the hypervisor's guest module and states its devices and shares
(`locket.displays`, `locket.sound`, `locket.shares`; `nix/module.nix`), each refused on a host
that is no guest.

### Accounts

`modules/accounts` is one `provider::Provider`, `accounts::Accounts`, over every account of
`accounts/`, and one `provider::Driver`, `accounts::Compute`, of the machines of kind
`google-cloud`. The provider maps what the locket requires onto its accounts in one place
(`accounts`'s `locket`): a name to an address record in the zone that holds it, of its host's
Compute address; a record to a record there, a host's record of the value
`{ public-key = "<secret>"; }` as the DKIM key record (RFC 8463) of its `ed25519` secret's public
key; a host's ports to its instance's firewall rule; a
bucket to a bucket `<project>-<locket>-<host>-<bucket>`, with the workload identity pool and
provider its service's tokens pass, in the project the host's machine runs in, or else the one
project the locket's cloud hosts run in. What a requirement asks that no account holds is a note
and left out of the plan's `satisfies`, which `deploy` refuses; what no account may hold as stated
(one name of two hosts, a record twice) refuses the plan. A zone's settings, an organization's
repositories and a Resend team's domains are their account files' own, and so is how a zone serves
a record: `[records."<name>".<TYPE>]` in `accounts/cloudflare/<zone>.toml` states its `ttl` and
`proxied`, Cloudflare's automatic TTL unproxied otherwise. Each kind of object is an engine kind
(`accounts`'s `engine`), planned and applied once over typed state. An object in a shared account
that another locket marks is never changed or deleted, and a declared object at its name is
refused naming that locket.

The driver makes an instance from the host's image, kept in the project as `<locket>-<digest>`, or
from the snapshot its table restores, with the host's credential on a volume its first boot takes;
the driver holds a made instance to its table in place, deletes one to replace it, and deletes
the instance, marked by the locket, of a host the locket no longer has. An instance no host of
the locket names and that it does not mark is never planned.

Each of a bucket's services writes it through `modules/accounts/nix/module.nix`: the host's
`"p256"` secret of the bucket's name, and an `external_account` credential whose executable,
`locket-token` (the package `locket-token`), signs a token Google's STS exchanges. The project is
derived as the provider derives it, from the host's machine table or the locket's cloud hosts, and
its number is read from `accounts/google-cloud/<project>.toml`, which every module takes as
`accounts`; no part states either. A bucket's `every` states how often its services write a
snapshot; the project's read notes a bucket whose newest object under `snapshots/` is older than
twice that.

### Google Cloud objects

A project holds a chain's lockets: each object is named after its locket and marked with its id,
everything else of a managed kind is removed, and another locket's objects are left.

A host's `machine = { google-cloud = { .. } }` may state `snapshots = { every, keep }`: a snapshot
schedule, a Compute Engine resource policy attached to its boot disk, whose retention deletes each
snapshot, also once the disk is gone. A schedule no host declares is kept until its last snapshot
expires, since a deleted schedule's snapshots stay for good. `restore = "<snapshot>"` makes the
host's instance from that snapshot: an instance whose disk was not made from it is replaced, and
one whose disk was is unchanged, so the key may stay or go once the host runs.

A snapshot is crash-consistent: the disk as a power cut would leave it (Hyperdisk takes no
guest flush). Each store on it recovers as from a crash: the log holds every batch it
acknowledged (each commit syncs); the blob store is consistent and may lack recent blobs, which
it fetches again as the log names them; Stalwart's RocksDB recovers a
consistent prefix that may lack mail accepted in the seconds before.

## The log

One totally ordered store of records, each under a topic.

It is written one way, `log::Writer::commit` of a batch stored whole or not at all, and read one
way, `log::Log::fold`; batches are stored at least once, so every fold is idempotent (`log`).

- Every decision is a method of `control::fold::Ref` and reads time only from records, so a log
  replays to the same decisions.
- Every persisted value is an `identity::Format`: a version, then postcard.

### Records

| Record | Holds |
|---|---|
| `Declaration` | The topology (hosts, store hosts, units with their grants), each host's derivation, closure and platform, and the relay |
| `Status` | What a host runs, or failed to switch to |
| `Diagnostic` | A journal entry |
| `Progress` | A stage of a host's way to its system (build, fetch, switch, confirm) with its counts: derivations built, as nix's `Builds` activity reports them, and bytes of the closure held |
| `Entry` | A key's value or its removal on a topic of a unit's prefix: an app's bucket `<app>/<bucket>`, and its watcher's position of each bucket it watches on `<app>` |
| `Job` | Derivations to build on one platform: each host's system, which `deploy` submits, or what `locket build` submits; or its withdrawal |
| `Run` | A builder's take of a job, then its outcome: each output's closure, or why it failed |

### Moving the log

Each store host serves the log at its own id (`log::server::Server`): one leads and takes appends,
the others are replicas that follow and serve reads (`log::server::Role`). A principal dials the
first store host it knows, its credential's and its host's membership's, and a store that takes
no append names the leader it knows (`log::Log`). A `Declaration` that names another host first
in `store` moves the log: it is the last record the leader takes, stored in the batch that stops
its appends (`log::Authorizer::leader`, `control::Admission`'s), and the former leader then
follows the host named, which leads once it holds that record. `control::fold::Ref::kept` refuses
naming first a host that was not a store host of the newest `Declaration`. A store host that
starts as the leader, or holding the record naming it, asks the other store hosts first and
follows one that holds a later record naming a leader (`log::server::Server::run`).

### Restoring the log

Restoring the log's host from a snapshot takes the log back to the snapshot: the records appended
after it, a later `Declaration` and every host's statuses since, are gone. The store records the
machine it runs on, a Compute Engine instance's id, and opened on another machine it takes a new
log id before it serves (`log::server::Server::machine`), so every replica discards its copy and
every fold refolds from the first offset, as of a log found empty again. Each host then reconciles
to the newest `Declaration` the restored log holds, which may be an older system than the one it
runs; the next `deploy` brings them forward.

## Deploy

### Stages

`deploy` and `diff` are one pipeline (`deploy::Deploy`), a module of `core/deploy` a stage, over
the providers and drivers `bin/locket` links (`deploy::Linked`) and the locket's evaluation
(`build::Evaluate`):

| Stage | Does |
|---|---|
| `evaluate` | Each host's system, the requirements, and the notes of the files: a user missing a secret `locket.secrets` names, a secret no host reads, an entry nothing names (`deploy::Declared`) |
| `observe` | The log's folds and the systems the newest `Declaration` names (`deploy::Observed`) |
| `machines` | Each driver's plan of its machines (`deploy::Driven`), the images the created and replaced ones boot, and each change made |
| `provide` | Each provider's plan against the requirements (`deploy::Provided`) |
| `plan` | Pure: one line per host against the newest `Declaration`, its machine's change beside it, and the refusals (`deploy::Plan::new`) |
| `publish` | The `Declaration`, its closures held by a store host, the unbuilt systems as jobs |
| `follow` | Each host's phase until it runs its system, fails, or `deploy::QUIET` passes |
| `render` | The plan, the live table and the summary |

1. `deploy` plans and prints what `diff` prints. It asks once on the terminal when something
   changes; `-y` skips the question, and with no terminal and no `-y` it is refused. A plan that
   reboots a host, or deletes a machine, asks under `-y` too, naming the hosts, unless `--reboot`,
   or `--delete`, is given.
2. Refusals are `deploy::Refusal`, before anything changes: a requirement no linked provider
   satisfies and a machine kind no linked driver makes, each naming its cargo feature; a log
   moved to a host that held none of it; a relay other than the newest `Declaration`'s. A driver
   that fails to plan fails `diff` and refuses `deploy`.
3. It builds the images of the machines it creates or replaces, deletes machines (an address in
   use is not deleted), applies each provider's plan, then creates, updates and replaces
   machines, each with the change its driver planned.
4. It publishes: appends the `Declaration` conditional on the newest one it planned against
   (`Refusal::Superseded` otherwise), serves each closure until a store host holds it, and submits
   each system no job has built, queued or runs as a `Job` per platform
   (`control::fold::Ref::unbuilt`, by derivation), so a deploy that changes nothing builds
   nothing. A store host whose machine it changed is asked again every 2 seconds, for up to
   `deploy::QUIET`, while it does not answer; any other unanswered log fails the publish at once.
5. A builder of the platform takes the job and appends its `Run`; each host installs its
   system's closure, switches, and appends a `Status`, which `follow` reads.

- A closure is one iroh-blobs hash sequence, verified by BLAKE3. One path installs it: the blob
  protocol (`blob::ALPN`) from the providers, the closure's producer among them, into a store
  host's blob store and from there into nix's store. Any other host, and a store host whose blob
  store holds a closure whole but fails to read a blob (a data file lost under it), installs
  straight into nix's store.
- Each host appends a `Progress`, best-effort (`daemon`), which `status` shows until the host's
  `Status` names its system.
- The operator connects with the admission handshake: a fresh key signed by the locket's
  (`control::admission::operator`), bound on the relay and store hosts of the locket's
  membership (`deploy::Reach`).

### The tool deploys itself

The generated flake's input `locket` is the running binary's own source: the package is built
with `LOCKET_SOURCE`, the `path:` reference of this flake's source in the store, which the binary
references and so keeps in its closure (`build::inputs::source`; a cargo build names its own
checkout). The configurations, the records and the hosts' processes are therefore of the
deploying binary's commit, and the lock follows the binary. No input pins locket and no schema
number is compared. Upgrading is installing a new `locket` and deploying.

### The switch

A NixOS host switches through a transient unit with a trial. The target's process confirms it in
its reconcile's own switch, reached as the next deploy reaches it: the log folded, the nix daemon
answering, systemd's manager starting a transient unit over the connection it keeps. A process
that cannot confirms nothing; it records why, and the switch fails with that cause and goes back.
A Mac runs `darwin-rebuild`'s commands as root, in a process group of their own under a lock, with
no trial (`daemon`). A store host creates the log's replica before it switches to a system that
names it one. A system that drops or changes a
filesystem of the running one is committed and booted into, and one is refused while `/pool`
holds an entry no path it keeps holds whose tree holds data, a file of nonzero length or a link
but one into `/nix/store`, naming each (`daemon`); empty directories and files,
which systemd and NixOS create at boot, lose nothing.

### Build jobs

A build is a job, one path: `deploy` submits each host's system and `locket build` what it is
given as a `Job` that one builder of their platform takes and runs (`control::job`, `builder`).
The builder is the core's unit `builder`, `locket-builder`, on `client`, `nix` and `closure`: a
systemd service of its own user on NixOS, a launchd daemon running as root on a Mac, reading the
credential the daemon places. Its platform is its host's, as the newest `Declaration` names it. It
finishes a job it took before it takes another, takes the oldest open job of its platform with a
`Taken` run conditional on the `run` topic's newest record, installs each target's `.drv`
closure unless nix's store holds the output or the `.drv`, builds through the nix daemon, adds the
log and each output's closure to its blob store, and appends the `Finished` run once, which names
them; it holds them for `blob::UNNAMED` while the store hosts fetch them. A job of a platform
no builder has is refused (`control::Job::submit`), and no host builds outside a job.

## Services on a host

| Protocol | ALPN | Served by | To |
|---|---|---|---|
| The log | `locket/log/1` (`log::ALPN`) | Every store host, at its own id; the leader takes appends | Endpoints admission admits, each request by `control::Admission` |
| Admission | `locket/admission/1` (`control::admission::ALPN`) | Every endpoint of the locket | Any peer: an operator presents the locket's signature |
| Blobs | `blob::ALPN`, iroh-blobs' own | Every host; pull only | Endpoints admission admits |
| HTTP for an ingress name | `locket/http/1` (`gateway::HTTP`) | The unit the name's ingress states; `runner` (`runner::ALPN`) for an app | Any principal, by the unit's grant; the edge forwards to it |
| TCP for an ingress port | `locket/tcp/1` (`gateway::TCP`) | The unit `gateway` of a host with a TCP ingress, not the edge | The edge's unit `gateway` alone |
| SSH | `locket/ssh/1` | Every host (`ssh::Server`) | Operators and hosts; a unit reaches the log and blobs alone |

### Blob store

The blob store is iroh-blobs' own store on each host's disk (`blob::Store`). A fetch first takes
the content's verified sizes and writes nothing unless the disk has room for it whole
(`blob::Error::Full`). A peer waiting for a host to hold a blob (`blob::Store::await_completion`),
as `deploy` waits for its closures and an app's producer for the blobs its outputs name, sees it
held once that host's disk holds it whole.

A blob is kept while the log names it. An entry of a topic with the segment `blobs`
(`<prefix>/blobs/<name>`) names its value, a `blob::Content` (a hash and its format), provided by
its author; the core's records name the closure of each build of the newest `Declaration`,
provided by its operator, and each closure a run built of one, provided by its builder
(`control::fold::Ref::blobs`). A store host's daemon folds every record of its own copy of the
log (`log::server::Server::records`) into a `blob::Kept` (`Kept::insert_record`), adds the core's,
keeps exactly that as one iroh-blobs tag per name (`blob::Store::keep`), and fetches each content
from its provider; iroh-blobs' own collector deletes what no tag or temporary tag holds, a hash
sequence's tag holding every blob it lists. A blob added and not yet named is held for
`blob::UNNAMED` (`blob::Store::keep_unnamed`), in which a store host fetches it.

### SSH

`locket ssh` is the one way into a host: russh's client in the binary speaking to one OpenSSH
`sshd -i` per stream, with keys the host's seed derives and no client file (`ssh`). A guest's sshd on vsock is
`locket-daemon sshd`, one such `sshd -i` on its standard streams, of the files the daemon wrote.

### Journal

A NixOS host forwards its locket units' journal entries to the log as `Diagnostic`s, each once:
the cursor of the last entry the log took is saved, and the forwarder resumes after it
(`daemon::systemd::journal`). `locket logs` reads the `diagnostic` topic; no protocol queries a
journal, and journald alone holds the rest.

### Apps

An app is a WebAssembly component of standard WASI worlds, run by the host's unit `runner`
(`modules/runner`, crate `runner`, program `locket-runner`): one process and one wasmtime engine
for every app of the host, each instance in a store of its own bounded by its app's memory and
yielding at each epoch. `locket.runner.apps.<name>` states an app: its `component`, `component.wasm`
of the package its flake builds; its `ingress` host names, which become `locket.ingress.http`
names to the unit; its `config` and `secrets`, which `wasi:config/store` gives it; the buckets it
`watch`es; the prefixes it `read`s; and its `outgoing` grants, `http` and `sockets`. The unit
appends to each app's prefix and `runner/<host>`, reads the apps' `read` prefixes, and serves
`locket/http/1`. Its configuration is `/etc/locket/runner.toml` (`runner::Config`); a change to it
reloads the service, whose `ExecReload` runs `locket-runner check` before it sends `SIGHUP`, so a
component that does not load fails the switch; the system's build runs the same check
(`system.checks`). `runner::check` refuses a component that imports what the runner does not
implement or its options do not grant, naming the import.

- HTTP: each bidirectional stream of `locket/http/1` is one HTTP/1.1 connection, each request
  routed by `Host` to the app whose ingress names it, in a new instance. `Forwarded` is kept
  from a unit named `gateway` in the topology, the edge's unit, whose grant serves nothing; from
  any other caller, and where the edge states none, it names the calling endpoint.
- State: `wasi:keyvalue@0.2.0-draft`, the version `wasmtime serve` implements. Bucket `b` of app
  `a` is the table of topic `a/b`, `""` names `default`, and a name with `/` is that topic, opened
  read-only where `read` holds it. Writes return once the table holds them; `increment` keeps a
  value's decimal text under a lock of its topic, the runner being the topic's one writer.
- Watchers: each watched bucket's entries are handed in order, one at a time, each to a new
  instance whose writes are held and committed in one batch with the bucket's position, the entry
  of key `<topic>` on topic `<app>`, which no bucket names. A trap is retried after a backoff; a
  value an `increment` read that changed before the commit hands the entry again, as does the
  runner stopping while it handles one. A commit whose answer the log loses is retried after a
  backoff unless the runner's fold of `<app>` then holds its position; if the log stored it and
  the fold has not received it, the entry's writes are committed twice, `increment`s adding again.
- Files: `wasi:blobstore@0.2.0-draft`, its values streamed through `wasi:io` 0.2. Container `c`
  of app `a` is the table of topic `a/blobs/c`, each object's entry its `blob::Content`, which
  each store host keeps while the entry names it, fetched from the runner. An object's size is its
  blob's; its time of writing is not kept and reads as 0. A watcher's writes to a container are not
  committed with its position.
- A request's body is at most `runner::BODY`, 16 MiB; an object at most its app's memory.
- stdout and stderr are lines to the journal with the field `app`.

### Gateway

The edge is the host that sets `locket.gateway.enable`; its module implements every host's
`locket.ingress`, read through `systems`, and sets `locket.ingress.controller`. One program,
`locket-gateway`, the unit `gateway`, runs on the edge and, as the forwarder, on every other host
with a TCP ingress; its configuration is `gateway::Config`, a JSON file of its host's system,
whose `edge` names the edge's unit on a forwarder and is absent on the edge.

- The edge binds 80, 443 and each TCP ingress's port with `CAP_NET_BIND_SERVICE` as its only
  ambient capability; it requires every ingress name and admits those ports, which no other module
  of its host opens.
- On 443 it terminates TLS on rustls's defaults for each HTTP name, with a certificate by ACME
  (TLS-ALPN-01, Let's Encrypt) cached in its state directory, and forwards each request as
  HTTP/1.1 on one stream of `locket/http/1` to the name's unit, with `Forwarded`; 80 redirects.
- A TCP ingress with `implicit-tls` is routed by its ClientHello's name, untouched, a plain one by
  its port, to its host's forwarder on `locket/tcp/1` behind a PROXY protocol version 2 header
  (client, edge port, `PP2_TYPE_AUTHORITY` the name); the forwarder delivers it, header first, to
  its loopback port. The edge's own host's ingress it delivers itself.
- `locket.gateway.relay.enable` runs the locket's relay, iroh's relay server (`iroh_relay::server`),
  in `locket-gateway` on the edge, at the name of `[locket] relay` (`https://<name>/`, the one
  place it is stated; `gateway::Relay`). The edge routes the name on 443 by its ClientHello to the
  relay's HTTPS port on 127.0.0.1, holds its certificate by ACME as an HTTP name's, answers iroh's
  captive portal probe (`GET /generate_204`) for it on 80, and the relay's QUIC address discovery
  is on UDP 7842 under the same certificate.
- The relay admits by one rule (`control::Admission::relays`): a principal of the newest
  `Declaration`, or an endpoint whose relay auth token is the locket key's signature over its id,
  which an operator's endpoint carries (`control::admission::operator`); and the edge's own unit
  and the store hosts its credential names, through which the unit connects before it holds a
  `Declaration`.
- The edge binds, starts the relay and serves first, and connects its unit's client, retrying
  after a wait on any failure; it exits when the relay stops.
- A port is one ingress's, or several's each with `implicit-tls` under a name of its own; 80 is the
  edge's and 443 is shared by the HTTP names. Evaluation refuses otherwise, and an HTTP ingress
  whose unit does not serve `locket/http/1`.

## Commands

`deploy`, `diff`, `status`, `cost`, `ssh`, `build`, `logs`, `new`, `seal`, `key` and `update`: flat, with
`-C <DIR>` the one option. A command takes a locket as an argument where one is needed (`ssh` as
`<locket>/<host>` when a host's name is not unique on the chain). `bin/locket/src/modules.rs` links
each module's providers and drivers by its cargo feature, each line marked `# module`; `cost`
reads with `accounts` and is refused, naming the feature, without it. A host's programs are their own binaries.

## Not built

| Area | Not built |
|---|---|
| Chain | Deploying every locket of a chain in one command; a locket key handed to someone who runs one locket; catching a record two lockets of a chain both derive |
| Log | Recovering a log whose leader is gone for good, which takes no `Declaration` naming another; finding the log for a principal whose known store hosts have all left `store` while it was away, until its credential is placed again; moving the log to a host the same `deploy` creates; compaction of the `progress` topic, whose superseded records the log keeps |
| Hosts | Trial activation on macOS; tunables; moving a host with `snapshots` to another region, whose schedule is replaced while its disk still holds it |
| Mail | Stalwart (`stalwart_1`, RocksDB) acknowledges mail before its write-ahead log is synced (default `WriteOptions`, `wal_bytes_per_sync` 1 MiB, and no setting to sync), so a snapshot or a power cut can lose mail accepted in the seconds before it; synced commits in Stalwart's store, or a store that syncs each commit (PostgreSQL), would close it |
| Apps | A watcher's commit whose answer the log loses and whose fold lags: committed twice, which a conditional append on the log's server would close. A watcher's writes to a container committed with its position. An app's outbound HTTP through the gateway |
| Gateway | `status`'s roles column, read from the topology, which does not hold `gateway`. Once outbound traffic needs the role in the log, it enters the `Topology` over two releases. An operator's relay token, which never expires and admits its id until the locket's key changes |

A third-party service's own outbound connections are not routed by locket: they are its module's
concern.

Stored on purpose: a host's journal cursor, a switch's trial, and the role of a log's store, its
newest record naming a leader, and the machine it runs on.

## Invariants

| Invariant | Held by |
|---|---|
| Decisions are pure | `core/control/clippy.toml` refuses `now()`; `control/tests/replay.rs` |
| Illegal states do not compile | `core/*/tests/ui`, held by `trybuild` |
| A persisted value has one encoding | `control/tests/golden.rs` and each format's known-answer test |
| Nix reads what Rust writes, and Rust what Nix writes | `build/tests/configuration/`, `BLESS=1`; `build/tests/composed/<host>/configuration.json`, the `configuration` check's `passthru.composed` |
| Failures are records | `deploy::locket::{failed_build, failed_switch}`; the daemon's `failed_switch_*` and `failures_render`, the builder's failed run |
| A trial confirms only a process that can take the next deploy | `daemon`'s `systemd::platform` tests `trial_is_confirmed_by_the_reconcile_that_reaches_its_switch` and `trial_stays_unconfirmed_while_systemd_refuses_a_call`, over a fake systemd that refuses what systemd refuses |
| Derived, not stored | `deploy::locket::wiped_state`; a store host's tags, what its copy of the log names (`daemon::kept`) |

## Where the next thing goes

| The next | Goes in |
|---|---|
| Place a host runs | A variant of `declaration::Machine`, and its row in `core/deploy/src/create.rs` |
| Kind of host | A class in `core/build/nix/compose.nix` with its `modules/<class>/`, and a `Platform` in `daemon` |
| Role | A variant of `declaration::Role`, its `Definition` (what it does, what it requires of a host and of the locket, what it enables, when it is needed) and the hosts it admits; a refused host prints that definition |
| Record | A `log::Payload` with its topic, its writers by `control::Admission`'s core rule, and its decisions on `control::fold::Ref`, or, for a topic folded apart as `progress` is, pure functions beside its fold |
| Provider of an account `accounts/` holds | A module of `modules/accounts` implementing `engine::Provider`, a file per `engine::Kind`, its name in `accounts::provider` and its arm in `Accounts::engine` |
| Kind of object a provider holds | A file implementing `engine::Kind` and its `Kinds::with` line in its provider's `kinds()` |
| Secret a NixOS unit reads | `modules/<module>/<part>/secrets/<name>.secret` and `systemd.services.<unit>.secrets.<name> = "sealed"`, or `"derived"`, `"ed25519"` or `"p256"` with no file (`core/build/nix/modules/nixos/secrets.nix`) |
| Device a guest's hypervisor gives it | An option of `modules/hypervisor/nix/module.nix`, beside its default in `devices` there, and its key in the guest's file in `modules/hypervisor/nix/darwin.nix` |
| A module's evaluation check | `modules/<module>/nix/checks.nix`, a function of `{ self, inputs, lib, pkgs }` to checks by name, which `nix/checks.nix` adds |
| Kind of value a host derives by name | A context label beside `DERIVED_SECRET` in `identity::seed`, through `Seed<Host>::derived` |
| Thing a host's configuration requires of the locket | A field of `build::Requirements`, read by `diff` |
| Decision `diff` or `deploy` takes before it changes anything | A pure function of what `deploy::observe` read, in `deploy::Plan::new` or on `control::fold::Ref`/`Topology`, refusing with a variant of `deploy::Refusal`, tested as a unit |
| Command | Its arguments in `bin/locket/src/main.rs`, its settings in `settings.rs`, and its work in the crate it is about; a command of the deploy pipeline's in `core/deploy` |

## Working here

### Build and test

```sh
nix/cg check -p <crate>     # while writing; the workspace's log crate is `-p log@1.0.0`
nix/cg test -p <crate>

# The rapid gate, before every merge, on a builder of the locket.
locket build .#checks.aarch64-linux.{treefmt,clippy,tests}

# The build gate: every check.
locket build $(nix eval --json .#checks.aarch64-linux --apply builtins.attrNames |
  jq -r '.[] | ".#checks.aarch64-linux.\(.)"')

# macOS-only code, in a Mac-local clone.
locket ssh laptop -- sh -c 'cd <clone> && nix develop -c cargo check -p daemon -p locket --all-targets'
```

- Tools load through direnv.
- Agents and the owner run cargo through `nix/cg`: in the worktree's dev shell, one run at a time
  on the machine, a build directory per worktree, `~/.cargo/build/locket-<worktree>`, given as
  `--config build.build-dir`, and dependencies shared between worktrees through the dev shell's
  sccache, which hashes the `CARGO_*` environment. Plain `cargo` in the dev shell shares sccache
  and neither the lock nor the build directory.
- Tests are in-process Rust. Design them so the suite runs in seconds; test behaviour that will
  stay, not code likely to be replaced. No VM tests.
- A locket is tested in one process, on Linux and macOS and in the build sandbox:
  `daemon::test_utils::Locket` runs hosts that each run `daemon::serve` on a `Platform` of the
  test's, over a `nix::test_utils::Store` (nix's worker protocol, in memory) and
  iroh on loopback. `core/deploy/src/locket.rs` runs `deploy`'s steps against it, and
  `core/daemon/tests/locket.rs` converges hosts, runs jobs and moves the log across it.
- A unit is tested against `client::test_utils::Locket`: one host's log and blob store on
  loopback, admitting by the `Declaration` its operator appends.
- The real machines alone show NixOS's switch, trial and boot counting, a Mac's launchd and
  switch, `locket ssh` sessions, relays and direct paths across networks, a booted image, and the
  journal's forwarding.

### Tests

- An error is asserted by its type or variant, never by its text.
- Contract text, what a person reads, is an `expect![[...]]` inline snapshot, one rendering test
  per family of messages.
- A test lives with the module whose interface it exercises.
- A message a test finds wrong is fixed; no variant is added for a test.

### Rules

- Never run a locally built `locket deploy` in `~/code/infrastructure`; measure in a scratch
  clone.
- Never read or print a key, token or `*.secret` file.
- A credential a host, a service or a user on it needs is a part's or user's own
  `secrets/<name>.secret` that the host's configuration names, or a derived one: sealed in the
  repository, opened by that host's key, placed at its path, and found there by the tool that
  needs it. Nothing reads a secret out for a caller, and no token is passed by hand or per
  command. What writes to a host's bucket reads the host's `"p256"` secret of the bucket's name
  and signs its own tokens with `locket token`; Google holds only the derived public key.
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
| Formats | TOML for configuration, postcard on the wire and at rest, JSON where nix speaks it; an app's value as its WAVE text, wasmtime's `wave` |
| Versions | The release version is the workspace's `version`, which the package passes as `LOCKET_VERSION` (`identity::VERSION`). A persisted form that changes bumps its `identity::Format` version |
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
N and the `Run` that built its closure. So every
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
  takes it from a signed process alone. So the apps' `<app>/position` and `<app>/<name>` topics
  are written once the log's host runs a release that admits hosts to them; likewise a builder's
  `run` records, so `locket build` refuses a job no builder took until the log's host and a
  builder run a release with jobs.

In flight, the credential's relay:

| Release | Does |
|---|---|
| This | Reads a `Declaration` stating its relay (version 2) and writes version 1 |
| Next | `deploy` states the relay (`Declaration::with_relay`), publishes a relay change through the old relay and has `diff` wait on each host's `Status` on the new one; deletes `core/deploy/src/credentials.rs`, its `Remote`, and the `credential` change of `diff` |
| After | Reads version 2 alone and drops version 1's `Fields`/`First` |

## Release

1. The rapid gate, then the build gate: the package, clippy, every test with the compile-fail
   tests and doctests, and the module evaluations, in the sandbox.
2. Bump the workspace's `version` in `Cargo.toml`, commit `chore: release <version>`, tag `v<version>`, push
   both.
3. In `~/code/infrastructure`: install the release's `locket`, then `locket diff` and
   `locket deploy`, and commit the lock it wrote.

