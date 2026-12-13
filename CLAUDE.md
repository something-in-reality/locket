# locket

Locket runs a set of machines as one system. A person describes all of it in one directory and
signs it with one key. Every machine runs the same program, which runs exactly what the newest
signed declaration specifies.

This file is the design. The interfaces are the WIT under `crates/locket/wit`; the types that are
signed, logged or sent are in the crate `schema`; components are written against the crate
`locket`. The rustdoc of those crates is the reference.

## Principles

The rest of the design follows from these five principles. A change that breaks one is a change
of design.

1. **One declaration.** The *declaration* lists every host and everything that runs, as one
   signed value. Nothing runs unless the declaration lists it, and nothing else configures a host.
2. **One kind of program.** Everything that runs is a *component*: a stateless function behind
   typed interfaces. Its *world*, the set of interfaces it imports and exports, is the full extent
   of what it can do.
3. **One kind of call.** A *request* is a call to one function of an interface, from the component
   that imports it to the component that exports it. A request looks the same whether the handler
   is WebAssembly or native code, and whether it runs on this host or another.
4. **One log.** Everything that happens is an *event* in one ordered *log*. All state is computed
   from the log. The only other storage is for content too large for an event, an *object*, which
   an event refers to.
5. **One key.** A person keeps one secret. Every other key is derived from it with a name and an
   algorithm. No key is generated on a host or copied between hosts.

One rule of method also applies: **one way to do each thing.** When two mechanisms do the same
job, delete one. When a case needs a special branch, the model is wrong; find a model without the
special case. Derive state instead of storing it. Use the established names of the field; do not
invent new ones.

## A deploy, end to end

The system has one loop. Each later section describes one stage of it.

```
files ──nix──▶ evaluation ──manifest──▶ declaration ──key──▶ signed
                                                               │ sent to each host, then published
                                                               ▼
   status ◀── kernel runs components ◀── nixos switches ◀── nix builds
      │                                                        ▲
      └────────────── events on the log ───────────────────────┘
```

1. Nix evaluates the files once.
2. `manifest`, a pure function, computes the declaration from nix's output, or returns an error.
3. The command shows what will change and each provider's plan. Nothing outside the locket
   changes until a person approves.
4. Providers apply their plans: machines, DNS records, buckets.
5. The command signs the declaration, sends it to each host, and publishes it to the log.
6. The builder of each platform builds what its hosts need. Each host fetches its system and
   switches to it. Each kernel loads the components assigned to its host.
7. Every step is recorded as an event. The command follows the events until every host runs the
   declaration.

## The locket's files

A locket is a directory that is also a standard flake.

| Path | Contents |
|---|---|
| `locket.nix` | The locket's name, hosts and apps |
| `chain/<name>.nix` | One locket of a *chain* (several lockets under one key), instead of `locket.nix` |
| `flake.nix`, `flake.lock` | Standard nix files; the outputs are computed by locket from the directory, and each app is an input |
| `modules/<module>/<part>/` | A NixOS or nix-darwin module: `default.nix` (`{ nixos?; darwin?; }`), `secrets/`, `home/` |
| `users/<user>/` | A user: `default.nix`, `secrets/`, `home/` |
| `accounts/<vendor>/` | A vendor's accounts: `<account>.toml`, `token.secret` |

```nix
{
  name = "example";
  relay = "relay.example.org";                     # optional
  hosts.cloud = {
    platform = "aarch64-linux";
    machine.google-cloud = { account = "…"; zone = "…"; machine-type = "…"; };   # omit for a machine you install
    # or a guest of a Mac: machine.hypervisor = { host = "laptop"; memory = "12GiB"; disk = "100GiB"; };
    roles = [ "log" "object" "edge" ];
    objects.google-cloud = { account = "…"; bucket = "…"; };                       # omit for the host's disk
    modules = [ "base" "mail/server" ];
    users = [ "alice" ];
  };
  apps.site = { hosts = [ "cloud" ]; hostnames = [ "example.org" ]; };          # the flake input `site`
}
```

- `locket.nix` is a nix module, evaluated with locket's options (`nix/options/`); each vendor
  declares its own options beside its component (`components/<vendor>/machine.nix`,
  `bucket.nix`). An unknown key or vendor, or a value of the wrong type, fails `nix eval`, which
  names the option's path. A chain's file is named by its file name.
- `nix build .#options` renders the reference of `locket.nix`, including what each *role* runs,
  and of the `locket.<attr>` options through which a module tells locket everything: its
  hostnames, sealed files, buckets and users.
- A secret is a file encrypted under the key by `locket seal PATH` and stored next to its owner
  (`modules/<module>/<part>/secrets/`, `users/<user>/secrets/`, `accounts/<vendor>/`). There is
  no other kind of secret. Each deploy encrypts it again for each host that reads it.
- State that must survive a reboot is declared with impermanence's own option,
  `environment.persistence."/persist"`, in the module that owns the state. Locket does not
  classify or back up state; a module backs up to its bucket with its own tool.
- A hostname is served by exactly one thing: an app, or the ports of one module. Each setting is
  configured in the file of the thing it belongs to, and nothing has a default.
- The flake output `locket` contains each locket's file as nix evaluates it and, for each host,
  its system, platform, what its modules serve, secrets, buckets and firewall. The command reads only this output. The
  other outputs are nix's standard `nixosConfigurations` and `darwinConfigurations`, and each
  platform's image as `packages.<platform>.image`, which nix's own tools can build without
  locket.
- An *app* is a WebAssembly component in its own repository: a flake over `lib.app`, as a
  locket's flake is over `lib.outputs`, with a `world.wit`, a `src/lib.rs` and an optional
  `component.toml` (settings, grants, memory, topics). A component written only against WASI 0.3
  runs without changes.
- A locket adds an app as the flake input of the app's name and `apps.<name>`. `flake.lock`
  pins the app's revision, and only `locket update` (or `nix flake update`) moves it.
  Evaluation fails for an app with no input of its name.

## The declaration

`schema::Declaration` contains a serial number; each host with its key, platform, system (a store
path and its derivation), machine, `objects` and what its modules serve; the `log` hosts, `object` hosts,
builders and edges; each component with its source, world, hosts, hostnames, settings and grants;
and each topic with its retention.

- It is a function of the files and of the resources that exist. A declaration equal to the one
  running is not signed again. A locket's first declaration has serial 1.
- A host applies the newest declaration signed by the locket's key whose serial is higher than
  its current one, whether it reads it from the log or receives it from the operator or another
  member. It stores the declaration on disk and can start without the log.
- The declaration determines every *route* (which export an import reaches), every admission
  (whether a request from another host is one the declaration allows), and every placement. No
  other code makes these decisions.
- A setting is either a plain value or bytes encrypted for each host that runs the component.

## Components and worlds

A world is WIT, written the way WASI writes it. WASI's interfaces are version 0.3.2 and are used
unchanged. Where WASI has an interface only as a draft (`blobstore`), locket writes the draft in
0.3's style under the draft's name, as `locket:blobstore`, and will switch to WASI's version once
it is published. Where WASI has no interface (`locket:log`), locket defines its own package in the
same style.

| A world imports | Served by | A *grant* specifies |
|---|---|---|
| `wasi:clocks`, `wasi:random`, `wasi:cli` | The kernel | Nothing; every component has these |
| `wasi:sockets` | The kernel | Every port and address; `edge` alone has it |
| `wasi:filesystem` | The kernel | Directories on the host, or a private directory the host keeps for it |
| `wasi:http/client` | `edge` | Authorities it calls over `https`, on 443 or a configured port, which the kernel admits each request by; `edge` refuses every local address |
| `wasi:config/store` | The kernel | Its settings |
| `locket:identity` | The kernel | Audiences it may request a token for |
| `locket:log` | `log` | Topics, each for reading or writing |
| `locket:blobstore` | `object` | Containers |
| `locket:proc` | `proc` | Programs |
| Any other interface | The component that exports it | |

| A world exports | Effect |
|---|---|
| `wasi:cli/run` | Runs once the component is loaded |
| `wasi:http/handler` | Handles requests for the component's hostnames |
| Any other interface | Handles requests to that interface |

- An import that is not in the component's world is rejected at link time, per interface. An
  import with no grant reaches nothing. There is no separate authorization step.
- An interface between two components passes values, streams and futures, never a `resource`.
  Each function returns `result<_, error>`, where `error` is `retry(string)` or `reject(string)`.
- A component keeps no memory between decisions. A component that acts on events subscribes to a
  topic from `wasi:cli/run`, folds it, waits until it has read every offset it appended before it
  decides again, and records each action as an event. After a restart it folds again from each
  key's newest event.
- A component is WebAssembly unless the ecosystem's standard solution is native: `log` (fjall,
  openraft), `object` (`object_store`), `proc`, `ssh` (OpenSSH), and the kernel itself. Callers
  cannot tell the difference.

## The kernel

`locketd` is the only native program on a host. It does one thing: deliver a request from a
*principal* to the export that a route binds it to.

It guarantees that a component reaches nothing outside its world, that every request has a
principal that cannot be forged, that a component that fails is restarted, and that the host runs
exactly what the newest signed declaration specifies.

- A principal is a component on a host, or the *operator*. The kernel identifies the principal of
  every request, and `log` records the principal as the author of every event.
- The kernel is the WASI host. It has no HTTP client and no TLS: it carries a `wasi:http` request
  between components as a message, a component's `wasi:http/client` to `edge` and `edge`'s
  `wasi:http/handler` to the app that serves the request's name. It serves `wasi:sockets` to `edge`
  alone, over its `Network`. `identity` derives keys and encrypts with RustCrypto's `p256` and
  `aes-siv`. The host has one clock, and
  `wasi:clocks`, the log's timestamps and token times all read it.
- `locket:identity` answers `token(audience)` with a token signed by the key derived for the
  caller, issued by the locket's relay. It answers `key(name)` and `sign(name, data)` with a key
  derived for the caller and the name; no name yields the token key. A component holds a private
  key only when a library it uses can sign with nothing else; its grant then names the key, which
  is encrypted for its host.
- A component's source is native, the release (installed with the package), or a store path its
  host fetches. A component whose file has not arrived yet is waiting, not failed.
- Each component runs as one long-lived instance per host with bounded memory. An instance is
  replaced only once its replacement is running. An instance that traps is restarted with
  backoff, and its in-flight requests are answered `retry`. An instance that does not yield is
  preempted every ten milliseconds.
- The set of running instances is a diff: the instances the declaration lists against the
  instances running, as changes to start, replace, cancel or stop.
- Each kernel has one iroh endpoint, keyed by its host. A request is one QUIC stream carrying the
  sender, target, interface, function and values, encoded with postcard; each `stream` among the
  values is a separate QUIC stream. The log uses its own protocol alongside this one. A component
  that imports an interface it also exports reaches its own instance on the host that its
  request's first value names.
- An endpoint is a member if the declaration lists its key or its key is the locket's key. A
  host with no declaration has the locket's key as its only member. Connections are accepted only
  from members, and each member may hold a bounded number of connections. A request is admitted by
  its route, and a declaration by its signature.
- The kernel is itself a component: it reads `locket:declaration`, and publishes
  `locket:status` and its components' standard error as `locket:diagnostic`.
- The kernel knows nothing of nix, of vendors, or of what a topic contains. WIT is the boundary
  between a component and its kernel; iroh is the boundary between two kernels. WIT does not
  appear between kernels, and iroh does not appear between a component and its kernel.

## State

**The log** guarantees one total order, that every acknowledged event is stored on a majority of
the `log` hosts, and that losing one `log` host loses no data.

- An event belongs to a *topic*, at an offset, with a key, an author and a timestamp from the log.
  The newest event for a key is the key's value; a removal is also an event.
- The log has two operations. `append` appends a batch of puts atomically. `subscribe` reads a
  topic, or one key of it, either from the start or from each key's newest event: first the stored
  events, then a *bookmark*, then each appended batch followed by its bookmark. A table and a
  key's value are folds over a subscription, computed by the same `Table` type in a kernel and in
  a component. When reading from the newest events, a subscription never yields an event that a
  newer one has replaced.
- A put can be conditional: it succeeds only if its key is absent or its newest event is the one
  that was read. Otherwise the append returns a conflict with the key's newest offset.
- An append returns once, with its failure classified. A rejection names the serial of the
  declaration the leader used to judge it; a host that has a newer declaration returns `retry`.
  A read (a subscription, or a key's newest value) waits for the log and resumes on its own; a
  caller that needs a deadline sets one.
- An event's type defines which host may write a key, as a function of the declaration: a host
  writes its own status and switch, a platform's builder writes builds, and an edge writes
  certificates and orders. A put's value must be its topic's event type and its key the event's
  own key; a removal is admitted by its key. The leader rejects any other put, and any put
  without a grant.
- Each topic has a *retention*: forever, a period, or *compaction* (only the newest event per
  key). When an event that is its key's newest expires, a removal is appended for the key.
- The store is fjall, replicated with openraft. The declaration's `log` hosts are the
  membership, and the leader updates the membership whenever it differs from that list. The first
  `log` host by name initializes the log once every member responds and none already has one. All
  other hosts are clients.
- An event's value is the postcard encoding of one type from `schema`. A topic's name includes
  its major version, and a changed shape requires a new name. A test pins the structural hash of
  each type, along with those of the log's records and of the messages between kernels.

| Topic | Key | Contents | Retention | Producer |
|---|---|---|---|---|
| `locket:declaration` | none | The signed declaration | Forever | The command |
| `locket:build` | A derivation | A build's serial, stage and outcome | A period | `nix` |
| `locket:switch` | A host | A switch's serial, stage and outcome | A period | `nixos`, `nix-darwin` |
| `locket:status` | A host | What its kernel runs, and its addresses | Compacted | `kernel` |
| `locket:diagnostic` | none | A line a component wrote to standard error, and the number of lines dropped before it; the host is the author's | A period | `kernel` |
| `locket:certificate` | A hostname | Its certificate chain | A certificate's lifetime | `edge` on the first edge |

**Objects.** A *container* is a topic, and an object is an event that records its content's hash
and size. An `object` host stores content by hash, on its disk or in the *bucket* configured as
its `objects`. It fetches content the log refers to that it does not have, and deletes content
that no stored event has referred to for seven days. Every other host reads and writes objects
through an `object` host with requests, and stores nothing. Content that is read in full is
verified against its hash while it is read.

## Convergence

A *controller* is a component that subscribes to the log and reconciles toward its fold, over a
table that includes every event it appended itself. A single rule decides whether work for a
declaration is attempted again: `due(serial, attempt)`, over the attempt the log records for that
serial.

**Building.** Locket has no cache besides nix's own substituters. `nix` on a builder realises
what the declaration lists for its platform, records each build, and serves `locket:nix/store`
(`requisites`, `missing`, `export`) in nix's own export format. A host fetches from its builder
and trusts what it receives. No component imports `locket:nix/copy` (`import`): only the
operator adds to a builder's store. A builder that is missing an output it recorded builds it
again.

**Switching.** `nixos` reads the host's current system from the host itself, not from the log;
fetches the declared system; and switches under a rollback timer, so that a switch that is not
confirmed reverts automatically. A system that changes the Linux kernel or a filesystem is booted
into using systemd's boot counting. `nix-darwin` does the same without rollback. Each stage is
recorded as an event.

**The edge.** `edge` is the only component with sockets, on every host and in the operator's
kernel. On an edge it listens on port 80, which redirects to HTTPS, and on each port of the
declaration's table (`schema::edge::Table`): 443 for each app's hostname, and each public port a
module serves through `locket.serve`, as `terminate` (TLS ends at the edge), `passthrough` (routed
by SNI) or `raw` (bytes untouched, for STARTTLS). It ends TLS for an app's hostname and sends each
request to the app through `wasi:http/handler`; it carries every module's connection, behind a
PROXY v2 header (with the SSL TLV where it ended TLS), to the edge of the module's host through
`locket:edge`, which connects to the port on its loopback address. The first edge is the one ACME
client: it orders each hostname's certificate over TLS-ALPN-01, any edge carrying the CA's
connection to it, and publishes the chain. Each certificate's key is derived from the locket's key
by the command and sealed to every edge and to the host whose modules serve the name, whose edge
writes the key and chain to files and whose `certificate.restartUnits` restart on renewal. Out,
`edge` exports `wasi:http/client`: it resolves, refuses every local address, and sends over TLS.
On every host it runs a `CONNECT` and SOCKS5 proxy for host software on the loopback address,
which reaches the internet from the nearest edge, and answers the relay's access check.

**Secrets.** The kernel decrypts what is encrypted for its host; `secrets` writes it to a memory
filesystem, and keeps each bucket's token file current using `locket:identity`.

**Providers.** A *provider* is a component for one vendor *account*. Every resource interface
(`locket:machine`, `locket:dns`, `locket:bucket`, `locket:account`) has the same shape: `plan`
returns the changes, computed by one diff of the configured resources against the existing ones;
`apply` makes one change that a person approved and returns the outcome. `locket:machine`'s
`apply` receives the platform's image as a stream. A provider is granted only what it needs to
reach its vendor: an API host and its token, or a program on the host it runs on. It records
itself as the *owner* of each resource it creates and changes nothing it does not own. A guest
of a Mac is a machine, and its provider runs on that Mac and runs the hypervisor's command line
(`list --json`, `apply`, `delete`), with the owner as a label. A guest is configured with
`{ host, memory, disk }` and no other key; its home and sound are the hypervisor's defaults. A
bucket's access is federated where the vendor supports it: the vendor exchanges the host's own
token, issued by the locket's relay, so no vendor key is stored.

## The command

The operator runs `locket` on any machine. It runs a kernel in its own process, keyed with the
locket's key, which every host accepts; that kernel runs each provider that is not assigned to a
host. Only the command reads the key and decrypts account tokens. Each subcommand decrypts only
what it uses.

The subcommands are `deploy`, `diff`, `status`, `logs`, `ssh`, `new`, `seal`, `key`, `update` and
`cost`. The exit code is 0 when converged, 1 on failure, 2 for a usage error, 75 when unfinished
and 130 when interrupted; `ssh` exits with the remote command's status.

- The declaration is computed before the operator's kernel starts, so an error at that stage
  changes nothing.
- A deploy applies its plan in a fixed sequence: machines, buckets, records and accounts; then
  the declaration is signed, sent to each host, copied to the builders, published and followed.
  A failed action stops only the actions that need it: a host whose machine was not created is
  not sent the declaration.
- A declaration is sent to each host before it is published, because on a first deploy no host
  has a log until it has a declaration. Each host responds with its addresses, which is how the
  command learns the address of an edge that a person installed.
- A failed build fails the deploy and changes no host. A deploy ends converged, or unfinished
  when no host has changed for twenty minutes, which is twice the time a switch waits for
  confirmation.
- A machine's image is built by nix when a plan creates the machine, and is sent with the change
  that creates it. The image is generic. A host's credential is a systemd credential stored in
  one place, `/loader/credentials/locket.cred` on its ESP. The provider writes it into the disk
  it creates, and a person who installs the machine themselves installs the same file.

## The tree

Binaries are in `bin/`; the libraries they link, and the two libraries the components share, are
in `crates/`; components are in `components/`. Each package is named after its directory.
`nix/tree.toml` lists every dependency a crate may have within the tree, and `tests/tests/tree.rs`
checks cargo's dependency graph against it.

| Crate | Contents | May depend on |
|---|---|---|
| `crates/identity` | The key and everything derived from it: seeds, keys, tokens, encryption, signatures | |
| `crates/schema` | Everything signed, logged or sent; each request type, generated from the WIT by its build script | `identity` |
| `crates/locket` | The API components are written against: the WIT, its bindings, typed topics, settings | `schema` |
| `crates/net` | An iroh endpoint from a credential; messages and their streams; an in-memory network | `identity`, `schema` |
| `crates/log` | The log, and `locket:log` on top of it | `schema`, `net` |
| `crates/object` | Objects, and `locket:blobstore` on top of them | `schema`, `net`, `log` |
| `crates/ssh` | The remote shell: the client, and `sshd` per request | `identity` |
| `crates/kernel` | The kernel: wasmtime with grants, linking, admission, and the native components | All of the above except `locket` |
| `crates/manifest` | Nix's output as types, and the declaration computed from it | `identity`, `schema` |
| `crates/provider`, `crates/nix-store` | Code shared by the provider components; code shared by the nix components | `locket` |
| `components/*` | One WebAssembly component each: `world.wit`, `component.toml`, `src/lib.rs` | `locket`, `provider`, `nix-store` |
| `bin/locket` | The command, package `cli` | `identity`, `schema`, `net`, `log`, `ssh`, `kernel`, `manifest` |
| `bin/locketd` | `locketd`, a `main` over `kernel` | `identity`, `schema`, `net`, `kernel` |
| `tests` | A locket in one process, and the tests that involve more than one component | Any |
| `tests/guests/*` | The components the tests run, built by `tests/guests/build` | `locket` |

- A crate's interface is what its `lib.rs` exports. If a caller needs more, the interface is
  wrong. An item that is public only for a test is a defect.
- When a crate needs something from the rest of the system, it defines a trait of its own, and
  `kernel` implements it. `kernel` contains no component logic.
- No interface type is written by hand: use `wit-bindgen` in a component, wasmtime's `bindgen!`
  in a native crate, and `schema`'s build script for request types.
- A type belongs in `schema` only if it is signed, logged, or sent between two crates or hosts,
  or if it is part of the log's API used by both kernels and components: the two operations, the
  typed topic and subscription built on them, and their fold.
- No code refers to a specific other component by name. A `match` on a principal decides nothing
  beyond what the declaration and the kernel's admission already decide.

## Changing it

**Code.**
- Design first: settle a crate's public items and module layout before writing function bodies.
  When a module is replaced, delete it and have it rewritten by someone who has not read the old
  version.
- Follow Rust's standard idioms and the API Guidelines. Give values real types, not strings. Use
  a foundational crate's types directly; do not wrap them. Parse through the standard traits.
- Use the ecosystem's current crate the way its maintainers intend. Do not reimplement what
  exists.
- When the design does not cover a case, stop and report it. Do not add a branch for it.
- A decision made before anything changes is a pure function of what was observed, returns a
  typed error variant when it refuses, and is unit tested.
- A library returns its crate's `thiserror` enum, with a separate variant only where some caller
  handles it differently, and the cause as `#[source]`. A failure is classified as transient once,
  where its cause is detected, and read through `is_transient()`; retries use backon. An outcome
  the log records is a typed value. Only the command uses `anyhow`.
- The locket's file is nix; other configuration is TOML; the wire format and the store use
  postcard; JSON is used only where nix or a vendor requires it.
- No `unsafe` except in generated bindings. No `unwrap` outside tests; use `expect` with the
  invariant it relies on.

**Voice.** Everything a person reads (command output, error messages, rustdoc, and this file) is
written in the plain technical register of the Rust toolchain: cargo's output, rustc's
diagnostics, and the standard library's documentation.
- Command output follows cargo. Progress is a bold verb right-aligned to twelve columns,
  followed by its subject (`   Switching laptop`, `    Finished deploy in 4m 12s`). Diagnostics
  start with `error:`, `warning:`, `note:` or `help:`. A plan line starts with `+`, `-`, `~` or
  `±`.
- A message is lowercase, has no trailing period, and states the thing and what went wrong:
  `failed to read credential at {path}`, `unknown key {key}`, `expected X, found Y`. A
  suggestion goes in a separate `help:` line.
- Rustdoc describes what an item does, in the standard library's style: "Returns …", "Creates
  …", with `# Errors` and `# Panics` sections. A comment describes what the code does, never its
  history or an alternative.
- Use the ordinary word: "configured", "exists", "created", "added", "running", not "stated",
  "held", "made", "brought in", "standing". Do not personify code or chain possessives ("its
  kernel's status's host"). Do not write definitional sentences that restate a name, slogans in
  place of explanations, or lists of three for rhythm.

  | Before | After |
  |---|---|
  | ``error: this machine is no host of a locket; name the locket's files with `-C` `` | `error: this machine is not a host of any locket`, then ``help: pass `-C <DIR>` with the locket's directory`` |
  | `✗ laptop: its switch failed: not confirmed within the confirm timeout; reverted` | `error: failed to switch laptop: switch not confirmed before the timeout; reverted` |
  | `` `{0}`'s platform has no builder `` | `` no builder for the platform of `{0}` `` |

**Tests.**
- Tests run in-process only. `tests::Sim` is a locket in one process: a test gives it the locket
  as nix evaluates `locket.nix`, a typed value (the canonical one is `manifest::test::locket`),
  as it gives a host's evaluation, and the `Sim` starts with the command's own deploy. Nix, each machine, the
  internet, each vendor and ACME are typed stand-ins that are always present; a test changes
  their state and inspects what they did.
- Time is the kernel's clock over tokio's paused clock, and every key, address, fault and delay
  is derived from one seed. A test sleeps to let time pass and never advances the clock
  directly. Each test runs with several seeds, and a failure reports the seed that reproduces it.
- A test changes things the way a person does: by changing that value or a file, then
  deploying. A test signs a
  declaration that no files produce only when its name explains what the files cannot express. A
  stand-in rejects what the real system would reject: a call it does not model, or a token or
  signature that does not verify.
- Pure logic is unit tested against the canonical locket's values in `schema::test`.
- Each test checks one rule of the design, and its name states that rule. Tests assert typed
  values and variants. Text is asserted only where a person reads it, or where the text itself is
  the rule.

**Building.**
- `nix/check <paths>` prints the shared type-check's diagnostics for the given paths, such as
  `crates/kernel` or `components/nix`. Nothing else runs cargo while code is being written.
- `nix/gate` is the proof: `fmt`, `tree`, `nix`, `wasm`, `clippy`, `test`. `--from <step>`
  resumes at a step, and `--only <step>` runs one step; logs are in `target/gate/<step>.log`.
- `nix build .#default` builds the package (`locket`, `locketd`, the release). `nix flake check`
  builds what a host installs: the package, an image and the app template.
- The journal is under `~/notes/transcripts/003-locket/claude/`: the newest numbered file is the
  checkpoint, and briefs and reports are under `agents/`.
