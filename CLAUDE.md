# locket

Locket makes a set of machines one computer. A person states the whole of it in one directory
and signs it with one key. Every machine runs the same program, which runs what the newest
signed statement says and nothing else.

This file is the design. The interfaces are the WIT under `crates/locket/wit`; what is signed, logged
or sent is the crate `schema`; a component is written against the crate `locket`. Their rustdoc
is the reference.

## Five ideas

Everything below follows from these. A change that breaks one is a change of design.

1. **One statement.** The *declaration* is every host and everything that runs, as one signed
   value. Nothing runs that it does not state, and no second source configures a host.
2. **One kind of thing.** Everything that runs is a *component*: a stateless function behind
   typed interfaces. Its *world*, the interfaces it imports and exports, is its whole authority.
3. **One way to reach anything.** A *request* is one call of one function of an interface, from
   the component that imports it to the component that exports it. It reads the same whether its
   handler is WebAssembly or native, on this host or another.
4. **One record.** What happened is an *event* in one ordered *log*. All state is a fold of the
   log; nothing else is remembered except content too large for an event, which is an *object*
   an event names.
5. **One key.** A person holds one secret. Every other key is a function of it, a name and an
   algorithm; none is generated on a host or copied between hosts.

And one rule of method: **one path.** Where two mechanisms do one job, one is deleted. Where a
case needs a branch, the model is wrong; find the one that has no such case. State is derived,
not stored. Names are the field's own; nothing is coined.

## A deploy, end to end

The system has one loop, and each later section is one stage of it.

```
files ──nix──▶ evaluation ──manifest──▶ declaration ──key──▶ signed
                                                               │ handed to each host, then published
                                                               ▼
   status ◀── kernel runs components ◀── nixos switches ◀── nix builds
      │                                                        ▲
      └────────────── events on the log ───────────────────────┘
```

1. Nix evaluates the files once.
2. `manifest`, a pure function, states the declaration from what nix printed, or refuses.
3. The command shows what changes and each provider's plan. Nothing outside the locket changes
   before a person consents.
4. Providers apply their plans: machines, records, buckets.
5. The command signs the declaration, hands it to each host, and publishes it to the log.
6. The builder of each platform builds what its hosts need. Each host fetches its system and
   switches to it. Each kernel loads the components placed on its host.
7. Every step is an event. The command follows them until every host runs the declaration.

## What a person writes

A locket is a directory, and a standard flake.

| Path | Holds |
|---|---|
| `locket.toml` | The locket's name, its hosts, its apps |
| `chain/<name>.toml` | One locket of a *chain* (several lockets under one key), in place of `locket.toml` |
| `flake.nix`, `flake.lock` | Nix's own; the outputs are locket's function of the directory |
| `modules/<module>/<part>/` | A NixOS or nix-darwin module: `default.nix` (`{ nixos?; darwin?; }`), `secrets/`, `home/` |
| `users/<user>/` | A user: `default.nix`, `secrets/`, `home/` |
| `accounts/<vendor>/` | A vendor's accounts: `<account>.toml`, `token.secret` |

```toml
[locket]
name = "example"
relay = "relay.example.org"            # optional

[hosts.cloud]
platform = "aarch64-linux"
machine = { google-cloud = { account = "…", zone = "…" } }   # absent: a machine a person brings
# or a guest of a host: machine = { hypervisor = { host = "laptop", memory = "12GiB", disk = "100GiB" } }
roles = ["log", "object", "edge"]
objects = { google-cloud = { account = "…", bucket = "…" } } # absent: the host's disk
modules = ["base", "mail/server"]
users = ["alice"]

[apps.site]
source = "github:alice/site"           # a flake reference
hosts = ["cloud"]
hostnames = ["example.org"]
```

A *role* is what a host is to the locket, and places locket's own components:

| Role | The host |
|---|---|
| `log` | Is a member of the log's replication |
| `object` | Keeps the objects the log names |
| `builder` | Builds for its platform; the first builder of a platform, by name, is the one |
| `edge` | Is reachable from the internet, and serves the hostnames |

A module is plain nix. What it says to locket is under `locket.<attr>` and nowhere else:

| Option | Says |
|---|---|
| `locket.hostnames."<hostname>"` | `{ ports = { "<port>" = <port on its host>; }; records = [ { type; value; } ]; }`: the edge forwards each port; the name carries the records |
| `locket.secrets.<name>` | `{ owner ? null; }`, with a read-only `path`: a sealed file. A unit reads it by its own `LoadCredential` |
| `locket.buckets.<name>` | `{ vendor; account; }`, with a read-only `directory` holding the bucket's URL and credential |
| `locket.users` | The host's users, set from the file |

- A secret is a file sealed under the key by `locket seal PATH`, beside its owner
  (`modules/<module>/<part>/secrets/`, `users/<user>/secrets/`, `accounts/<vendor>/`). There is
  no other kind. A deploy seals it again to each host that reads it.
- What survives a reboot is impermanence's own option, `environment.persistence."/persist"`,
  written by the module that owns the state. Locket classifies nothing and backs up nothing; a
  module backs up to its bucket with its own tool.
- A hostname is served once: by an app, or by one module's ports. A fact lives with its thing,
  and nothing is defaulted.
- The flake's output `locket` is the files as nix read them and, per host, its system, platform,
  hostnames, secrets, buckets and firewall. The command reads only that. The other outputs are
  nix's standard `nixosConfigurations` and `darwinConfigurations`, and each platform's image as
  `packages.<platform>.image`, which nix's tools build with no command of locket's.
- An *app* is a WebAssembly component in a repository of its own: a flake over `lib.app`, as a
  locket's is over `lib.outputs`, with a `world.wit`, a
  `src/lib.rs` and an optional `component.toml` (its settings, grants, memory, topics). One
  written against WASI 0.3 alone runs unchanged.

## The declaration

`schema::Declaration`: a serial; each host with its key, platform, system (a store path and its
derivation), machine, `objects` and hostnames; the `log` hosts, `object` hosts, builders and
edges; each component with its source, world, hosts, hostnames, settings and grants; each topic
with its retention.

- It is a function of the files and of what exists. A declaration equal to the one running is
  not signed again. A locket's first is serial 1.
- A host applies the newest declaration the locket's key signed whose serial is above the one
  it holds, from the log or handed to it by the operator or a member. It keeps it on disk and
  starts without the log.
- The declaration decides every *route* (which export an import reaches), every admission
  (whether a request from another host is one the declaration derives), and every placement.
  No other code decides these.
- A setting is a value, or bytes sealed to each host that runs the component.

## A component and its world

A world is WIT as WASI writes it. WASI's interfaces are 0.3.2 and used unchanged. Where WASI has
an interface only as a draft (`blobstore`), locket writes the draft in 0.3's idiom under the
draft's name, as `locket:blobstore`, and takes WASI's own when it is published. Where WASI has
none (`locket:log`), a package of locket's is written as WASI's are.

| A world imports | Served by | A *grant* names |
|---|---|---|
| `wasi:clocks`, `wasi:random`, `wasi:cli` | The kernel | Nothing: every component has them |
| `wasi:sockets` | The kernel | Ports it listens on, addresses it reaches, or the declaration's hostnames |
| `wasi:filesystem` | The kernel | Directories of the host, or one of its own that its host keeps |
| `wasi:http/client` | The kernel | Authorities it calls over `https`, on 443 or the port stated; a name that resolves to a local address is refused |
| `wasi:config/store` | The kernel | Its settings |
| `locket:identity` | The kernel | Audiences it may ask a token for |
| `locket:log` | `log` | Topics, each to read or to write |
| `locket:blobstore` | `object` | Containers |
| `locket:proc` | `proc` | Programs |
| Any other interface | The component that exports it | |

| A world exports | And so |
|---|---|
| `wasi:cli/run` | Is run once loaded |
| `wasi:http/handler` | Handles the requests for its hostnames |
| Any other interface | Handles its requests |

- An import its world does not state is refused at the link, interface by interface. An import
  with no grant reaches nothing. There is no authorization step beside the link.
- An interface between two components passes values, streams and futures, and no `resource`.
  Each function returns `result<_, error>`, `error` being `retry(string)` or `reject(string)`.
- A component decides from nothing it remembers. One that acts on events subscribes to a topic
  from `wasi:cli/run`, folds it, reaches each offset it appended before it decides again, and
  records what it did as an event. Restarted, it folds again from each key's newest event.
- A component is WebAssembly unless the ecosystem's own solution is native: `log` (fjall,
  openraft), `object` (`object_store`), `proc`, `ssh` (OpenSSH), and the kernel itself. No
  caller can tell.

## The kernel

`locketd`, the one native program on a host. One operation: deliver a request from a
*principal* to the export a route binds.

It promises that a component reaches nothing outside its world; that every request has a
principal that cannot be forged; that a component that fails is restarted; and that the host
runs exactly what the newest signed declaration states.

- A principal is a component on a host, or the *operator*. The kernel names it for every
  request, and `log` stamps every event with it.
- It is the WASI host. Outbound HTTP is its own sender, over `aws-lc-rs`; `identity` derives
  and seals with RustCrypto's `p256` and `aes-siv`. Its clock is the host's one clock:
  `wasi:clocks`, the log's time and a token's are read from it.
- `locket:identity` answers `token(audience)` from the key derived for the caller, its issuer
  the locket's relay; and `key(name)` and `sign(name, data)` from a key derived for the caller
  and the name, which no name makes the token's. A component holds a private key only where a
  library it uses signs with nothing else: its grant names the key, sealed to its host.
- A component's source is native, the release (installed with the package), or a store path its
  host fetches. One whose file has not arrived is waiting, not failed.
- A component is one long-lived instance per host with bounded memory. An instance is replaced
  once its replacement runs. One that traps is restarted with backoff, and its requests in
  flight are answered `retry`. One that does not yield is made to, every ten milliseconds.
- What runs is a diff: the instances the declaration states against those running, as
  changes to start, replace, cancel or stop.
- Two kernels share one iroh endpoint each, keyed by the host. A request is one QUIC stream
  carrying sender, target, interface, function and values as postcard; each `stream` among the
  values is a QUIC stream of its own. The log has a protocol of its own beside it.
- An endpoint is a member where the declaration lists its key or its key is the locket's; a
  host that holds no declaration has the locket's key as its one member. A connection is
  accepted from a member alone, and a member holds a bounded number at once. A request is
  admitted by its route, a declaration by its signature.
- The kernel is itself a component: it reads `locket:declaration`, publishes `locket:status`
  and its components' standard error as `locket:diagnostic`.
- It knows nothing of nix, of vendors, or of what a topic holds. WIT is the boundary between a
  component and its kernel; iroh is the boundary between two kernels; neither appears in the
  other.

## State

**The log** promises one total order; that an acknowledged event is held by a majority of the
`log` hosts; and that a `log` host lost loses nothing.

- An event is on a *topic* at an offset, with a key, its author and the log's time. A key's
  newest event is its value; a removal is an event.
- The log has two verbs. `append` appends a batch, every put or none. `subscribe` reads a
  topic, or one key of it, from every event or from each key's newest: the events held, a
  *bookmark*, then each batch appended and its bookmark. A table and a key's value are its
  folds, by one `Table` in a kernel and in a component. From the newest, it never yields an
  event a newer has replaced.
- A put may hold only while its key is absent or its newest event is the one read; otherwise
  the append is answered with the conflict, which names the key's newest offset.
- An append answers once and classes its failure. A refusal names the serial of the
  declaration the leader judged by; a host that holds a newer one answers it `retry`. A read, a
  subscription or a key's newest, waits for the log and resumes itself; a caller that needs a
  deadline states it.
- An event's type states which host may write a key, as a function of the declaration: a
  host its own status and switch, a platform's builder a build, an edge a certificate and an
  order. A put's value is its topic's event and its key the event's own; a removal is admitted
  by its key. The leader refuses any other put, as it refuses one with no grant.
- A topic states its *retention*: forever, a period, or *compaction* (the newest of each key).
  An event that expires as its key's newest is followed by its removal.
- The store is fjall; openraft replicates it. The declaration's `log` hosts are the membership,
  and the leader converges on that list whenever it differs. The first of them, by name, begins
  the log once every member answers and none holds one. Every other host is a client.
- An event's value is postcard of one type of `schema`. A topic's name carries its major
  version, a changed shape is a new name, and a test pins each type's structural hash, with
  those of the log's records and of what two kernels send.

| Topic | Key | Holds | Retention | Producer |
|---|---|---|---|---|
| `locket:declaration` | none | The signed declaration | Forever | The command |
| `locket:build` | A derivation | A build's serial, stage and outcome | A period | `nix` |
| `locket:switch` | A host | A switch's serial, stage and outcome | A period | `nixos`, `nix-darwin` |
| `locket:status` | A host | What its kernel runs, and its addresses | Compacted | `kernel` |
| `locket:diagnostic` | none | A line a component wrote to standard error, and how many were lost before it; its host is its author's | A period | `kernel` |
| `locket:certificate` | A host and a hostname | That edge's certificate chain | A certificate's lifetime | `reverse-proxy` |
| `locket:order` | A hostname | The order in flight for the name: its attempt and stage | A certificate's lifetime | `reverse-proxy` |

**Objects.** A *container* is a topic; an object is an event naming its content's hash and
size. An `object` host keeps content by hash, on its disk or in the *bucket* its `objects`
states, fetches what the log names and it lacks, and deletes what no held event has named for
seven days.
Every other host reads and writes through an `object` host as a request, and keeps nothing.
Content read whole is verified against its hash as it is read.

## Convergence

A *controller* is a component that subscribes to the log and reconciles toward its fold, over
a table that holds every event it appended itself. One rule decides
whether work for a declaration is taken again: `due(serial, attempt)`, over the attempt the log
holds for that serial.

**Building.** Locket keeps no cache beside nix's own substituters. `nix` on a builder realises
what the declaration names for its platform, records each build, and serves `locket:nix/store`
(`requisites`, `missing`, `export`) over nix's own export format. A host fetches from its
builder, and trusts what it serves. `locket:nix/copy` (`import`) no component imports: the
operator alone adds to a builder's store. A builder that lacks an output it recorded builds it
again.

**Switching.** `nixos` reads what the host runs from the host, not from the log; fetches the
declared system; and switches under a rollback timer, so a switch that is not confirmed reverts
by itself. A system that changes Linux or a filesystem is booted into under systemd's boot
counting. `nix-darwin` does the same with no rollback. Each stage is an event.

**The edge.** `reverse-proxy` holds 80, 443 and each port a module states. It terminates TLS in
its sandbox, obtains certificates by ACME, each one's key signing through `locket:identity`,
and hands each request to `wasi:http/handler`, which the kernel links to the app the hostname
belongs to. One order is in flight for a name across every edge: an edge takes it by a
conditional append, the event's time is its lease, every edge answers its challenge, and one
that fails is taken again by `due` over its attempt. A module's hostname is forwarded to its
port on its host behind a PROXY protocol header, its addresses the socket's; across hosts that
connection is one `CONNECT` request, which the edge alone makes and a client's never becomes.
No other host admits a port from the internet. A connection has a deadline for its hello and
for idleness.

**Secrets.** The kernel opens what is sealed to its host; `secrets` writes it to a memory
filesystem, and keeps each bucket's token file fresh from `locket:identity`.

**Providers.** A *provider* is a component for one vendor *account*. Every resource interface
(`locket:machine`, `locket:dns`, `locket:bucket`, `locket:account`) has one shape: `plan` states
the changes, by one diff of what is stated against what is held; `apply` makes one change a
person consented to and answers its outcome. `locket:machine`'s `apply` carries the platform's
image as a stream. A provider is granted what reaches its vendor, an API host and its token or
a directory of the host it runs on, and nothing else; records itself as *owner* of what it
makes; and changes nothing it does not own. A guest of a Mac is a machine, and its provider
runs on that Mac: `{ host, memory, disk }` and no other key, its home shared and sound offered.
A bucket's access is federated where the vendor allows: the vendor exchanges the host's own
token, whose issuer is the locket's relay, and no vendor key is stored.

## The command

`locket` is run by the operator on any machine. It runs a kernel in its own process whose key is
the locket's, which every host admits; that kernel runs each provider no host is stated to
run. The command alone reads the key and opens an account's token. A subcommand opens only what
it uses.

`deploy`, `diff`, `status`, `logs`, `ssh`, `new`, `seal`, `key`, `update`, `cost`. It exits 0
converged, 1 failed, 2 usage, 75 unfinished, 130 interrupted; `ssh` exits as the remote command
did.

- The declaration is stated before the operator's kernel starts, so a refusal changes nothing.
- A deploy is a plan of steps, a pure function of the declaration, what was observed and what
  was consented to. A step is taken once what it needs is made, and one that fails stops only
  what follows from it.
- A declaration is handed to each host before it is published: on a first deploy a host has no
  log until it holds one. A host answers the hand with its addresses, by which an edge a person
  brings is known.
- A failed build fails the deploy and changes no host. A deploy ends converged, or unfinished
  when nothing has moved for twenty minutes, twice what a switch waits for its confirmation.
- A machine's image is built by nix when a plan makes the machine, and sent with the change
  that makes it. The image is generic. A host's credential is a systemd credential in one
  place, `/loader/credentials/locket.cred` on its ESP: its provider writes it into the disk it
  makes, and a person who brings the machine installs the same file.

## The tree

Binaries are in `bin/`, the libraries they link and the two the components share in `crates/`,
components in `components/`; a package is named as its directory. `nix/tree.toml` states every
dependency a crate may have on the tree; `tests/tests/tree.rs` holds cargo to it.

| Crate | Is | May depend on |
|---|---|---|
| `crates/identity` | The key and what derives from it: seeds, keys, tokens, sealing, signatures | |
| `crates/schema` | What is signed, logged or sent; each request, generated from the WIT by its build | `identity` |
| `crates/locket` | What a component is written against: the WIT, its bindings, typed topics, settings | `schema` |
| `crates/net` | An iroh endpoint from a credential; a message and its streams; the network in memory | `identity`, `schema` |
| `crates/log` | The log, and `locket:log` over it | `schema`, `net` |
| `crates/object` | Objects, and `locket:blobstore` over them | `schema`, `net`, `log` |
| `crates/ssh` | The remote shell: the client, and `sshd` per request | `identity` |
| `crates/kernel` | The kernel: wasmtime under grants, the link, admission, the native components joined | All above but `locket` |
| `crates/manifest` | What nix prints as types, and the declaration it states | `identity`, `schema` |
| `crates/provider`, `crates/nix-store` | What the provider components share; what the nix components share | `locket` |
| `components/*` | One WebAssembly component each: `world.wit`, `component.toml`, `src/lib.rs` | `locket`, `provider`, `nix-store` |
| `bin/locket` | The command, the package `cli` | `identity`, `schema`, `net`, `log`, `ssh`, `kernel`, `manifest` |
| `bin/locketd` | `locketd`, a `main` over `kernel` | `identity`, `schema`, `net`, `kernel` |
| `tests` | A locket in one process, and the tests that cross a component | Any |
| `tests/guests/*` | The components the tests run, built by `tests/guests/build` | `locket` |

- A crate's interface is what its `lib.rs` shows. A caller that needs more shows the interface
  is wrong. An item public for a test alone is a defect.
- What a crate needs of the rest it states as a trait of its own; `kernel` implements it.
  `kernel` holds no logic of a component's.
- No type of an interface is written by hand: `wit-bindgen` in a component, wasmtime's
  `bindgen!` in a native crate, `schema`'s build for a request.
- A type is in `schema` only where it is signed, logged, sent between two crates or hosts, or
  is the log as a kernel and a component both use it: its two verbs, the typed topic and
  subscription over them, and their fold.
- No code names another component. A `match` on a principal decides nothing outside the
  declaration and the kernel's admission.

## Changing it

**Code.**
- Design first: a crate's public items and module layout are settled before its bodies. A
  module that is replaced is deleted and written again by someone who has not read it.
- Rust's standard idioms and the API Guidelines. A value has a type and is not a string. A
  foundational crate's type is used, not wrapped. Types parse through the standard traits.
- Use the ecosystem's current crate as its maintainers intend. Do not hand-roll what exists.
- Where the design does not cover a case, stop and report it. Do not write the branch.
- A decision taken before anything changes is a pure function of what was observed, refuses
  with a typed variant, and is tested as a unit.
- A library returns its crate's `thiserror` enum: a variant where some caller acts differently,
  the cause as `#[source]`. A failure is classed transient once, where its cause is seen, and
  read through `is_transient()`; a retry is backon's. An outcome the log keeps is a typed value.
  `anyhow` is the command's alone.
- Configuration is TOML; the wire and the store are postcard; JSON is where nix or a vendor
  speaks it.
- Rustdoc in the standard library's register. A comment states what the code does, never
  history or an alternative. A message is a short lowercase clause.
- No `unsafe` but in generated bindings. No `unwrap` outside tests; `expect` with its invariant.

**Tests.**
- In-process only. `tests::Sim` is a locket in one process: a test states its locket as
  `locket.toml`, and the `Sim` starts by the command's own deploy. Nix, each machine, the
  internet, each vendor and ACME are typed stand-ins that are always present; a test changes
  their state and reads what they did.
- Time is the kernel's clock over tokio's paused one, and every key, address, fault and delay
  derives from one seed. A test sleeps to let time pass and never advances the clock. It runs
  at each of several seeds, and a failure names the seed that replays it.
- What a test changes it changes as a person does: a file, then a deploy. A declaration no
  files state is signed by the test only where its name says what cannot be stated. A stand-in
  refuses what the real thing would: a call it does not model, a token or a signature that
  does not verify.
- Pure logic is tested as a unit over the canonical locket's values, `schema::test`.
- A test states one rule of the design, and its name is that rule as a clause. It asserts typed
  values and variants. Text is asserted only where a person reads it or the text is itself the
  rule.

**Building.**
- `nix/check <paths>` prints the shared type-check's diagnostics under the paths, as
  `crates/kernel` or `components/nix`. Nothing else runs cargo while code is written.
- `nix/gate` is the proof: `fmt`, `tree`, `nix`, `wasm`, `clippy`, `test`; `--from <step>`
  resumes, `--only <step>` runs one; logs are `target/gate/<step>.log`.
- `nix build .#default` is the package (`locket`, `locketd`, the release). `nix flake check`
  builds what a host installs: the package, an image and the app template.
- The journal is under `~/notes/transcripts/003-locket/claude/`: the newest numbered file is
  the checkpoint; briefs and reports are under `agents/`.
