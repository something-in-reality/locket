# locket

Locket makes a set of machines one computer. One declaration states every machine and everything
that runs. Every machine runs the same small kernel. Everything the system does is a component: a
stateless function behind an interface, reaching only what its world names. The kernel connects
components by the routes the declaration derives. What happened is in one log, and all state is
a fold of it.

The contract is the crate `locket`; its rustdoc is the reference, and this file is the design.

## Rules of the design

1. Everything is a component. A component is its world: what it imports and what it exports.
2. A component is stateless. State is an event in the log or a blob. `log` and `blob` alone own
   files.
3. A component is self-contained. A behaviour that needs two components is audited.
4. A boundary is real when what is behind it can be swapped: one DNS vendor for another,
   `nixos` for `nix-darwin`, a cloud for a Mac's hypervisor.
5. An implementation is WebAssembly, or native code linked into the kernel. No caller can tell.
   WebAssembly is the default. Native is chosen where the ecosystem's own solution is native:
   `proc`, `blob` (iroh-blobs), `ssh` (OpenSSH), and the kernel's and the command's own requests.
6. Standard names and standard interfaces. Nothing is coined.
7. State is derived. A system is a function of the locket's files, a host of the log, a
   decision of the log's folds. Every key is a function of the one key and a name.

## The model

| The computer's | Is |
|---|---|
| Processes | Components; a world is a component's whole authority |
| System call | A request to a named export |
| Memory | The log: one ordered record of events |
| Files | Blobs, named by hash |
| Boot configuration | The declaration, one signed value |
| Package manager | nix, with its binary cache |
| Daemons | Controllers, which converge on the log |
| Drivers | Providers, `proc`, `nixos` |
| Network edge and login | `reverse-proxy`, `authentication` |
| Root of trust | The one key |

One loop runs the system: the locket's files are evaluated, what they need is built, the
declaration is signed and published, every kernel and controller converges on it, and what
happened is published back.

There is one way to reach anything: a request from a principal to a named export, where a route
allows it. A request carries a typed value each way, and may carry a stream each way: bytes in
order, with backpressure, that end clean or with an error. An event is a request to `log`;
content is a request to `blob`, with a stream; a program is a request to `proc`; a shell is a
request to `ssh`, with a stream each way. What differs is what is kept: a request is answered
and forgotten, an event is a fact the log keeps, a blob is content a store keeps while an event
names it.

Two standards stay as they are, outside that shape. WASI is a component's own machine: clocks,
random numbers, sockets, a directory, `wasi:http`. iroh-blobs moves content between two hosts'
stores, inside `blob` as redb is inside `log`. HTTP is where the world speaks it: a browser's
request in, a vendor's API out, nix's cache on loopback.

## Vocabulary

Use these words and no others for these things.

| Word | Meaning |
|---|---|
| host | A machine |
| store host | A host that runs `log` and keeps blobs |
| module | Nix configuration that says what a host is |
| kernel | The one native program on a host |
| component | A named thing the kernel runs, defined by its world |
| world | A component's WIT file: its imports and exports |
| route | An import bound to the export that serves it |
| grant | The scope of an import that reaches the machine or the internet |
| request, response | One call of a handler, and its result |
| client, handler | The importing and the exporting side of a request |
| topic, event, key, offset | A named ordered stream, one record of it, its key, its position |
| producer, reader, consumer | Publishes a topic; reads and watches it; takes each event once |
| blob | Content named by its BLAKE3 hash, with a size and media type |
| principal | Who makes a request: a component on a host, a person, or nobody |
| token | A person's signed proof of their address (PASETO) |
| controller | A component that watches state and reconciles toward it |
| provider, resource | A component for one vendor account; a thing it manages |
| declaration | The whole system as stated, signed by the locket's key |
| key | The one secret a person holds; every other key derives from it by name |

## The tree

| Path | Holds |
|---|---|
| `locket/` | The contract: `Principal`, `Error`, `Request`, `Event`, `Client`, the WIT, and a module of types for each of locket's own packages |
| `macros/` | `component!`: a crate's `world.wit` as Rust |
| `world/` | A `world.wit` parsed into its lines |
| `manifest/` | `locket.toml` as types |
| `identity/` | The key and what derives from it: seeds, credentials, sealing, signatures, tokens |
| `kernel/` | The kernel as a library: wasmtime, WASI under grants, the wire, admission, the blob store, `proc`, and the test locket behind `test-utils` |
| `ssh/` | The remote shell: the client session, and `sshd` per stream on a host's endpoint |
| `provider/` | What the provider components share: the plan's diff, JSON over `wasi:http`, the image |
| `nix-store/` | What the nix components share: running nix through `proc`, and the reconcile loop |
| `components/<name>/` | One component: `world.wit`, `src/lib.rs` |
| `examples/<name>/` | The verification tool: a prover, a site, a notifier |
| `bin/locket/` | The `locket` command: the kernel of the host it runs on, with a person in front |
| `tests/` | A whole locket in one process |
| `nix/` | The dev shell, the packages, the image, the modules, and the build scripts |
| `proofs/` | The tests that proved the mechanisms on wasmtime 51: code to copy from, removed once ported |

`/home/dyl/code/locket` is the live tree: the system that runs today. Its `CLAUDE.md` states
what it does. Where it has working code for a mechanism this design keeps (iroh-blobs, the
remote shell, the switch with its trial, vendor APIs, ACME, the image, the modules, the
endpoint's relays), port that code. Take its mechanisms; take no crate layout from it.

## The contract

Two shapes carry every request.

```wit
type bytes = tuple<stream<u8>, future<result<_, error>>>;
interface client  { send:   async func(host: option<string>, request: list<u8>, sent: option<bytes>) -> result<tuple<list<u8>, option<bytes>>, error>; }
interface handler { handle: async func(principal: principal, import: import, request: list<u8>, sent: option<bytes>) -> result<tuple<list<u8>, option<bytes>>, error>; }
```

`principal` is `component(placement)`, `person(string)` or `anonymous`. `import` is the package
and interface the request was sent on, which the kernel admitted. `error` is `retry(string)` or
`reject(string)`. `bytes` is a stream and how it ended. `host` names the host whose replica is
asked; without it, the sender's own host where the target runs there, or else the nearest.

| A world's line | Means |
|---|---|
| `export <c>/handler` | Handles the requests of `<c>` |
| `import <c>/client` | Sends requests to the component that exports `<c>/handler` |
| `import <t>/producer` | Publishes the topic `<t>` |
| `import <t>/reader` | Reads and watches the topic |
| `import <t>/consumer` | Takes each event of the topic once |
| A WASI import or export | What WASI defines, within its grant |

- The bytes are postcard of a Rust type. Each operation is a type of its own with one response
  type (`Request::Response`); a package's wire enum holds its operations. Whether an operation
  carries a stream each way is stated in its type. A stream of values is postcard frames over
  the bytes (`Frames<T>`).
- `locket:blob` (add, read, hold) and `locket:proc` (run) are packages like any other, handled
  by the native components `blob` and `proc` on the sender's own host. `proc` runs only the
  programs the sender's grant names.
- A type's identity is its package name with a major version. A test beside each type pins its
  structural hash.
- A topic's three imports are routed to `log`, which is an ordinary handler: it reads the topic
  and the interface from the import it is handed.
- A package several components handle (a resource's) is sent to by the component's name. Only
  native components do so.
- There is no authorization step. A component sends only on an import of its world, and the
  kernel links each import to one export. A request from another host is admitted where the
  declaration derives that same link (`Declaration::admits`). A person reaches a component only
  through its names, where its `access` lists them.

## The kernel

One operation: deliver a request from a principal to a named export, where a route allows it.

Its promises: a component reaches nothing outside its world; every request carries a principal
that cannot be forged; a component that fails is restarted; the host runs exactly what the
newest signed declaration states.

- It applies the newest declaration whose signature the locket's key made and whose serial is
  above the one it holds, from the log or handed to it by any peer. It keeps that declaration
  on disk, so a host starts without the log.
- It holds a blob store (iroh-blobs). A component is loaded from it by hash; a blob it lacks
  is pulled from the store hosts. The components of its own release are in it from the start.
- It names every principal: a peer is the host whose key the declaration lists; a person is
  the address a token of the declaration's issuer proves.
- It is itself a component, `kernel`, native and on every host, with a world like any other: it
  reads `locket:declaration`, publishes `locket:status` (what it runs, at each change and on a
  timer) and `locket:diagnostic` (its components' standard error), and handles `locket:kernel`
  (a declaration handed to it).
- It knows nothing of nix, of vendors, or of what a topic holds.
- A component runs as one long-lived instance per host, serving requests concurrently, with its
  memory bounded. One that exports `wasi:cli/run` is run once loaded. A trapped instance is
  restarted with backoff, and its requests in flight get `Error::Retry`.
- Between kernels, on one iroh endpoint whose key is the host's, there are two protocols: the
  request (irpc: sender, target, import, bytes, then its streams on the same QUIC stream), and
  iroh-blobs for content between stores. Each is admitted from the declaration. A partition, a
  trap or a stopped kernel ends a stream with an error. Where a `wasi:http/handler` is
  imported on one host and exported on another, the kernel carries the exchange as a request.
- WIT is the boundary between a component and its kernel. irpc is the boundary between two
  kernels. Neither appears in the other.

## The components

| Component | Runs on | Is | Does |
|---|---|---|---|
| `kernel` | Every host | Native | Runs the host's components |
| `log` | The store hosts | WebAssembly | Keeps the ordered record of events |
| `blob` | Every host | Native | Holds the host's blobs; on a store host, keeps those the log names |
| `proc` | Every host | Native | Runs the programs a component's grant names |
| `ssh` | Every host | Native | Gives a shell to the host you deploy from |
| `nix-cache` | Every host | WebAssembly | Serves nix's binary cache from blobs and two topics |
| `nix` | Builders | WebAssembly | Realises the derivations `deploy` publishes |
| `nixos`, `nix-darwin` | Every host | WebAssembly | Switches the host to its declared system |
| `secrets` | Every NixOS host | WebAssembly | Places the host's opened secrets for its services |
| `reverse-proxy` | The edge | WebAssembly | TLS, certificates, routing by name |
| `authentication` | Placed | WebAssembly | Proves a person holds an address; issues their token |
| `resend` | Placed | WebAssembly | Sends a message (`locket:mail`) |
| `cloudflare` | Where you deploy from | WebAssembly | Publishes names; makes buckets |
| `google-cloud` | Where you deploy from | WebAssembly | Makes machines and buckets |
| `hypervisor` | A Mac | WebAssembly | Makes and deletes guests |
| `deploy` | Where you deploy from | WebAssembly | Evaluates the files; signs and publishes the declaration |
| `locket` | Where you deploy from | Native | The command's own requests |

### `log`

Promises: one total order; an event acknowledged is durable; an append may be conditional on its
key's newest event; a replay reaches the same decisions; it runs on several hosts and loses
nothing when one is lost.

- An event is on a topic at an offset, with a key, stamped with its author and the log's time.
  A key's newest event is its value, and a removal is an event.
- `producer`: append, optionally only where the key's newest event is absent or at an offset.
- `reader`: get a key, list keys, range over history, wait for the next event.
- `consumer`: take the next events after the consumer's position, and commit. One replica of a
  consumer is active at a time. A handler's result is handled, `retry` (taken again with
  backoff), or `reject` (recorded on `locket:dead-letter`). Delivery is at least once.
- An event names the blobs it refers to (`Event::blobs`). `log` answers which of a set of
  hashes its newest events name.
- On several hosts, the first the declaration lists leads and takes appends; the others follow
  it as readers that store what they read, and serve reads. A declaration that lists another
  first moves the log.

### `blob`

Promises: bytes are verified against their name as they move; a blob is kept exactly while the
log names it; a transfer resumes; a store never fills its disk.

- Every host holds a store, and `blob` handles `locket:blob` on it: `Add` takes a stream and
  answers the blob; `Read` answers the blob and its stream; `Hold` fetches a blob from a host.
- A store host keeps what the log names: before each sweep it asks `log` which hashes are
  named, and iroh-blobs' collector deletes the rest. It fetches each named blob from the host
  of the event's author. Any other host keeps what it added or read for a day.
- Blobs move by pull, on iroh-blobs' own protocol.

### `nix`, `nix-cache`, `nixos`, `nix-darwin`

Promises: a derivation is built once, by one builder, and substituted everywhere else; a switch
is atomic, tried, and reverts itself; a failure is an event.

- `nix-cache` is nix's binary cache on a loopback port: a NAR is a blob (`locket:nar`, by file
  name), a narinfo an event (`locket:narinfo`, by store path hash). It removes the narinfos no
  system of the newest declaration reaches.
- Every nix component runs nix through `proc` against that cache: `nix copy` to publish,
  substitution to install. None speaks nix's daemon protocol.
- `nix` claims a derivation of its platform from `locket:derivation` with a conditional event
  on `locket:run`, realises it, copies the outputs to the cache, adds a built component to
  `blob`, and publishes the outcome.
- `nixos` substitutes the system the declaration names for its host and switches with a trial:
  a switch that is not confirmed reverts. A system that changes the kernel or a filesystem is
  booted into. It publishes each stage and the outcome on `locket:switch`. `nix-darwin` does
  the same with no trial.

### `reverse-proxy`, `authentication`, `secrets`

Promises: every name is HTTPS with a certificate nobody asked for; one sign-in serves every
name; an app never sees a credential; a secret reaches the one host that needs it.

- `reverse-proxy` holds ports 80 and 443. It terminates TLS, obtains certificates by ACME
  (events on `locket:certificate`), and hands each request to its imported
  `wasi:http/handler`, which the kernel routes by name. A name ordinary software serves is
  passed through by its ClientHello's name: to a loopback port on its own host, or as a request
  with a stream each way to the `reverse-proxy` on the software's host.
- `authentication` mails a one-time code derived from its key, the address and the time, and
  on the code signs a token. The kernel verifies it, admits by the component's `access`, and
  sets the header `locket-principal`.
- `secrets` writes the settings sealed to its host, which the kernel opens, into a memory
  filesystem the host's services read.
- The edge's module installs iroh's relay server, passed through by name.

### Providers, `deploy`, and the command

Promises: nothing outside the locket changes before a person has read the plan; a provider
touches only what it made; a deploy refuses before anything changes, or converges; the same
command makes the first host and changes the hundredth setting.

- A provider handles a resource's package with one request: plan, then apply. It is granted its
  API host and its token, and nothing else.
- `deploy` evaluates the locket's files through `proc` (`nix`), copies the derivations to the
  cache and publishes them, and, given what was built, signs and publishes the declaration.
- The `locket` command runs the kernel of the host it is run on, a host of `locket.toml` like
  any other, whose credential it derives from the key. `deploy` and the providers are placed
  on that host, and their secrets are sealed to it. A host runs its kernel as a service or in
  the command, never both.
- A deploy: evaluate; show the declaration's changes and each provider's plan; on consent,
  apply the plans; hand each new host the declaration; publish the derivations and wait for
  what is unbuilt; publish the declaration naming what exists; follow `locket:switch` and
  `locket:status` until every host runs it. A failed build changes no host.
- The commands: `deploy`, `diff`, `status`, `logs`, `ssh`, `new`, `seal`, `key`, `update`,
  `cost`. `status` and `logs` read the log. `ssh` is russh in the command speaking to one
  OpenSSH `sshd -i` per request, whose streams are its standard input and output, with keys the host's
  seed derives and no client file.

## The declaration

`locket.toml` and the worlds, evaluated and built: its serial; hosts with their keys, platforms,
systems (a store path the cache holds) and machines; components with their source (a blob, or
native), world, hosts, names, access, settings and grants; and the component that issues tokens.

- Everything the declaration names exists when it is published.
- A setting is a value, or bytes sealed to each host that runs the component.
- A name derives its DNS record, its certificate and its route; a listening port, its firewall
  rule. The names point at the hosts of the components that import `wasi:http/handler`.

| Topic | Key | Holds | Producer |
|---|---|---|---|
| `locket:declaration` | none | The signed declaration | `deploy` |
| `locket:derivation` | A derivation | A derivation to realise, and its platform | `deploy` |
| `locket:run` | A derivation | A build's progress, then its outputs or why it failed | `nix` |
| `locket:nar` | A NAR's file name | Its blob | `nix-cache` |
| `locket:narinfo` | A store path's hash | Its narinfo | `nix-cache` |
| `locket:switch` | A host | A switch's stage, then the system the host runs or why it reverted | `nixos`, `nix-darwin` |
| `locket:status` | A host | What its kernel runs | `kernel` |
| `locket:diagnostic` | none | A line a component wrote to standard error | `kernel` |
| `locket:certificate` | A name | A certificate chain | `reverse-proxy` |
| `locket:dead-letter` | Consumer, topic, offset | Why an event was rejected | `log` |

## Machines and identity

- Every key derives from the one key by name: root, locket, host, component. None is generated
  on a host or copied between hosts. A host proves itself with its endpoint's key and uses no
  token.
- The image is NixOS, the kernel and the components of its release. A provider stamps a host's
  credential into the machine it makes. A new host waits for a declaration, is handed the signed
  one by the host that made it, and starts what it states from its own store.
- A module says what a machine is and stays nix. Ordinary software a module installs (Stalwart,
  iroh's relay) is reached through `proc`, a socket grant, or pass-through by name.
- Creating a host restores what its modules declare as state.

## Writing code

- Design first: a crate's public items and its module layout are settled before its bodies.
- Deep modules behind small interfaces. One path: find the model that dissolves an edge case
  rather than handling it. Derive rather than store.
- Use the ecosystem's current, idiomatic crate as its maintainers intend. Do not hand-roll what
  exists. Where the live tree has working code for the mechanism, port it.
- Where the design does not cover a case, stop and report the case. Do not write the branch
  that handles it.
- A component is found by what its world exports or imports, or by what the declaration states
  of it. No code names another component. A `match` on a `Principal` decides nothing outside
  `Declaration` and the kernel's admission.
- A component's logic is plain functions over the contract's types, with unit tests beside
  them; its `lib.rs` holds `component!` and the glue to WASI.
- Rustdoc in the standard library's register: a summary line in the third person present
  ("Returns…", "Publishes…"), then `# Errors`, `# Panics`, `# Examples` where they apply. A
  comment states what the code does. It never tells history, a decision or an alternative.
- An error message is a short lowercase clause with no full stop; its cause is in the chain
  (`thiserror`, `#[source]`). `Error::Reject` and `Error::Retry` carry such a clause.
- No `unsafe`. No `unwrap` outside tests; `expect` only with the invariant that makes it hold.
- Every public item is documented. Warnings are errors at the gate.
- Tests are in-process: unit tests on logic, and the test locket in `tests/` for anything that
  crosses a component. A decision is a pure function, tested by replaying a log. No shell
  suites, no virtual machines.

## Building

One process type-checks the tree, and nothing else runs cargo while code is written.

- `nix/check <path>...` waits for the next round of the check and prints its diagnostics under
  the paths. It is the only build command an agent runs. Write a whole batch, then call it once;
  do not call it per edit.
- Agents do not run `cargo`, `nix build`, tests, or any `git` command that writes. The
  coordinator commits, and runs `nix/gate` (the components for `wasm32-wasip3`, clippy, every
  test) at the end of a batch.
- The tree may be red between batches. Another agent's crate failing is not yours to fix:
  report it.
- An agent writes only under the paths its brief names. It may add a line to the root
  `Cargo.toml`'s dependencies. Where the contract in `locket/` is wrong or lacks something, make
  the smallest change that is right, in the contract's own style, and list it in the report: the
  coordinator reviews every change there.
