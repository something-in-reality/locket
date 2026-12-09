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
3. A component is stateless. State is an event in the log or a blob. `log` and `blob` alone own
   files.
4. A component is self-contained. A behaviour that needs two components is audited.
5. A boundary is real when what is behind it can be swapped: Kafka for `log`, an object store for
   `blob`, one DNS vendor for another, `nixos` for `nix-darwin`, a cloud for a Mac's hypervisor.
6. An implementation is WebAssembly, or native code linked into the kernel. No caller can tell:
   both are reached through the same interfaces. WebAssembly is the default. Native is chosen
   where the ecosystem's own solution is native: `log` (fjall, openraft), `blob` (iroh-blobs),
   `proc`, `ssh` (OpenSSH), and the kernel's and the command's own requests.
7. Standard names. Nothing is coined.
8. State is derived. A system is a function of the locket's files, a host of the log, a decision
   of the log's folds. Every key is a function of the one key and a name.

## The model

| The computer's | Is |
|---|---|
| Processes | Components; a world is a component's whole authority |
| System calls | WASI's interfaces |
| Memory | The log: one ordered record of events |
| Files | Blobs, named by hash |
| Boot configuration | The declaration, one signed value |
| Package manager | nix, with its binary cache |
| Daemons | Controllers, which converge on the log |
| Drivers | Providers, `proc`, `nixos` |
| Network edge | `reverse-proxy` |
| Root of trust | The one key |
| Root user | The operator, who holds the key |

Three things are written. Locket itself is the kernel on every host and the components of its
release: one version, not configured. A module is a person's nix configuration of a host, and
evaluates with nix's own tools. An app is a person's WebAssembly component, written against WASI.

One loop runs the system: the locket's files are evaluated, what they need is built, the
declaration is signed and published, every kernel and controller converges on it, and what
happened is published back.

There is one way to reach anything: a request, the call of one function of an interface, from a
component that imports the interface to the component that exports it, where a route binds the
two. A function takes typed values and returns typed values. A `stream` among them carries bytes
in order, with backpressure, and ends clean or with an error. A request reads the same whether
its handler is WebAssembly or native, on this host or another.

Data has two forms and two lifetimes:

| | In a request | Kept |
|---|---|---|
| A typed value | A parameter or a result | An event, in the log |
| Bytes | A stream | A blob, in the store |

A request is answered and forgotten. An event is a fact the log keeps. A blob is content the store
keeps while an event names it.

## What a world states

A world is written in WASI 0.3's interfaces wherever WASI has one, so a component written against
WASI 0.3 alone runs unchanged. The kernel is the WASI host, and `log` and `blob` serve the
interfaces of state.

| A world imports | Served by | Within a grant of |
|---|---|---|
| `wasi:clocks`, `wasi:random`, `wasi:cli` | The kernel | |
| `wasi:sockets` | The kernel | The ports it listens on and the addresses it reaches |
| `wasi:filesystem` | The kernel | Directories of the host |
| `wasi:http/client` | The kernel | The hosts it calls |
| `wasi:config/store` | The kernel | The component's settings |
| `locket:keyvalue` | `log` | The topics it reads and writes, each a bucket |
| `locket:messaging/producer` | `log` | The topics it publishes |
| `locket:blobstore` | `blob` | Containers |
| `locket:proc/proc` | `proc` | Programs |
| `wasi:http/handler` | The component a request's name belongs to | |
| An interface of a package | The component that exports it | |

| A world exports | And so |
|---|---|
| `wasi:cli/run` | Is run once loaded |
| `wasi:http/handler` | Handles the requests for its names |
| `locket:messaging/incoming-handler` | Is handed each event of the topics it consumes, once |
| `locket:keyvalue/watcher` | Is told each change of the topics it watches |
| An interface of a package | Handles its requests |

WASI's are 0.3.2 (`cli`, `clocks`, `filesystem`, `http`, `random`, `sockets`) and
`wasi:config@0.2.0-rc.1`. `locket:keyvalue`, `locket:messaging` and `locket:blobstore` are WASI's
drafts of those names written in 0.3's idiom: the drafts' interfaces, functions and types, with
`async` functions and `stream<u8>` for content. Each gives way to WASI's own 0.3 package when one
is published.

## Vocabulary

Use these words and no others for these things.

| Word | Meaning |
|---|---|
| host | A machine |
| store host | A host that keeps the log and the blobs it names |
| role | What a host is to the locket: `store`, `builder`, `edge` |
| module | Nix configuration that says what a host is |
| kernel | The one native program on a host |
| component | A named thing the kernel runs, defined by its world |
| app | A component a person writes, placed by `locket.toml` |
| world | A component's WIT file: the interfaces it imports and exports |
| package, interface | A named, versioned set of interfaces; a set of typed functions |
| route | An import bound to the export that serves it |
| grant | The scope of an import: what it may name of the machine, the internet or the log |
| request, response | One call of an exported function, and its result |
| client, handler | The importing and the exporting side of a request |
| topic, event, key, offset | A named ordered stream, one record of it, its key, its position |
| producer, reader, consumer | Publishes a topic; reads and watches it; takes each event once |
| blob | Content named by its BLAKE3 hash |
| container, object | A named set of objects; a name in it, bound to a blob |
| principal | Who makes a request: a component on a host, the operator, or nobody |
| operator | Whoever holds the locket's key, and runs the `locket` command |
| controller | A component that watches state and reconciles toward it |
| provider, resource | A component for one vendor; a thing it manages |
| account | One account of a vendor, stated under `accounts/<vendor>/` |
| declaration | The whole system as stated, signed by the locket's key |
| key | The one secret a person holds; every other key derives from it by name |
| chain | Several lockets under one key, one file each in `chain/` |

## The locket's files

A locket is a directory, and a standard flake.

| Path | Holds |
|---|---|
| `locket.toml` | The locket: its name, its hosts, its apps |
| `chain/<name>.toml` | A locket of a chain, in place of `locket.toml`, named by its stem |
| `flake.nix`, `flake.lock` | Nix's own: the inputs, and locket's function of this directory as the outputs |
| `modules/<module>/<part>/` | Nix configuration of a host: `default.nix` (`{ nixos?; darwin?; }`), `secrets/`, `home/`; or `<part>.nix` alone |
| `users/<user>/` | A user: `default.nix`, `secrets/`, `home/` |
| `accounts/<vendor>/` | A vendor's accounts: `<account>.toml`, `token.secret` |

| Table | Key | States |
|---|---|---|
| `[locket]` | `name` | The locket's name, by which its key derives |
| | `relay` | The name its relay is served at; optional |
| `[hosts.<host>]` | `platform` | Nix's system |
| | `machine` | What makes it, `{ <vendor> = { … } }`; absent for a machine a person brings |
| | `roles` | Of `store`, `builder` and `edge` |
| | `modules` | The parts it is: `<module>/<part>`, or `<module>` for every part of it |
| | `users` | The users it has |
| `[apps.<app>]` | `source` | A flake address |
| | `hosts` | Where it runs |
| | `names` | The names it serves |

- `locket.toml` states what locket runs; a module states what a host is. A vendor's name appears
  only under `accounts/` and in a host's `machine`.
- A role places locket's components: `store` the log's store, in the order the file states its
  hosts; `builder` `nix`; `edge` `reverse-proxy` and the relay. A component of locket states
  where it runs and its settings in its own `component.toml`. No file of the locket names a
  component of locket.
- A module says three things to locket, and is plain nix beside them:
  - `locket.network."<name>" = { ports = { "<port>" = <port on its host>; }; records = [ { type; value; } ]; }`:
    a name the edge serves by forwarding each port, and the DNS records the name carries.
  - `locket.secrets.users.<name>` (`true` or `{ path; }`) and
    `locket.secrets.services.<unit>.<name> = true`: a sealed file the host's users, or a unit,
    read.
  - `locket.persistence`: the paths it keeps as state or as cache. It reads the host's restic
    repository there, `locket.persistence.repository`.
- A sealed file lies beside its owner: `users/<user>/secrets/<name>.secret`,
  `modules/<module>/<part>/secrets/<name>.secret`, `accounts/<vendor>/token.secret`. It is sealed
  under the key by `locket seal PATH`, and there is no other kind of secret. A host is
  sealed a secret where its modules or users read it.
- `accounts/<vendor>/<account>.toml` states the account's own settings and nothing of a name. A
  name's records go to the zone that is its longest suffix. A locket has no domain of its own.
- The flake's outputs are nix's standard ones, `nixosConfigurations` and `darwinConfigurations`,
  which locket's function derives from `locket.toml`. Nix's tools build a host's system with no
  command of locket's, and `deploy` evaluates the same outputs.
- An app follows its source's branch unless the address pins a revision. `diff` shows a revision
  that moved, and the declaration records the content built.
- A name is served once: by an app, or by the ports of one module's `locket.network`. A name
  served twice is refused. Records may be stated for any name, and a name with records alone has
  no address. A fact lives with its thing, a name is checked both ways, and nothing is defaulted.
- A chain's lockets share `modules/`, `users/` and `accounts/`. Each is deployed by its own
  command, and a command names a locket where a host's name is not unique (`[LOCKET/]HOST`).

## The tree

| Path | Holds | Depends on, of the tree |
|---|---|---|
| `identity/` | The key and what derives from it: names, seeds, ids, credentials, sealing, signatures | Nothing |
| `schema/` | What is signed, logged or sent: `Declaration` and its decisions, `Principal`, the events of locket's topics, the worlds of the native components | `identity` |
| `locket/` | What a component is written against: the WIT under `wit/`, with WASI's packages pinned under `wit/deps`, its bindings, typed topics over `locket:keyvalue` and `locket:messaging`, settings | `schema` |
| `net/` | Hosts joined: an iroh endpoint from a credential, a message with its streams, a protocol's streams, and the network in memory behind `test-utils` | `identity` |
| `runtime/` | Components run: wasmtime, WASI and `proc` under grants, the link, delivery, admission by the declaration | `identity`, `schema` |
| `log/` | The log: its store on fjall, replication on openraft, delivery, and `locket:keyvalue` and `locket:messaging` over them | `schema` |
| `blob/` | The blob store on iroh-blobs, and `locket:blobstore` over it | `schema` |
| `ssh/` | The remote shell: the client session, and `sshd` per request | `identity`, `schema` |
| `kernel/` | The one native program: the runtime, the network and the native components joined; `locket-kernel`; the test locket behind `test-utils` | All of the above but `locket` |
| `manifest/` | The locket's files as types, and the declaration they state | `identity`, `schema` |
| `provider/` | What the provider components share: the plan's diff, JSON over `wasi:http`, the image | `locket` |
| `nix-store/` | What the nix components share: running nix through `proc`, and the reconcile step | `locket` |
| `components/<name>/` | One WebAssembly component: `world.wit`, `component.toml`, `src/lib.rs` | `locket`, `provider`, `nix-store` |
| `examples/<name>/` | The verification tool: a prover and a site, and `verify`, what the two share | `locket`, `verify` |
| `bin/locket/` | The `locket` command: the operator in front of a kernel of its own | `identity`, `schema`, `net`, `log`, `ssh`, `kernel`, `manifest` |
| `tests/` | A whole locket in one process | Any |
| `nix/` | The dev shell, the packages, the image, the modules, the flake's function, and the build scripts | |
| `proofs/` | The tests that prove a mechanism before the tree depends on it, removed once ported | |

`/home/dyl/code/locket` is the live tree: the system that runs today. Its `CLAUDE.md` states
what it does. Its command, its `locket.toml` and its modules' options are the baseline of what a
person writes. Where it has working code for a mechanism this design keeps (the log on fjall with
its protocol, iroh-blobs, the remote shell, the switch with its trial, vendor APIs, ACME, the
image, the modules, the endpoint's relays, the refusals of a deploy), port that code. Take its
mechanisms; take no crate layout from it.

## Crates

- A crate is one thing that stands alone, and the table above is every dependency it may have on
  the tree. `kernel`, the command and `tests` alone join crates. The gate holds each crate to its
  row, as `nix/tree.toml` states it.
- What a crate needs of the rest it states as a trait of its own, in the terms of what it does:
  the log's `Peers` reaches the log on another host. `kernel` implements each.
- A component, native or WebAssembly, is its world, and its crate holds all of its own logic. It
  implements each interface it exports as the trait generated from the WIT: `wit-bindgen`'s in a
  component, wasmtime's `bindgen!` in a native crate. No type of an interface is written by hand.
- A native component is laid out as wasmtime's own WASI crates are: its context, and
  `add_to_linker` over any store that views it. It depends on wasmtime, and not on `runtime`.
- `kernel` holds no logic of a component's. It constructs each, implements the traits they state,
  and links them.
- A crate's public interface is what its `lib.rs` shows: the items it names, and a module it
  makes public as a namespace of types (`schema::nix`). A module of mechanism is private. A
  caller that needs more shows the interface is wrong, and the interface is redesigned.
- A type is in `schema` only where it is signed, logged, or sent between two crates or two hosts.
- An interface with no WIT is not an interface: the requests of `kernel`, `log` and `ssh` are
  WIT under `locket/wit` like any other.

## Interfaces

- A world is WIT as WASI writes it: kebab-case names, `namespace:package@version`, small
  interfaces, shared types through `use`, a `///` on every item. `wasm-tools` validates every
  package, and a built component's imports and exports are its world's.
- A route binds an import to the component that exports its interface. A component calls only
  what its world imports, and the kernel links each import when it loads the component. There is
  no authorization step. A request from another host is admitted where the declaration derives
  the same route (`Declaration::admits`). A request from the operator is admitted.
- Where several components export one interface, the declaration says which a request reaches: a
  website by its name, a consumer by its topic, a provider by its resource.
- A grant scopes an import that names what it reaches as it runs: a directory, a port, a host, a
  program, a topic, a container. An import with no grant reaches nothing. A directory's grant may
  name the setting that holds its path, and a port's the setting that holds its number. A
  grant of sockets may be the declaration's network: on an edge, the ports the names are served
  at, and on any host the ports its own names reach. A container's grant is its topic's: one a
  component reads it may read, and one it writes it may read and produce.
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

- It is three crates' work. `net` joins it to the other kernels. `runtime` runs components and
  delivers requests. `kernel` joins the two to the native components, and is the program:
  `locket-kernel` on a host, and a library in the command.
- It applies the newest declaration whose signature the locket's key made and whose serial is
  above the one it holds, from the log or handed to it by any peer. It keeps that declaration
  on disk, so a host starts without the log.
- It is the WASI host. It serves each WASI import within its grant: the machine's interfaces
  itself, and those of state through `log` and `blob`. `wasi:cli`, `wasi:clocks` and
  `wasi:random` are served to every component, in its world or not.
- It links a package's import to the component that exports it, copying the values and piping
  the streams between the two instances, on one host or across two.
- A component is loaded from the host's blob store by hash; a blob it lacks is pulled from the
  store hosts. The components of its own release are in the store from the start.
- It names every principal: a peer is the host whose key the declaration lists, or the operator,
  whose key is the locket's.
- It is itself a component, `kernel`, native and on every host, with a world like any other: it
  reads `locket:declaration`, publishes `locket:status` (what it runs, at each change and on a
  timer) and `locket:diagnostic` (its components' standard error), handles a declaration handed
  to it, and answers the one it keeps.
- A kernel is made one of two ways: a host's, from the host's credential, which runs what the
  declaration places on its host; or the operator's, from the locket's key, which runs the
  components its builder states, acts as the operator, and publishes no status.
- It knows nothing of nix, of vendors, or of what a topic holds.
- A component runs as one long-lived instance per host, serving requests concurrently, with its
  memory bounded. A trapped instance is restarted with backoff, and its requests in flight are
  answered `retry`. A `wasi:cli/run` that returns an error is restarted the same way; one that
  returns has finished until its declaration changes.
- Between kernels, on one iroh endpoint whose key is the host's, there are two protocols: the
  request and iroh-blobs for content between stores. A request is one bidirectional QUIC stream
  carrying the sender, the target, the interface, the function and the values, and each
  `stream` among the values is a QUIC stream of its own. Values cross as postcard, laid out by
  the function's type. A partition, a trap or a stopped kernel ends a request and its streams
  with an error.
- A host's endpoint binds the UDP port its module states, which the edge's firewall admits; the
  command's binds any. Its relays are iroh's and,
  beside them, the locket's where it states one.
- An endpoint is a member where the newest declaration lists its key, or its key is the
  locket's. iroh-blobs' protocol and the locket's relay admit members alone. A request is
  admitted by its route, and a declaration by its signature, from anyone.
- WIT is the boundary between a component and its kernel. iroh is the boundary between two
  kernels. Neither appears in the other.

## The components

| Component | Runs on | Is | Does |
|---|---|---|---|
| `kernel` | Every host | Native | Runs the host's components |
| `log` | Every host | Native | Keeps the ordered record of events, on the store hosts |
| `blob` | Every host | Native | Holds the host's blobs; on a store host, keeps those the log names |
| `proc` | Every host | Native | Runs the programs a component's grant names |
| `ssh` | Every host | Native | Gives the operator a shell |
| `nix-cache` | Every host | WebAssembly | Serves nix's binary cache from a container and a topic |
| `nix` | Builders | WebAssembly | Realises the derivations `deploy` publishes |
| `nixos`, `nix-darwin` | Every host | WebAssembly | Switches the host to its declared system |
| `secrets` | Every host | WebAssembly | Places the host's opened secrets for its services and users |
| `rest-server` | Every NixOS host | WebAssembly | Serves restic's REST backend from a container |
| `reverse-proxy` | The edge, and each host that serves a module's name | WebAssembly | TLS, certificates, routing by name, forwarding a port |
| `cloudflare` | The command | WebAssembly | Publishes names; keeps a zone's settings |
| `github` | The command | WebAssembly | Keeps an organisation, its members and its repositories |
| `google-cloud` | The command | WebAssembly | Makes machines and buckets; answers what they cost |
| `hypervisor` | A Mac | WebAssembly | Makes and deletes guests |
| `deploy` | The command | WebAssembly | Evaluates the files; publishes the derivations |
| `locket` | The command | Native | The command's own requests |

### `log`

Promises: one total order; an event acknowledged is held by a majority of the store hosts; an
append may be conditional on its key's newest event; a replay reaches the same decisions; a store
host lost loses nothing, and its leader is replaced without a person.

- An event is on a topic at an offset, with a key, stamped with its author and the log's time.
  A key's newest event is its value, and a removal is an event.
- A producer appends: `locket:keyvalue`'s `set` and `delete`, its `swap` where the append holds
  only while the key's newest event is the one read, and `locket:messaging`'s `send`.
- A reader opens a topic as a bucket: `get`, `exists`, `list-keys`. An event with no key is
  read as the event of the empty key. One that exports `watcher`
  is told each key's newest event, first as the topic stands and then as it changes, one at a
  time, and never an event a newer one has replaced.
- A consumer exports `incoming-handler` and is handed each event of its topics once, in order,
  on the first host the declaration lists for it, with the event's key, offset, author and time
  as the message's metadata. Its position is an event. An event whose handler fails is handed over again with
  backoff; one that keeps failing is recorded on `locket:dead-letter` and passed over. Delivery
  is at least once. A removal is told to watchers and is not handed to consumers.
- A topic keeps every event, the newest of each key, or the events of a period, as the
  declaration states.
- The store is fjall on each store host. openraft replicates it among the store hosts the
  declaration lists, and every other host's `log` is their client. A store host that does not
  lead forwards an operation to the one that does. A new log is begun only by
  a locket's first declaration; a store host that returns with an empty store joins as a new
  member.

### `blob`

Promises: bytes are verified against their name as they move; a blob is kept while the log
names it, and for a day after it was last written or read; a transfer resumes; a store never
fills its disk.

- Every host holds a store (iroh-blobs), and `blob` serves `locket:blobstore` on it. A container
  is a topic, and an object an event of it that names a blob and its size. Writing an object
  adds its content to the host's store and publishes the event; reading one streams the blob,
  pulled from the kernel of the event's author or a store host where this host lacks it.
- An object's name carries its media type, as a file's does.
- Every host keeps what it wrote or read for a day. A store host keeps, beside that, what the
  log names: the objects of every container the declaration grants, and the components of the
  newest declaration. It follows those containers and fetches each named blob from the kernel of
  the event's author as the event arrives. Before each sweep it reads what is named from `log`,
  and iroh-blobs' collector deletes the rest.
- Blobs move by pull, on iroh-blobs' own protocol.

### `nix`, `nix-cache`, `nixos`, `nix-darwin`

Promises: a derivation is built once, by one builder, and substituted everywhere else; a switch
is atomic, tried, and reverts itself; a failure is an event.

- `nix-cache` is nix's binary cache on a loopback port: a NAR is an object of the container
  `locket:nar`, by file name; a narinfo an event of `locket:narinfo`, by store path hash. It
  removes those no system of the newest declaration reaches.
- Every nix component runs nix through `proc` against that cache: `nix copy` to publish,
  substitution to install. None speaks nix's daemon protocol.
- `nix` is told each derivation of its platform on `locket:derivation`, claims it with a
  conditional event on `locket:run`, realises it, copies the outputs to the cache, writes a
  built component to the container `locket:component`, and publishes the outcome.
- `nixos` is told the declaration, substitutes the system it names for its host, and switches
  with a trial: a switch that is not confirmed reverts. A system that changes the kernel or a
  filesystem is booted into. It publishes each stage and the outcome on `locket:switch`.
  `nix-darwin` does the same with no trial.

### `reverse-proxy`, `secrets`

Promises: every name is HTTPS with a certificate nobody asked for; only the edge is reachable
from the internet; a secret reaches the one host that needs it.

- `reverse-proxy` on the edge holds ports 80 and 443, and each port a module's `locket.network`
  states. It terminates TLS for an app's name, obtains certificates by ACME (events on
  `locket:certificate`), and hands each request to its imported `wasi:http/handler`, which the
  kernel links to the app the request's name belongs to.
- A name a module serves is forwarded: by its port, or by its ClientHello's name where several
  names share the port, to the port the module states on the host that serves it, behind a PROXY
  protocol header that carries the peer's address. Port 80 is the redirect's, and no module
  states it.
- To another host the connection is one request, a `CONNECT` for the name and port through
  `wasi:http/handler`, whose bodies are the connection's two directions. The kernel routes it to
  the `reverse-proxy` of the host that serves the name and admits it from an edge's alone.
- No host but the edge admits a port from the internet. What a host's software sends is its own.
- The edge's module installs iroh's relay server at the locket's `relay`. `reverse-proxy` passes
  it the connections for that name, orders its certificate, and answers whom it admits: the
  locket's endpoint and each host's of the newest declaration.
- `rest-server` serves restic's REST backend on a loopback port: a host's repository is the
  objects of the container `locket:backup` under the host's name. A module backs up to
  `locket.persistence.repository` with restic's own tools, its schedule and its sealed password.
- `secrets` writes the settings sealed to its host, which the kernel opens, into a memory
  filesystem the host's services and users read.

### Providers, `deploy`, and the command

Promises: nothing outside the locket changes before a person has read the plan; a provider
touches only what it made; a deploy refuses before anything changes, or converges; the same
command makes the first host and changes the hundredth setting.

- A provider exports a resource's interface (`locket:machine`, `locket:dns`, `locket:bucket`):
  plan, then apply. A vendor is one implementation of an interface. It is granted its API host
  and its token, and nothing else. It marks what it makes and changes nothing it did not mark.
- A provider that exports `locket:account` keeps an account as its file states it: plan, then
  apply, with the other plans and on the same consent. What a vendor cannot mark, a table of the
  file states whole, and a table the file leaves out is not touched.
- A provider that exports `locket:cost` answers what an account was charged, by month.
- A machine keeps one address, which its provider reserves. A machine whose zone or platform
  changes is replaced: deleted, then made, and shown so in the plan.
- `deploy` evaluates the locket's files through `proc` (`nix`) and returns what nix states of
  them: each host's system derivation and what its modules require of the accounts, and each
  built component's derivation, world and `component.toml`. It copies the derivations to the
  cache and publishes them. Its inputs are its world, its grants and its settings.
- The `locket` command is run by the operator, on any machine. It runs a kernel of its own in
  its process, which is no host and is in no declaration: its endpoint's key is the locket's,
  which every host holds, so every host admits it. That kernel runs `deploy`, the provider of
  each account under `accounts/`, and `nix-cache` on a loopback port it chooses, from the release
  the command is installed with. The command alone reads the key, and alone opens an account's
  token, which reaches no host.
- The command learns the running declaration from the hosts its files name: it asks each for
  the one it keeps and hands its own kernel the newest. Where none answers and its kernel keeps
  none, the deploy is the locket's first.
- A host runs `locket-kernel` as a service. A Mac is brought in by `deploy` run on it.
- A declaration is a function of the locket's files and what exists, and a deploy states it
  each time what exists changes. Before the build it names every host with its key and the
  system already built for it, the components of the release, and the built components whose
  source exists; a host with no system runs its image. After the build it names all of it.
- Nothing is kept, handed over or published before consent.
- A deploy: state the declaration; evaluate; show the declaration's changes, every grant and
  each provider's plan; on consent, apply the plans; hand the declaration to each host that
  has not answered that it keeps it, and publish it; publish the derivations and wait for what is
  unbuilt; sign and publish the declaration naming what was built; follow `locket:switch` and
  `locket:status` until every host runs it, or nothing has moved for ten minutes. A failed build changes no host. A declaration equal to the one running is not
  signed again. A locket's first declaration is serial 1.
- A component of the release is installed with the command and the image, with its
  `world.wit` and `component.toml`, and is never built by a deploy.
- The commands: `deploy`, `diff`, `status`, `logs`, `ssh`, `new`, `seal`, `key`, `update`,
  `cost`. `status` and `logs` read the log. `ssh` is russh in the command speaking to one
  OpenSSH `sshd -i` per request, whose streams are its standard input and output, with keys the
  host's seed derives and no client file. `cost` asks each provider that answers it.

## The declaration

`locket.toml` and the worlds, evaluated and built: its serial; hosts with their keys, platforms,
systems (a store path the cache holds), machines and the names their modules serve with each
name's ports; the store hosts and the edges, in order; components with
their source (a blob, or native), world, hosts, names, settings and grants; and topics with what
each keeps. The native components are placed by no file: each runs on every host. Their worlds
and grants are `schema`'s.

- Everything the declaration names exists when it is published.
- A setting is a value, or bytes sealed to each host that runs the component. A sealed setting
  is one file of the locket, sealed under the key, which a chain's lockets share; each deploy seals it to each host
  that reads it. The kernel's settings (the locket, its id, the host, the component's key) and
  the command's (the locket's directory, the release's images) are stated by no file.
- A name derives its DNS record, its certificate and its route. The names point at the edge.
  The edge's firewall admits 80, 443, each port a `locket.network` states and the endpoint's
  UDP port, as nix states them of the edge's system; no other port of any host is admitted.

| Topic | Key | Holds | Keeps | Producer |
|---|---|---|---|---|
| `locket:declaration` | none | The signed declaration | Every event | `locket` |
| `locket:derivation` | A derivation | A derivation to realise, and its platform | A period | `deploy` |
| `locket:run` | A derivation | A build's progress, then its outputs or why it failed | A period | `nix` |
| `locket:component` | A file name | A built component (a container) | The newest of each key | `nix` |
| `locket:nar` | A NAR's file name | Its content (a container) | The newest of each key | `nix-cache` |
| `locket:narinfo` | A store path's hash | Its narinfo | The newest of each key | `nix-cache` |
| `locket:switch` | A host | A switch's stage, then the system the host runs or why it reverted | A period | `nixos`, `nix-darwin` |
| `locket:status` | A host | What its kernel runs | The newest of each key | `kernel` |
| `locket:diagnostic` | none | A line a component wrote to standard error | A period | `kernel` |
| `locket:certificate` | A host and a name | A certificate chain | The newest of each key | `reverse-proxy` |
| `locket:backup` | A host and a file's path | A file of the host's restic repository (a container) | The newest of each key | `rest-server` |
| `locket:position` | Consumer, topic | The offset a consumer has handled | The newest of each key | `log` |
| `locket:dead-letter` | Consumer, topic, offset | Why an event was passed over | A period | `log` |

## Apps

An app is a component in a repository of its own, written by `locket new app`: a flake with a
`world.wit` and a `src/lib.rs`. Its requirements are its world and, in an optional
`component.toml`, the grants its imports need, its memory, and the topics it produces with what
each keeps. The locket's `locket.toml` places it: its source, hosts and names. A builder builds
it. Locket's own components state theirs in the same files. The plan of a deploy shows every
grant before a person consents. One written against WASI 0.3 alone runs unchanged; the crate
`locket` adds typed topics.

## Machines and identity

- Every key derives from the one key by name: root, locket, host, component. None is generated
  on a host or copied between hosts. A host proves itself with its endpoint's key, and the
  operator with the locket's.
- The image is NixOS, the kernel and the components of its release. A provider stamps a host's
  credential into the machine it makes. A host that keeps no declaration waits for one, is
  handed the signed one by the next deploy, and starts what it states from its own store.
- A machine whose host has published its status is not replaced. A machine keeps its address
  when it is made again.
- A module says what a machine is and stays nix. Ordinary software a module installs (Stalwart,
  iroh's relay) is reached through `proc`, a socket grant, or the edge's forwarding.
- A module declares the paths it keeps as state or as cache. A module that backs up copies the
  state to the host's repository and restores it where the host is made again.

## Writing code

- Design first: a crate's public items and its module layout are settled before its bodies.
- Deep modules behind small interfaces. One path: find the model that dissolves an edge case
  rather than handling it. Derive rather than store.
- Rust's standard idioms and the Rust API Guidelines. A value has a type and is not a string. A
  foundational crate's own type is used and not wrapped. A constructor is the one way a value is
  made. An option is refined before another is added.
- Use the ecosystem's current, idiomatic crate as its maintainers intend. Do not hand-roll what
  exists. Where the live tree has working code for the mechanism, port it.
- Where the design does not cover a case, stop and report the case. Do not write the branch
  that handles it.
- A component is found by what its world exports or imports, or by what the declaration states
  of it. No code names another component. A `match` on a `Principal` decides nothing outside
  `Declaration` and the runtime's admission.
- A component's logic is plain functions over `schema`'s and its interfaces' types, with unit
  tests beside them; its `lib.rs` holds its bindings and the glue to WASI.
- A decision taken before anything changes is a pure function of what was observed. It refuses
  with a typed variant, and is tested as a unit. `manifest` is pure: the files as values in, the
  declaration out.
- Types parse rather than validate, through the standard traits (`FromStr`, `Display`, `From`,
  `TryFrom`). Configuration is TOML; values on the wire and at rest are postcard; JSON is where
  nix or a vendor speaks it.
- Rustdoc in the standard library's register: a summary line in the third person present
  ("Returns…", "Publishes…"), then `# Errors`, `# Panics`, `# Examples` where they apply. A
  comment states what the code does. It never tells history, a decision or an alternative.
- A library returns its crate's `thiserror` enum, a variant where a caller acts differently, its
  cause in the chain (`#[source]`). A message is a short lowercase clause with no full stop.
  Transience is `is_transient()` and `error`'s `retry`; nothing else decides a retry. `anyhow`
  is for `bin/locket` alone.
- The command exits 0 converged, 1 failed, 2 usage, 75 unfinished, 130 interrupted.
- No `unsafe` is written; a module of generated bindings alone allows it. No
  `unwrap` outside tests; `expect` only with the invariant that makes it hold.
- Every public item is documented. Warnings are errors at the gate.
- Tests are in-process: unit tests on logic, and the test locket in `tests/` for anything that
  crosses a component. A test states one rule of the interface it exercises, and its name is
  that rule as a clause. An error is asserted by its variant, never its text. What a person
  reads is an `expect!` snapshot. A decision is tested by replaying a log. No shell suites, no
  virtual machines.
- The test locket is a simulation: its hosts, its network in memory, its clock, its programs and
  its vendors all derive from one seed, and a run is replayed from it.

## Building

One process type-checks the tree, and nothing else runs cargo while code is written.

- `nix/check <path>...` waits for the next round of the check and prints its diagnostics under
  the paths. It is the only build command an agent runs. Write a whole batch, then call it once;
  do not call it per edit.
- Agents do not run `cargo`, `nix build`, tests, or any `git` command that writes. The
  coordinator commits, and runs `nix/gate` (the components for `wasm32-wasip3`, each crate's
  dependencies against the tree's table, clippy, every test) at the end of a batch. A proof's
  agent runs its own tests, through `nix/cg`, under `proofs/` alone.
- The tree may be red between batches. Another agent's crate failing is not yours to fix:
  report it.
- An agent writes only under the paths its brief names. It may add a line to the root
  `Cargo.toml`'s dependencies. Where `schema` or the WIT is wrong or lacks something, make the
  smallest change that is right, in its own style, and list it in the report: the coordinator
  reviews every change there.
- The journal of the build is `~/notes/transcripts/003-locket/claude/003.md`. Each agent's brief
  and its report are a file under `claude/agents/` beside it.
