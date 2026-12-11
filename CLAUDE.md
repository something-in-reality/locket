# locket

Locket makes a set of machines one computer. One declaration states every machine and everything
that runs. Every machine runs the same small kernel. Everything the system does is a component: a
stateless function behind typed interfaces, reaching only what its world imports. The kernel links
each import to the export the declaration derives. What happened is in one log, and all state is a
fold of it.

The interfaces are the WIT under `locket/wit`. What is signed, logged or sent is the crate
`schema`. A component is written against the crate `locket`. Their rustdoc is the reference, and
this file is the design.

## Rules of the design

1. Everything is a component. A component is its world: the interfaces it imports and exports.
2. An interface is typed WIT in WASI 0.3's idiom: `async` functions, `stream` and `future`. A
   WASI 0.3 interface is used unchanged. Where WASI has an interface only as a 0.2 draft, locket
   writes it in 0.3's idiom under the draft's names, and takes WASI's own once it is published.
   Where WASI has none, a package of locket's is written as WASI's are.
3. A component is stateless. State is an event in the log or an object. `log` and `object` alone
   own files.
4. A component is self-contained. A behaviour that needs two components is audited.
5. A boundary is real when what is behind it can be swapped: a bucket for a disk behind `object`,
   one DNS vendor for another, `nixos` for `nix-darwin`, a cloud for a Mac's hypervisor.
6. An implementation is WebAssembly, or native code linked into the kernel. No caller can tell:
   both are reached through the same interfaces. WebAssembly is the default. Native is chosen
   where the ecosystem's own solution is native: `log` (fjall, openraft), `object`
   (`object_store`), `proc`, `ssh` (OpenSSH), and the kernel's own requests.
7. Standard names. Nothing is coined.
8. State is derived. A system is a function of the locket's files, a host of the log, a decision
   of the log's folds. Every key is a function of the one key, a principal and an algorithm.
9. One path. Where two mechanisms do one job, one is deleted.

## The model

| The computer's | Is |
|---|---|
| Processes | Components; a world is a component's whole authority |
| System calls | WASI's interfaces |
| Memory | The log: one ordered record of events |
| Files | Objects, their content named by hash |
| Boot configuration | The declaration, one signed value |
| Package manager | nix; a host fetches from the builder of its platform |
| Daemons | Controllers, which converge on the log |
| Drivers | Providers, `proc`, `nixos` |
| Network edge | `reverse-proxy` |
| Root of trust | The one key |
| Root user | The operator, who holds the key |

Three things are written. Locket itself is the kernel on every host and the components of its
release: one version, one package, not configured. A module is a person's nix configuration of a
host, and evaluates with nix's own tools. An app is a person's WebAssembly component, written
against WASI.

One loop runs the system: the locket's files are evaluated once, the declaration is stated,
signed and handed to every host, each builder builds what its platform needs, every kernel and
controller converges on the declaration, and what happened is published back.

There is one way to reach anything: a request, the call of one function of an interface, from a
component that imports the interface to the component that exports it, where a route binds the
two. A function takes typed values and returns typed values. A `stream` among them carries bytes
in order, with backpressure, and ends clean or with an error. A request reads the same whether
its handler is WebAssembly or native, on this host or another.

| | In a request | Kept |
|---|---|---|
| A typed value | A parameter or a result | An event, in the log |
| Bytes | A stream | An object, in the store |

A request is answered and forgotten. An event is a fact the log keeps. An object is content the
store keeps while an event names it.

## What a world states

| A world imports | Served by | Within a grant of |
|---|---|---|
| `wasi:clocks`, `wasi:random`, `wasi:cli` | The kernel | |
| `wasi:sockets` | The kernel | The ports it listens on and the addresses it reaches |
| `wasi:filesystem` | The kernel | Directories of the host |
| `wasi:http/client` | The kernel | The hosts it calls |
| `wasi:config/store` | The kernel | The component's settings |
| `locket:identity` | The kernel | The audiences it may ask a token for |
| `locket:keyvalue` | `log` | The topics it reads and writes, each a bucket |
| `locket:blobstore` | `object` | Containers |
| `locket:proc/proc` | `proc` | Programs |
| `wasi:http/handler` | The component a request's hostname belongs to | |
| An interface of a package | The component that exports it | |

| A world exports | And so |
|---|---|
| `wasi:cli/run` | Is run once loaded |
| `wasi:http/handler` | Handles the requests for its hostnames |
| `locket:keyvalue/watcher` | Is told each change of the topics it watches |
| An interface of a package | Handles its requests |

WASI's are 0.3.2 (`cli`, `clocks`, `filesystem`, `http`, `random`, `sockets`) and
`wasi:config@0.2.0-rc.1`. `locket:keyvalue` and `locket:blobstore` are WASI's drafts of those
names written in 0.3's idiom, and each gives way to WASI's own 0.3 package when one is published.
There is no messaging interface: a component that acts on events watches a topic and records what
it has done as an event.

## Vocabulary

Use these words and no others for these things.

| Word | Meaning |
|---|---|
| host | A machine |
| role | What a host is to the locket: `log`, `object`, `builder`, `edge` |
| module | Nix configuration that says what a host is |
| kernel | The one native program on a host, `locketd`; "Linux" where Linux's kernel is meant |
| component | A named thing the kernel runs, defined by its world |
| app | A component a person writes, placed by `locket.toml` |
| world | A component's WIT file: the interfaces it imports and exports |
| package, interface | A named, versioned set of interfaces; a set of typed functions |
| route | An import bound to the export that serves it |
| grant | The scope of an import: what it may name of the machine, the internet or the log |
| request, response | One call of an exported function, and its result |
| topic, event, key, offset | A named ordered stream, one record of it, its key, its position |
| retention, compaction | What a topic keeps: its events for a period or forever; the newest of each key |
| object, container | Content with a name; a named set of objects, which is a topic |
| bucket | A vendor's object store, stated by a module or as a host's `objects` |
| hostname | A name the edge serves |
| principal | Who makes a request: a component on a host, the operator, or nobody |
| operator | Whoever holds the locket's key, and runs the `locket` command |
| controller | A component that watches state and reconciles toward it |
| provider, resource, owner | A component for one vendor; a thing it manages; what marks a resource as the locket's |
| account | One account of a vendor, stated under `accounts/<vendor>/` |
| declaration, serial | The whole system as stated, signed by the locket's key; its version |
| key | The one secret a person holds; every other key derives from it |
| credential | A secret handed to a unit, as systemd names it |
| chain | Several lockets under one key, one file each in `chain/` |

## The locket's files

A locket is a directory, and a standard flake.

| Path | Holds |
|---|---|
| `locket.toml` | The locket: its name, its hosts, its apps |
| `chain/<name>.toml` | A locket of a chain, in place of `locket.toml`, named by its stem |
| `flake.nix`, `flake.lock` | Nix's own: the inputs, and locket's function of this directory as the outputs |
| `modules/<module>/<part>/` | A NixOS or nix-darwin module of a host: `default.nix` (`{ nixos?; darwin?; }`), `secrets/`, `home/`; or `<part>.nix` alone |
| `users/<user>/` | A user: `default.nix`, `secrets/`, `home/` |
| `accounts/<vendor>/` | A vendor's accounts: `<account>.toml`, `token.secret` |

| Table | Key | States |
|---|---|---|
| `[locket]` | `name` | The locket's name, by which its key derives |
| | `relay` | The hostname its relay is served at; optional |
| `[hosts.<host>]` | `platform` | Nix's system |
| | `machine` | What makes it, `{ <vendor> = { account, … } }`; absent for a machine a person brings |
| | `roles` | Of `log`, `object`, `builder` and `edge` |
| | `objects` | Where an `object` host keeps content, `{ <vendor> = { account, bucket } }`; absent, its disk |
| | `modules` | The modules it is: `<module>/<part>`, or `<module>` for every part of it |
| | `users` | The users it has |
| `[apps.<app>]` | `source` | A flake reference |
| | `hosts` | Where it runs |
| | `hostnames` | The hostnames it serves |

- Nix reads the files once. The flake's output `locket` is each locket's file as nix read it and,
  for each host, its system, platform, hostnames, secrets, buckets and firewall. The command
  evaluates that output and `manifest` holds every rule over it. Nothing else reads
  `locket.toml`. Hosts are ordered by name.
- The flake's other outputs are nix's standard ones, `nixosConfigurations` and
  `darwinConfigurations`. Nix's tools build a host's system with no command of locket's.
- A role places locket's components: `log` the log's store; `object` the objects the log names;
  `builder` `nix`, the first builder of a platform building for it; `edge` `reverse-proxy` and
  the relay. A component of locket states where it runs and its settings in its own
  `component.toml`. No file of the locket names a component of locket.
- Everything a module says to locket is under `locket.<attr>`, and is plain nix beside it:
  - `locket.users`: the host's users, as the file states them.
  - `locket.hostnames."<hostname>" = { ports = { "<port>" = <port on its host>; }; records = [ { type; value; } ]; }`:
    a hostname the edge serves by forwarding each port, and the DNS records it carries.
  - `locket.secrets.<name> = { owner ? null; }`, with a read-only `path`: a sealed file. A unit
    reads it by its own `LoadCredential`; locket derives the readers and their restarts from
    those entries.
  - `locket.buckets.<name> = { vendor; account; }`, with a read-only `directory` holding the
    bucket's URL and credential.
- Persistence is impermanence's own option, `environment.persistence."/persist"`, written by
  the module that owns the state. Locket classifies nothing and backs up nothing: a module backs
  up `/persist` to its bucket with its own tool. `log` writes its store as a snapshot file
  hourly, which a backup copies in place of the live store.
- A sealed file lies beside its owner: `users/<user>/secrets/<name>.secret`,
  `modules/<module>/<part>/secrets/<name>.secret`, `accounts/<vendor>/token.secret`. It is sealed
  under the key by `locket seal PATH`, and there is no other kind of secret. A key a vendor
  issues is sealed the same way.
- `accounts/<vendor>/<account>.toml` states the account's own settings. A hostname's records go
  to the zone that is its longest suffix. A locket has no domain of its own.
- A hostname is served once: by an app, or by the ports of one module's `locket.hostnames`.
  Records may be stated for any name. A fact lives with its thing, and nothing is defaulted.
- A chain's lockets share `modules/`, `users/` and `accounts/`. Each is deployed by its own
  command, and a command names a locket where a host's name is not unique (`[LOCKET/]HOST`).

## The tree

`nix/tree.toml` states each crate's dependencies on the tree, and `tests/tests/tree.rs` holds
cargo's metadata to it.

| Path | Holds | Depends on, of the tree |
|---|---|---|
| `identity/` | The key and what derives from it: seeds, ids, keys by principal and algorithm, tokens, sealing, signatures | Nothing |
| `schema/` | What is signed, logged or sent: `Declaration`, `Principal`, the events of locket's topics, each request generated from the WIT by its build; `test`, the canonical locket as values | `identity` |
| `locket/` | What a component is written against: the WIT under `wit/`, WASI's packages pinned under `wit/deps`, its bindings, typed topics over `locket:keyvalue`, settings | `schema` |
| `net/` | Hosts joined: an iroh endpoint from a credential, a message with its streams, and the network in memory | `identity`, `schema` |
| `log/` | The log: its store on fjall, replication on openraft, its own protocol, and `locket:keyvalue` over them | `schema`, `net` |
| `object/` | Objects on `object_store`, and `locket:blobstore` over them | `schema`, `net`, `log` |
| `ssh/` | The remote shell: the client session, and `sshd` per request | `identity` |
| `kernel/` | The one native program, `locketd`: wasmtime, WASI and `proc` under grants, the link, delivery to watchers, admission by the declaration, the native components joined | All of the above but `locket` |
| `manifest/` | What nix prints of the locket's files as types, and the declaration they state | `identity`, `schema` |
| `provider/` | What the provider components share: a resource's plan and apply, JSON over `wasi:http`, the disk | `locket` |
| `nix-store/` | What the nix components share: nix through `proc`, the store's requests, the switch's target | `locket` |
| `components/<name>/` | One WebAssembly component: `world.wit`, `component.toml`, `src/lib.rs` | `locket`, `provider`, `nix-store` |
| `examples/<name>/` | The verification tool: a prover and a site, and `verify`, what the two share | `locket`, `verify` |
| `bin/locket/` | The `locket` command: the operator in front of a kernel of its own | `identity`, `schema`, `net`, `log`, `ssh`, `kernel`, `manifest` |
| `tests/` | The crate `locket-test`: a whole locket in one process, and the tests that cross a component | Any |
| `nix/` | The package, the image, the modules, the flake's function (`lib.nix`), the checks, the scripts | |

`/home/dyl/code/locket` is the live tree until the hosts are upgraded to this branch.

## Crates

- A crate is one thing that stands alone, and the table above is every dependency it may have on
  the tree. `kernel`, the command and `tests` alone join crates.
- What a crate needs of the rest it states as a trait of its own, in the terms of what it does.
  `kernel` implements each.
- A component, native or WebAssembly, is its world, and its crate holds all of its own logic. It
  implements each interface it exports as the trait generated from the WIT: `wit-bindgen`'s in a
  component, wasmtime's `bindgen!` in a native crate. No type of an interface is written by hand:
  `schema`'s build generates each request a native crate or the command sends.
- `kernel` holds no logic of a component's. It constructs each, implements the traits they state,
  and links them.
- A crate's public interface is what its `lib.rs` shows. A module of mechanism is private. A
  caller that needs more shows the interface is wrong, and the interface is redesigned. An item
  public for a test alone is a defect.
- A type is in `schema` only where it is signed, logged, or sent between two crates or two hosts.

## Interfaces

- A world is WIT as WASI writes it: kebab-case names, `namespace:package@version`, small
  interfaces, shared types through `use`, a `///` on every item. A built component's imports and
  exports are its world's (`tests/tests/worlds.rs`).
- A route binds an import to the component that exports its interface. A component calls only
  what its world imports, and the kernel links each import when it loads the component. There is
  no authorization step. A request from another host is admitted where the declaration derives
  the same route. A request from the operator is admitted.
- Where several components export one interface, the declaration says which a request reaches: a
  website by its hostname, a provider by its resource and account.
- A grant scopes an import that names what it reaches as it runs: a directory, a port, a host, a
  program, a topic, a container, an audience. An import with no grant reaches nothing. A
  directory's grant may name the setting that holds its path, and a port's the setting that holds
  its number. A grant of sockets may be the declaration's hostnames: on an edge, the ports they
  are served at. A container's grant is its topic's.
- An interface one WebAssembly component exports to another passes values and `stream<u8>`, a
  stream with its end as `tuple<stream<u8>, future<result<_, error>>>`, and no `resource`. Each
  of its functions returns `result<_, error>`, `error` being `retry(string)` or `reject(string)`
  of `locket:component/types`. A request the kernel cannot deliver is answered `retry`.
- An event's value is bytes. Each of locket's topics holds postcard of one Rust type of `schema`.
  A topic's name carries its major version, a changed shape is a new name, and a test beside each
  type pins its structural hash.
- A principal is `component(placement)`, `operator` or `anonymous`. The kernel names it for
  every request and admits by it. `log` stamps each event with it.

## The kernel

One operation: deliver a request from a principal to the export a route binds.

Its promises: a component reaches nothing outside its world; every request has a principal that
cannot be forged; a component that fails is restarted; the host runs exactly what the newest
signed declaration states.

- It is one crate over `net`, `log`, `object` and `ssh`, and one program, `locketd`, run by the
  unit `locket.service`; the command links it as a library.
- It applies the newest declaration whose signature the locket's key made and whose serial is
  above the one it holds, from the log or handed to it by any peer. It keeps that declaration on
  disk, so a host starts without the log.
- It is the WASI host, and serves each WASI import within its grant. `wasi:cli`, `wasi:clocks`
  and `wasi:random` are served to every component. Outbound HTTP is its own sender over rustls
  with `aws-lc-rs`, the one cryptography provider of the tree.
- It serves `locket:identity`: `key`, `token(audience)` and `sign`, from the key the host's seed
  derives for the calling principal.
- It links a package's import to the component that exports it, copying the values and piping
  the streams between the two instances, on one host or across two.
- A component's source is native, the release, or a store path. A component of the release is
  installed with the package; an app is a store path its host fetches from its builder. A
  component whose file has not arrived is waiting, not failed.
- A component runs as one long-lived instance per host, serving requests concurrently, with its
  memory bounded. An instance is replaced once its replacement runs. A trapped instance is
  restarted with backoff, and its requests in flight are answered `retry`. A `wasi:cli/run` that
  returns an error is restarted the same way; one that returns has finished until its
  declaration changes.
- It is itself a component, `kernel`, native and on every host: it reads `locket:declaration`,
  publishes `locket:status` and `locket:diagnostic` (its components' standard error), handles a
  declaration handed to it, and answers the one it keeps.
- A kernel is made one of two ways: a host's, from the host's credential; or the operator's,
  from the locket's key, which runs the providers its files' accounts state, acts as the
  operator, and publishes no status.
- It knows nothing of nix, of vendors, or of what a topic holds.
- Between kernels, on one iroh endpoint whose key is the host's, there are two protocols: the
  request, and the log's own. A request is one bidirectional QUIC stream carrying the sender,
  the target, the interface, the function and the values, and each `stream` among the values is
  a QUIC stream of its own. Values cross as postcard. A partition, a trap or a stopped kernel
  ends a request and its streams with an error.
- An endpoint is a member where the newest declaration lists its key, or its key is the
  locket's. The locket's relay admits members alone. A request is admitted by its route, and a
  declaration by its signature, from anyone.
- WIT is the boundary between a component and its kernel. iroh is the boundary between two
  kernels. Neither appears in the other.

## The components

| Component | Runs on | Is | Does |
|---|---|---|---|
| `kernel` | Every host | Native | Runs the host's components |
| `log` | Every host | Native | Keeps the ordered record of events, on the `log` hosts |
| `object` | Every host | Native | Reads and writes objects; on an `object` host, keeps those the log names |
| `proc` | Every host | Native | Runs the programs a component's grant names |
| `ssh` | Every host | Native | Gives the operator a shell |
| `nix` | Builders | WebAssembly | Builds what its platform's hosts need; serves `locket:nix/store` |
| `nixos`, `nix-darwin` | Every host | WebAssembly | Switches the host to its declared system |
| `secrets` | Every host | WebAssembly | Places the host's opened secrets and keeps its tokens fresh |
| `reverse-proxy` | The edge, and each host that serves a module's hostname | WebAssembly | TLS, certificates, routing by hostname, forwarding a port |
| `cloudflare` | The command | WebAssembly | Publishes records; keeps a zone's settings |
| `github` | The command | WebAssembly | Keeps an organisation, its members and its repositories |
| `google-cloud` | The command | WebAssembly | Makes machines, buckets and the identity pool; answers what they cost |
| `hypervisor` | The command, on a Mac | WebAssembly | Makes and deletes guests |

### `log`

Promises: one total order; an event acknowledged is held by a majority of the `log` hosts; an
append may be conditional on its key's newest event; a replay reaches the same decisions; a `log`
host lost loses nothing, and its leader is replaced without a person.

- An event is on a topic at an offset, with a key, stamped with its author and the log's time,
  which is the kernel's one clock. A key's newest event is its value, and a removal is an event.
- A producer appends: `locket:keyvalue`'s `set` and `delete`, and its `swap` where the append
  holds only while the key's newest event is the one read.
- A reader opens a topic as a bucket: `get`, `exists`, `list-keys`. One that exports `watcher`
  is told each key's newest event, first as the topic stands and then as it changes, one at a
  time, and never an event a newer one has replaced. There is one read of the log, a
  subscription, and a table is its fold.
- A topic states its retention: forever, a period, or compaction.
- The store is fjall on each `log` host. openraft replicates it among the `log` hosts the
  declaration lists, which are its membership: the leader converges on that list whenever it
  differs. Every other host's `log` is their client. A new log is begun only by a locket's first
  declaration; a `log` host that returns with an empty store joins as a new member.

### `object`

Promises: content is verified against its hash as it is read; an object is kept while the log
names it; an `object` host never fills its disk with what nothing names.

- A container is a topic, and an object an event of it naming its content's hash and size.
- A host of role `object` keeps content by hash: under its state directory, or in the bucket its
  `objects` states. It fetches what the log names and it lacks from another `object` host, and
  deletes what nothing has named for a day.
- Every other host reads and writes through an `object` host, as a request, and keeps nothing.

### `nix`, `nixos`, `nix-darwin`

Promises: a derivation is built once, by the builder of its platform; a switch is atomic, tried,
and reverts itself; a failure is an event.

- There is no cache. `nix` serves `locket:nix/store` (`requisites`, `missing`, `export`,
  `import`) over `nix-store --export` and `--import`. The command copies derivations to each
  platform's builder, and a host fetches a path from the builder.
- `nix` builds what the declaration names for its platform and records each build on
  `locket:build`. It answers `retry` while a path is building and `reject` once its build
  failed. A builder that lacks an output it recorded builds it again.
- One rule decides whether work is taken again: `due(serial, attempt)`, over the attempt the log
  holds for the declaration's serial.
- `nixos` reads what the host runs from the host, fetches the system the declaration names, and
  switches with a rollback timer: a switch that is not confirmed reverts. A system that changes
  Linux or a filesystem is booted into, by systemd's boot counting. It publishes each stage on
  `locket:switch`. `nix-darwin` does the same with no rollback.

### `reverse-proxy`, `secrets`

Promises: every hostname is HTTPS with a certificate nobody asked for; only the edge is reachable
from the internet; a secret reaches the one host that needs it.

- `reverse-proxy` on the edge holds ports 80 and 443, and each port a module's
  `locket.hostnames` states. It terminates TLS for an app's hostname, obtains certificates by
  ACME (events on `locket:certificate`), and hands each request to its imported
  `wasi:http/handler`, which the kernel links to the app the hostname belongs to. Inbound TLS is
  parsed in its sandbox.
- A hostname a module serves is forwarded: by its port, or by its ClientHello where several
  share the port, to the port the module states on the host that serves it, behind a PROXY
  protocol header. To another host the connection is one request, a `CONNECT` through
  `wasi:http/handler`, admitted from an edge's alone.
- No host but the edge admits a port from the internet. The edge's firewall is its own
  `networking.firewall`.
- The edge's module installs iroh's relay server at the locket's `relay`.
- `secrets` writes the settings sealed to its host, which the kernel opens, into a memory
  filesystem, and rewrites each token file a bucket's credential reads.

### Providers and the command

Promises: nothing outside the locket changes before a person has read the plan; a provider
touches only what it owns; a deploy refuses before anything changes, or converges; the same
command makes the first host and changes the hundredth setting.

- A provider exports a resource's interface (`locket:machine`, `locket:dns`, `locket:bucket`,
  `locket:account`), all of one shape: plan, then apply, by one diff of what is stated against
  what is held. It is granted its API host and its token, and nothing else. It records itself as
  the owner of what it makes and changes nothing it does not own.
- A bucket's access is federated where the vendor allows: the host's `secrets` asks
  `locket:identity` for a token, which the vendor exchanges. No vendor key is stored for it.
- A provider that exports `locket:cost` answers what an account was charged, by month.
- A machine keeps one address, which its provider reserves. A machine whose zone or platform
  changes is replaced, and shown so in the plan. Its image is built by nix when a plan makes it.
- The `locket` command is run by the operator, on any machine. It runs a kernel of its own in
  its process, which is no host and is in no declaration: its endpoint's key is the locket's.
  That kernel runs the provider of each account under `accounts/`. The command alone reads the
  key, and alone opens an account's token, which reaches no host. A subcommand opens only what
  it uses.
- A deploy: evaluate the files; state the declaration, before the operator's kernel starts, so
  a refusal changes nothing; show the declaration's changes, every grant and each provider's
  plan; on consent, apply the plans; sign the declaration and keep it; hand it to each host;
  publish it; copy the derivations to the builders; follow `locket:build`, `locket:switch` and
  `locket:status` until every host runs it, or nothing has moved for ten minutes. A failed build
  fails the deploy and changes no host. A declaration equal to the one running is not signed
  again. A locket's first declaration is serial 1.
- The commands: `deploy`, `diff`, `status`, `logs`, `ssh`, `new`, `seal`, `key`, `update`,
  `cost`. It exits 0 converged, 1 failed, 2 usage, 75 unfinished, 130 interrupted.

## The declaration

The files, evaluated: its serial; hosts with their keys, platforms, systems (a store path and its
derivation), machines, `objects` and the hostnames their modules serve; the `log` hosts, the
`object` hosts, the builders and the edges; components with their source, world, hosts,
hostnames, settings and grants; and topics with their retention. The native components are
placed by no file: each runs on every host.

- A setting is a value, or bytes sealed to each host that runs the component.
- A hostname derives its DNS record, its certificate and its route. The hostnames point at the
  edge.

| Topic | Key | Holds | Retention | Producer |
|---|---|---|---|---|
| `locket:declaration@2` | none | The signed declaration | Forever | The command |
| `locket:build@1` | A derivation | A build's serial and stage, then its outcome | A period | `nix` |
| `locket:switch@2` | A host | A switch's serial and stage, then its outcome | A period | `nixos`, `nix-darwin` |
| `locket:status@2` | A host | What its kernel runs | Compacted | `kernel` |
| `locket:diagnostic@1` | none | A line a component wrote to standard error | A period | `kernel` |
| `locket:certificate@1` | A hostname | A certificate chain | Compacted | `reverse-proxy` |

## Machines and identity

- Every key derives from the one key: root, locket, host, component, and from a principal's seed
  by algorithm (Ed25519 for peers, P-256 toward a vendor, X25519 to seal). None is generated on a
  host or copied between hosts.
- The image is NixOS and the package, generic to every host. A provider stamps a host's
  credential into the machine it makes, as a systemd credential. A host that keeps no
  declaration waits for one, is handed the signed one by the next deploy, and starts what it
  states.
- A host made again runs its image until its switch, which reads what the host runs and not what
  the log last said.

## Writing code

- Design first: a crate's public items and its module layout are settled before its bodies.
- Deep modules behind small interfaces. One path: find the model that dissolves an edge case
  rather than handling it. Derive rather than store.
- A module that is replaced is deleted and written again, not edited into shape.
- Rust's standard idioms and the Rust API Guidelines. A value has a type and is not a string. A
  foundational crate's own type is used and not wrapped. A constructor is the one way a value is
  made.
- Use the ecosystem's current, idiomatic crate as its maintainers intend. Do not hand-roll what
  exists.
- Where the design does not cover a case, stop and report the case. Do not write the branch
  that handles it.
- A component is found by what its world exports or imports, or by what the declaration states
  of it. No code names another component. A `match` on a `Principal` decides nothing outside
  `Declaration` and the kernel's admission.
- A decision taken before anything changes is a pure function of what was observed. It refuses
  with a typed variant, and is tested as a unit. `manifest` is pure.
- Types parse rather than validate, through the standard traits. Configuration is TOML; values
  on the wire and at rest are postcard; JSON is where nix or a vendor speaks it.
- Rustdoc in the standard library's register: a summary line in the third person present, then
  `# Errors`, `# Panics`, `# Examples` where they apply. A comment states what the code does. It
  never tells history, a decision or an alternative.
- A library returns its crate's `thiserror` enum: a variant where some caller acts differently,
  its cause in the chain (`#[source]`). A failure is classed transient once, where its cause is
  seen, and read through `is_transient()`; a retry is backon's. An outcome the log keeps is a
  typed value, not a string. `anyhow` is for `bin/locket` alone.
- No `unsafe` is written; a module of generated bindings alone allows it. No `unwrap` outside
  tests; `expect` only with the invariant that makes it hold.
- Every public item is documented. Warnings are errors at the gate.

## Testing

- Tests are in-process: unit tests on logic, and the crate `locket-test` for anything that
  crosses a component. No shell suites, no virtual machines.
- `locket_test::Sim` is a locket in one process, and the one value a test is handed. A test
  states its locket as `locket.toml`, declared through `manifest` as a deploy does. Nix, each
  host's machine, the internet, each vendor and ACME are stand-ins that are always present and
  typed: a test changes their state and reads what they did.
- Time is tokio's paused clock, and every key, fault and delay derives from one seed; a
  scenario runs over `seeds()`. To let time pass a test sleeps; it never advances the clock. A
  wait is a condition over typed state.
- A unit test takes the canonical locket as values from `schema::test`.
- A test states one rule, and its name is that rule as a clause. It asserts typed values and
  variants, never text; an `expect!` snapshot is for what a person reads. Text that is itself
  the rule (a secret's `Debug`) is asserted as text.

## Building

One process type-checks the tree, and nothing else runs cargo while code is written.

- `nix/check <path>...` waits for the next round of the check and prints its diagnostics under
  the paths. An agent writes a whole batch, then calls it once.
- `nix/gate` is the proof: `fmt`, `tree`, `nix` (the flake's evaluation and module checks),
  `wasm` (the components for `wasm32-wasip3`), `clippy`, `test`; `--from <step>` resumes. Each
  step logs to `target/gate/<step>.log`. The coordinator runs it and commits.
- `nix/cg` runs cargo in the tree's toolchain. An agent runs it only where its brief says so,
  for its own tests.
- `nix build .#default` is the package (`locket`, `locketd`, the release); `.#image` the image.
- Agents write only under the paths their brief names and run no `git` command that writes.
- The journal of the build is under `~/notes/transcripts/003-locket/claude/`: the newest
  numbered file is the checkpoint, and each agent's brief and report are under `agents/`.
