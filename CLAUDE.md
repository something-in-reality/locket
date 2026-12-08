# Locket

A capability platform for your own machines. One declaration states every machine and every
component; a kernel on each host runs the components and admits exactly the routes the declaration
derives.

| Document | Holds |
|---|---|
| `README.md` | What a user starts from: terms, the files `locket new` writes, commands |
| Crate-level rustdoc | How a crate works (`cargo doc --no-deps --workspace`); a command's behaviour is its help |
| A component's `world.wit` | What the component asks and answers |
| This file | The design across crates and the rules for working here |

A fact a test pins is stated by that test. Update a line here when a change makes it false.

## Intent

One key owns one person's lockets. Three measures decide a design, in order:

1. It fits in one head. A change that adds a concept removes one where it can.
2. A part can be changed alone. Each component has a world and its own tests.
3. It reads like what it stands on: nix's, NixOS's, systemd's, iroh's, WASI's, the component
   model's and Rust's names and shapes, used as their maintainers intend.

Mechanism is the kernel's and policy a component's. State is derived: a system is a function of
the locket's files, the graph of its worlds, a host of the log.

| Kind of code | Is | Lives in |
|---|---|---|
| Library | Pure computation: no state, no authority | `lib/`, `locket/` |
| Component | What holds state, holds authority or acts, asked through its world | `components/`, or a repository of its own |
| Kernel | What is trusted to name each caller and admit each request | `kernel/` |

`locket`, the operator's program, is a caller: it reads the files, derives the graph, and asks.

## Vocabulary

| Word | Meaning | In the code |
|---|---|---|
| locket | Hosts that share one log, and the files that state them. | `declaration::Locket`; `graph::Declaration`, the log's record of one |
| host | A machine in a locket. | `Seed<Host>`, `declaration::Host` |
| module, part | nix configuration that says what a host is; a part is one file of it. | `modules/<module>/<part>.nix` |
| kernel | The one native program on a host: it loads components, delivers requests and admits each by the graph. | `kernel`, `locket-kernel` |
| component | A named thing that answers requests, a WebAssembly component; `kernel`, `blob` and `proc` are the kernel's own code. | `components/<name>`; `graph::Component` |
| world | A component's WIT world: each line one thing it asks or answers. | `world.wit` |
| request, reply | One call of one component by a caller, and its answer. | `locket::Request` |
| topic, event | A named, ordered stream of the log, and one record of it. | `locket::Event`, `locket::Record` |
| blob | Content named by its BLAKE3 hash, with its size and media type. | `locket::Blob` |
| graph, route | Every import of every world bound to what answers it; one binding. | `graph::Graph`, `graph::Route` |
| grant | What an import that reaches outside the graph is scoped to. | `graph::Grants` |
| caller | Who makes a request: a component, a host, an operator, a person, or nobody. | `locket::Caller` |
| statement | A caller's proof of who it is: a subject and an expiry, signed by a key of the seed's tree. | `identity::Statement` |
| operator | A `locket` process, admitted by the locket key's statement of its endpoint. | `Caller::Operator` |
| key | The one secret a person holds, `~/.config/locket/key` or `LOCKET_KEY`. | `Seed<Root>` |
| chain | Several lockets under one key, one file each in `chain/`. | `Seed<Locket>` per locket |

## Layout

In dependency order:

```
lib/identity/      seeds, ids, names, sealing, statements, Credential
lib/net/           a kernel's endpoint from its credential, Alpn, Admit, Backoff; loopback for tests
lib/nix/           the nix daemon's protocol over any stream, evaluation, flakes, profiles
lib/blob/          the blob store over iroh-blobs: add, read, hold, fetch
lib/ssh/           SSH over a stream of a net endpoint: keys a seed derives, sshd per connection, the client session
lib/closure/       a nix closure as a hash sequence: added from nix's store, installed into it
locket/            the crate `locket`: the plug, the requests and events of locket's components, a component's runtime, `locket::test`
locket/macros/     `locket::component!`: a crate's `world.wit` as Rust
lib/graph/         the Declaration: hosts, components, routes, grants, access; `resolve`, which derives the graph
kernel/            `locket-kernel`: wasmtime, WASI, the wire, the web, programs, blobs; `kernel::test::Locket`
components/<name>/ one component: `world.wit`, `src/`
lib/declaration/   the locket's files, the tree walk, secrets
lib/provider/      Requirements, Provider and Driver; Image and the volume that carries a credential
lib/build/         the generated flake, evaluation, each host's configuration.json; the NixOS and darwin modules
lib/deploy/        `diff`, `deploy` and `status`: one module a stage, and render
providers/         `accounts`: the Provider of provider accounts; `hypervisor`: the Driver of guests on a Mac
bin/locket/        `locket`, the operator's program
bin/launcher/      `Locket`, launchd's wrapper of the kernel on a Mac; TCC names it
nix/               packages (the kernel, the components, the image), checks, the development shell
```

The lockets this locket deploys live in `~/code/infrastructure`, a separate repository. The
hypervisor is a program of its own repository, `~/code/hypervisor`.

## The plug

Everything a component asks or answers is a line of its world. A line is a WASI interface, one of
the kernel's own, or one of five interfaces of a named package, each over bytes and each using
`locket:plug/types`. `wasi:cli`, `wasi:clocks`, `wasi:random` and `locket:plug/types` are lines
of every world, which Rust's `std` imports and no world writes.

```wit
package <namespace>:<name>@<major>.0.0;

// A component's requests.
interface ask    { ask:    async func(request: list<u8>) -> result<list<u8>, refusal>; }
interface answer { answer: async func(caller: caller, request: list<u8>) -> result<list<u8>, refusal>; }

// A topic's events.
interface publish { publish: async func(key: list<u8>, value: option<list<u8>>, blobs: list<blob>,
                                        after: option<u64>) -> result<published, refusal>; }
interface handle  { handle:  async func(event: event) -> result<_, refusal>; }
interface read {
    get:     async func(key: list<u8>) -> result<option<event>, refusal>;
    entries: async func(after: option<list<u8>>, limit: u32) -> result<list<event>, refusal>;
    range:   async func(after: option<u64>, limit: u32) -> result<list<event>, refusal>;
}
```

```wit
package locket:plug@1.0.0;

interface types {
    /// Who asks.
    variant caller {
        component(placement),   // a component, on the host named
        host(string),           // a host's kernel
        operator,               // a `locket` process the locket's key admits
        person(string),         // a person, by the address a statement proves
        nobody,
    }
    record placement { component: string, host: string }

    /// Why a request is not answered: to be asked again later, or refused for good.
    variant refusal { retry(string), reject(string) }

    /// A blob: its BLAKE3 hash, its size in bytes, and its media type.
    record blob { hash: list<u8>, size: u64, media-type: string }

    /// An event as the log holds it: its offset in the log's one sequence, the log's time in
    /// nanoseconds since the Unix epoch, who published it, and what it holds.
    record event {
        offset: u64, time: u64, author: caller,
        key: list<u8>, value: option<list<u8>>, blobs: list<blob>,
    }

    /// A publish stored at this offset, or not stored: its key holds a later event, at this one.
    variant published { stored(u64), conflict(u64) }
}
```

- A package names a component's requests (`ask`, `answer`) or a topic (`publish`, `handle`,
  `read`). The name with its major version is the identity: `locket:log@1`, `scraper:listings@2`.
  A type whose shape changes takes a new major, which is a new name.
- The bytes are postcard of a Rust type, encoded once by the sender and decoded once by the
  receiver. The type states its name: `locket::Request` (`COMPONENT`, `Reply`) and
  `locket::Event` (`TOPIC`, `Key`). A package's requests are one type, an enum, and its replies
  one. Both ends share the crate that defines it.
- Every such type derives `postcard_schema::Schema`. The hash of its schema is pinned by a test
  beside the type, carried by every built component that names the type, and compared by `diff`
  at both ends of every route: a difference is a refusal. The log never holds it.
- An event with no value removes its key. A topic's newest event of a key is the key's value:
  `get` and `entries` read that table, `range` the topic's history.
- Web requests are `wasi:http`: a component answers them by exporting `wasi:http/handler`, asks a
  component that holds a name by importing it, and asks the internet by importing
  `wasi:http/client`.
- Large data is a blob. An event announces blobs beside its value; a dataframe is Arrow, a model
  its weights, an image an image.

A component's crate is its `world.wit`, its Rust, and `locket::component!`, which reads the world
and routes each export to a function. No other WIT file exists in its repository.

```wit
package example:site;

world site {
    import scraper:listings/read@1.0.0;
    import locket:mail/ask@1.0.0;
    export scraper:listings/handle@1.0.0;
    export wasi:http/handler@0.3.0;
}
```

```rust
locket::component! {
    "scraper:listings/handle" => listed,
    "wasi:http/handler" => serve,
}

/// Mails each listing under the limit.
async fn listed(listing: Record<Listing>) -> Result<(), Refusal> {
    if let Some(listing) = listing.value.filter(|listing| listing.price < LIMIT) {
        ask(&mail::Request::send(OWNER, &listing)).await?;
    }
    Ok(())
}
```

`ask`, `publish` and `get` take a type, and a crate that uses one whose name its world does not
import fails to build. A handler is handed a key's removal as a record with no value. A component's logic is plain functions, tested on the build machine's own target;
`locket::test` answers its asks.

## The kernel

`locket-kernel` runs on every host as root, under systemd or launchd. It holds the host's
`Credential<Host>`, the blob store, the newest `Declaration` it applied, and wasmtime's cache of
compiled components. It does three things: loads each component of its host by hash, delivers
each request, and admits each by the graph.

| A world's line | The kernel |
|---|---|
| `import <c>/ask` | Hands the request to the component that exports `<c>/answer`: its instance on this host where it has one, else the first of its hosts that answers, in the declaration's order |
| `export <c>/answer` | Calls it for each such request, naming the caller |
| `import <t>/publish` | Asks `log` to append the event, naming its author |
| `import <t>/read` | Asks `log` |
| `export <t>/handle` | Calls it for each event `delivery` hands the component |
| `export wasi:cli/run` | Calls it once the component is loaded, and again after it returns |
| `export wasi:http/handler` | Calls it for each request to one of the component's `names`, and each request to a port its grant listens on |
| `import wasi:http/handler` | Routes the request by its authority to the component that holds the name |
| `import wasi:http/client` | Sends the request to a host its grant lists |
| `import wasi:filesystem`, `wasi:sockets` | Its grant's directories, ports and addresses |
| `import wasi:config/store` | Its `config`, its secrets, and its key where granted |
| `import wasi:cli`, `wasi:clocks`, `wasi:random` | Every component's; stdout and stderr are journal lines with the field `component` |
| `import locket:blob/store`, `locket:proc/programs`, `locket:kernel/ask` | The kernel's own code |

An import with no route and no grant fails the load. A component runs as one instance per host,
which answers its requests concurrently and lives until it traps, its hash changes or the
declaration drops it. The kernel bounds its memory, yields it at each epoch, and starts a trapped
one again after a wait that doubles to five minutes. Requests in flight when an instance ends are
answered `retry`. A component's synchronous call of WASI holds its whole instance, so `log`
commits a batch at a time.

The kernel checks a component against its world by interface name and semver-compatible version:
a guest's `wasi:*@0.3.2` is the kernel's `0.3.0`.

### The kernel's own components

```wit
package locket:blob@1.0.0;

interface store {
    use locket:plug/types@1.0.0.{blob, refusal};
    /// The bytes of `blob`, fetched first where this host lacks it.
    read: async func(blob: blob) -> result<stream<u8>, refusal>;
    /// Adds the bytes of `data`, read to its end.
    add: async func(data: stream<u8>, media-type: string) -> result<blob, refusal>;
    /// Holds `blob` on this host, fetched from the endpoint named, until released.
    hold: async func(blob: blob, provider: list<u8>) -> result<_, refusal>;
    release: async func(hash: list<u8>) -> result<_, refusal>;
    held: async func() -> list<blob>;
}
```

```wit
package locket:proc@1.0.0;

interface programs {
    use locket:plug/types@1.0.0.{refusal};
    record command {
        program: string,                      // a program of the host's system, by name
        arguments: list<string>,
        environment: list<tuple<string, string>>,
        directory: option<string>,
    }
    /// Runs `command`, fed `stdin`: its standard output, its standard error, and its exit status,
    /// 128 and the signal's number for a program a signal ended.
    run: async func(command: command, stdin: stream<u8>)
        -> result<tuple<stream<u8>, stream<u8>, future<s32>>, refusal>;
}
```

`locket:kernel@1` is asked as any component is: what the kernel runs
(`State`), a declaration for a kernel that holds none (`Declare`, from an operator), and an event
for a component of this host (`Handle`, from `delivery`). `kernel` handles `locket:declaration`:
each event is the declaration its host applies.

### Grants

A world states what a component reaches for; a grant scopes each import that reaches outside the
graph. An import with no grant reaches nothing.

```toml
[components.<name>.grants]
state      = true                                  # a directory of its own at `/state`, kept across boots
cache      = true                                  # a directory of its own at `/cache`
filesystem = { "/run/current-system" = "read" }    # a host path: "read" or "write"
sockets    = { listen = [5353], connect = ["192.0.2.1:53"] }
http       = { listen = [80, 443], hosts = ["api.resend.com"] }   # hosts by name, any port
proc       = ["nix", "systemd-run"]                # programs of the host's system, by name
key        = true                                  # the key its host derives by its name, in `wasi:config`
```

The grants of locket's own components are the release's; a locket's file states the grants of its
own.

### Applying a declaration

The kernel applies the newest `Declaration`: it fetches each component of its host by hash,
checks its imports and exports against the world the declaration states, links it by the routes
and grants, and starts it; stops what the declaration drops; and replaces an instance whose hash,
grants or routes changed once its requests in flight are answered. A release's own components
are files of the kernel's package, added to the blob store at start.

A kernel that holds no `Declaration` takes its first from the store host its credential names, or,
where it is that host, from an operator (`locket:kernel`'s `Declare`). Every later one is an event
of `locket:declaration`.

### Between hosts

A kernel's endpoint is built from its credential alone (`net::Endpoint::builder`); `net` is the
one place iroh is configured. An endpoint's relays are iroh's and, where `[locket] relay` states
one, the locket's beside them, which the edge's kernel serves.

| Protocol | ALPN | Carries | Admitted |
|---|---|---|---|
| Admission | `locket/admission/1` | An operator's statement | Any peer |
| The wire | `locket/kernel/1` | `ask`, `publish`, `get`, `entries`, `range` and `handle`, as irpc requests | A host of the newest `Declaration`, each request by the graph; an operator, any |
| The web | `locket/http/1` | HTTP/1.1, one request a stream | As the wire |
| Blobs | `/iroh-bytes/4` | iroh-blobs, pull only | Hosts and operators |
| SSH | `locket/ssh/1` | One OpenSSH `sshd -i` a stream | Operators and hosts |

A request from another host names the component that asks; the kernel holds it to the graph as it
holds its own.

### The web

On a host where a component's grant listens, the kernel binds those ports: plain HTTP on 80, and
TLS on 443 with a certificate by ACME (TLS-ALPN-01) for every name of the declaration, kept in its
state. Each request goes to that component's handler; locket's `gateway` is a
`wasi:http/middleware`. A name a module's own software answers is passed through by its
ClientHello's name to the loopback port the module states (`locket.passthrough.<name>`).

A request carries its caller as `Authorization: Bearer <statement>`. The kernel verifies the
statement, admits the request by the component's `access`, and hands the handler the caller in the
header `locket-caller`, which it sets on every request it delivers, a component's own included: `401` with no statement where
one is needed, `403` for a caller `access` does not list.

## Callers and admission

Every request has a caller, named by the kernel that delivers it:

| Caller | Known by | May |
|---|---|---|
| Component | The kernel that loaded it, vouched for by its host's key on the wire | Exactly its routes |
| Host | Its key, a `Seed<Host>` of the newest `Declaration` | Read `locket:declaration`; fetch blobs |
| Operator | A statement of its endpoint id, signed by the locket's key | Anything |
| Person | A statement of an address, signed by the key of a `sign-in` of the newest `Declaration` | A component with a name, where its `access` lists the address or its domain |
| Nobody | Nothing | A component whose `access` is `public` |

Admission is this one table, a pure function of the newest `Declaration` (`graph::Admission`).
Before any `Declaration`, operators alone are admitted.

A statement is a PASETO `v4.public` token: a subject, an expiry, and the signer's key id. Every
persistent key derives from the key, each level by BLAKE3 `derive_key` under a context string that
says `locket`; none is generated on a host or copied between hosts.

```
Seed<Root>                the key
└─ Seed<Locket>           by the locket's name; signs operators' statements
   └─ Seed<Host>          by the host's name; the kernel's endpoint
      └─ Seed<Component>  by the component's name; its host derives it for a `key` grant
```

`access` is a flat list: addresses, `@domain`, or `public`.

## The log

One totally ordered store of events, each on a topic at an offset of one sequence across every
topic, stamped with its author and the log's time, which never decreases. `log` is a component
of one host, the store host, on redb in its `state`; a transaction is a batch, stored whole and
synced, or not at all.

- A topic has one publisher: the one component whose world imports its `publish`. `resolve`
  refuses two.
- A publish may be conditional on its key's newest event (`after`), as etcd's `Txn` compares.
- A blob is kept while the log names it: the store host holds each blob the newest event of a key
  names, fetched from the endpoint that published it, and releases what no key names. A blob
  whose media type is a hash sequence holds each blob it lists. A blob added and not yet named is
  held for `blob::UNNAMED`.

`delivery` runs beside `log`. It hands each event of a topic to every component whose world
exports the topic's `handle`, in the topic's order for each key:

- A component placed on several hosts is a pool: an event goes to the host its key's shard is
  assigned, `delivery::SHARDS` shards dealt across the hosts in the declaration's order. A host's
  own components each handle every event.
- A handler's reply is one of three: handled, and the position moves on; `retry`, and the event is
  handed again after a wait that doubles to five minutes; `reject`, and the event is recorded on
  `locket:refused` and the position moves on.
- A position is an event of `locket:position`, keyed by subscriber, topic and shard. An event is
  handed at least once; a handler is idempotent.

| Topic | Key | Published by | Holds |
|---|---|---|---|
| `locket:declaration@1` | none | An operator | The `Declaration` |
| `locket:run@1` | A derivation | `build` | A build's progress, then its outcome: each output's closure, or why it failed |
| `locket:switch@1` | A host | `system` | A switch's stage, then its outcome: the system the host runs, or why it went back |
| `locket:position@1` | Subscriber, topic, shard | `delivery` | The offset handled |
| `locket:refused@1` | Subscriber, topic, offset | `delivery` | Why an event was rejected |

## Locket's components

| Component | Runs on | Answers | Asks | Granted |
|---|---|---|---|---|
| `log` | The store host | `locket:log` | `blob` | `state` |
| `delivery` | The store host | `wasi:cli/run` | `log`, `kernel` | |
| `status` | Every host | `locket:status` | `kernel`, `system` | |
| `system` | Every host | `locket:system`; publishes `locket:switch` | `proc` | `proc`: the switch's programs; `state` |
| `store` | Every host | `locket:store` | `proc`, `blob` | `proc`: `nix` |
| `converge` | Every host | Handles `locket:declaration`, `locket:run` | `store`, `system`; reads both topics | |
| `build` | Hosts it is placed on | `locket:build`; publishes `locket:run` | `store` | |
| `gateway` | The edge | `wasi:http/handler` | `wasi:http/handler` | `http`: listens on 80 and 443 |
| `sign-in` | Hosts it is placed on | `wasi:http/handler` | `mail` | `key` |
| `mail` | Hosts it is placed on | `locket:mail` | `wasi:http/client` | `http`: its provider's host; its token |

- `status` answers what its host runs now: the kernel's version, the declaration it applied, each
  component's state, and the system it runs and booted. `locket status` asks every host at once; a
  host that does not answer is silent.
- `gateway` turns a browser's session cookie into the request's statement, sets the cookie at the
  callback path of every name, and answers a `401` with a redirect to `sign-in`.
- `sign-in` mails a one-time code derived from its key, the address and the time, and on the code
  signs a statement of the address. It stores nothing; a person is their address.
- `mail` sends one message through its provider's HTTP API.

## Hosts

### Converge and switch

`converge` is level-triggered: on any event it handles, it reads the newest `Declaration` and the
`locket:run` of its host's system. Where the run names a closure that is not the system the host
runs, it asks `store` to install it and `system` to switch.

`store` holds nix's store through `nix daemon --stdio` under `proc`: it installs a closure from
blobs (`Install`), adds a store path's closure to blobs (`Add`), and builds a derivation,
reporting nix's own activity (`Build`).

`system` switches a NixOS host with a trial, in systemd's own units: it arms a timer that
activates the running system again, activates the new one with `switch-to-configuration test` in
a transient unit, and, handed the same switch again by the kernel the new system runs, stops the
timer, sets the profile and makes the system the boot default. A switch the timer undoes is an
outcome of `locket:switch`, and that system is not tried again. A system that boots another
kernel, initrd or command line, or changes a filesystem of the running one, is committed and
booted into; one is refused while `/pool` holds data no kept path holds. A Mac runs nix-darwin's
activation, with no trial.

### Builds

`deploy` asks a `build` of the platform to build each system and each component the locket states
that no `locket:run` holds built. `build` asks `store` to build, publishes the run's progress at
most every two seconds, adds each output's closure to blobs, and publishes the outcome. A
declaration with a host whose platform no `build` runs on is refused.

### How a machine comes to exist

A driver makes a machine from the base image, stamped with the host's credential. The image is the
kernel, the release's components and nothing of a locket: `packages.<system>.image`, one per Linux
platform, published per tag `image-<n>` and locked by locket's `flake.lock`. Its kernel holds no
declaration, takes its first as above, and `converge` brings the host to its system. A Mac is
brought in by `deploy` run on it.

- The opener places a host's secrets before its services start: `locket-kernel secrets`, run by
  `locket-secrets.service` into a ramfs at `/run/locket`.
- What a NixOS host keeps across boots of its tmpfs root is `state`, which the backup copies, and
  `cache`, which it does not; the module that owns a path states it (`locket.persistence`). A
  host's first switch restores its `state` from its backup where one exists, before its services
  start: a new, a replaced and a moved host are one path.
- A unit's logic is Rust or systemd's ordering. A unit that needs a script has one checked file:
  no inline shell, no retry loop, no swallowed error.
- A host's journal travels by `systemd-journal-upload` to the store host; `locket logs` reads it
  there.

## The locket's files

`declaration` is the one reader of a locket's files. It keeps five rules:

1. A locket's file states what a command needs to reach the locket without evaluating anything.
2. Everything else is a folder beside it, each entry one whole thing.
3. A fact lives with the thing it is about.
4. Every name is checked both ways: a name with no entry is refused, naming the file to write, and
   an entry nothing names is a note of `diff`.
5. Nothing is defaulted or guessed.

```
locket.toml                           a locket, which states its `name`
chain/<name>.toml                     a locket of a chain
locket.lock, chain/<name>.lock        the generated flake's lock
modules/<module>/<part>.nix           a part; `<part>/default.nix` beside its data
modules/<module>/<part>/secrets/      the part's own secrets, each sealed under the key
components/<name>/secrets/            a component's own secrets
users/<user>/                         one part; a host's `users` names it
accounts/                             the `accounts` provider's directory, read by it alone
```

| Table | Key | States |
|---|---|---|
| `[locket]` | `name` | The locket's name |
| | `nixpkgs`, `nix-darwin`, `state-version`, `relay` | The inputs, a state version per class of host, and the relay |
| `[hosts.<host>]` | `system` | Its platform |
| | `machine = { <kind> = { .. } }` | Where its driver makes it; absent for a machine that exists |
| | `modules`, `users` | The modules and users it takes |
| `[components.<name>]` | `source` | The flake that builds it; absent for one of locket's own |
| | `hosts` | The hosts it runs on |
| | `names` | The DNS names it answers |
| | `access` | Who reaches it at its names |
| | `memory` | Its instance's bound |
| | `config`, `grants` | Its settings, and its grants |

```toml
[components.log]
hosts = ["exeter"]

[components.gateway]
hosts = ["exeter"]

[components.research-calculator]
source = "github:example/research-calculator"
hosts  = ["exeter"]
names  = ["calc.example.org"]
access = ["alice@example.org", "@example.org"]
```

The store host is where `log` is placed, the edge where `gateway` is, a builder where `build` is.
`status`, `system`, `store` and `converge` run on every host and `delivery` beside `log`; a file
places none of them. A name derives its DNS record at the edge's address, its certificate and its
route; a port a grant listens on, its host's firewall rule.

A module's own configuration is in its host's system. What a host needs from outside the locket
is its requirements (`locket.requires`: names, records, buckets, and its firewall's ports), which
providers hold accounts to.

## Deploy

`deploy` and `diff` are one pipeline (`deploy::Deploy`), a module of `lib/deploy` a stage:

| Stage | Does |
|---|---|
| `evaluate` | Each host's system, each component's derivation and world, the requirements, and the notes of the files |
| `resolve` | The graph (`graph::resolve`): every import bound to one answer, each type's hash equal at both ends, each grant an import its world has |
| `observe` | The newest `Declaration` and each host's `status` |
| `machines`, `provide` | Each driver's and each provider's plan, and their changes |
| `plan` | Pure: a line per host and per component against the newest `Declaration`, and the refusals |
| `build` | The components the locket states that are not built; their hashes |
| `publish` | The `Declaration`, conditional on the one planned against; the systems to build; each blob served until the store host holds it |
| `follow` | Each host until it runs its system and its components, fails, or `deploy::QUIET` passes with no progress |
| `render` | The plan, the live table and the summary |

The lock leads. `update` alone writes it; every other command evaluates against it as it is. The
kernel, the components and the modules of a deployment are the locked release of the input
`locket`, and `locket` refuses a lock of another release than its own, naming both.

`deploy` asks once on the terminal when something changes, naming the hosts it reboots and the
machines it deletes; `--yes` consents to the plan as printed. A command touches only its subject.

## Commands

`deploy`, `diff`, `status`, `cost`, `ssh`, `new`, `seal`, `key`, `update` and `logs`, with
`-C <DIR>` the one global option. `diff`, `status`, `cost`, `ssh` and `logs` write nothing. `new`
has `component`, which writes a world, a handler and a test that runs the built component.
`locket ssh` is the one way into a host, and stands when its components do not.

## Testing

| Level | Runs | With |
|---|---|---|
| A component's logic | Plain functions on the build machine's target | `locket::test`, which answers its asks |
| A locket | Hosts in one process, each a kernel running the built components | `kernel::test::Locket`: a wire in memory that drops, delays and partitions; tokio's paused clock; programs a test states; a directory per host |
| An image | A throwaway guest booted from it | The hypervisor |

- Tests are in-process Rust. Design them so the suite runs in seconds; test behaviour that will
  stay. No VM suites.
- A test states one rule of the interface it exercises; its name is that rule as a clause.
- An error is asserted by its type or variant, never by its text. Contract text is an
  `expect![[...]]` inline snapshot.
- A locket's test names its seed; a failure schedule is a function of it.

## Invariants

| Invariant | Held by |
|---|---|
| A component reaches only what its world imports | wasmtime's linker; the kernel's check of a loaded component against its world |
| A route outside the graph does not exist | `kernel`'s admission tests; `graph::Admission` |
| Both ends of a route share a type | The schema hash each type's test pins; `resolve` |
| A topic has one publisher | `graph::resolve` |
| Decisions are pure | `lib/graph/clippy.toml` refuses `now()` |
| Illegal states do not compile | `*/tests/ui`, held by `trybuild` |
| Failures are records | `locket:run` and `locket:switch` outcomes; `locket:refused` |
| Derived, not stored | The graph; a store host's held blobs, exactly what the log names |

Stored on purpose: the `Declaration` a kernel applied, a switch's trial, and a store's log.

## Where the next thing goes

| The next | Goes in |
|---|---|
| Thing locket does | A component: `components/<name>` with its world, its requests in `locket::<name>` |
| Request or topic | A type in the crate both ends share, with its name, its schema test, and a line in each world |
| Thing a component reaches on its machine | A WASI import and its grant; a program under `proc` where WASI has none |
| Place a host runs | A `provider::Driver` in `providers/` |
| Provider of an account | A module of `providers/accounts` |
| Thing a host is | A part of a module, in the declaration repository |
| Command | Its arguments in `bin/locket`, its work in the crate it is about |

## Working here

### Build and test

```sh
nix/cg check -p <crate>     # while writing
nix/cg test -p <crate>

# The gate, before every merge, on an aarch64-linux host.
nix build .#checks.aarch64-linux.{treefmt,clippy,tests}
```

- Tools load through direnv. Cargo runs through `nix/cg`: one run at a time on the machine, and a
  build directory per worktree.
- Components build for `wasm32-wasip3`; the development shell and the checks hand the built
  components to the tests that load them.
- A step lands when it compiles, its tests pass and the gate is green; the next starts from it.

### Rules

- Never run a locally built `locket deploy` in `~/code/infrastructure`; measure in a scratch
  clone.
- Never read or print a key, token or `*.secret` file.
- A credential a host, a component or a user needs is a sealed file of the declaration that the
  host's key opens, or a derived one. Nothing reads a secret out for a caller.
- A provider account changes only through its files under `accounts/` and `deploy`. An account's
  token under `accounts/` is never placed on a host.
- A command or flag is added only when a declared file and `deploy` cannot do the thing.

## Conventions

| Subject | Convention |
|---|---|
| Writing | Rust RFC and std rustdoc idioms. Comments state what the code does: concise, technical, affirmative; never history or alternatives |
| Types | Parse, don't validate. Standard traits (`FromStr`, `Display`, `From`, `TryFrom`) over bespoke methods |
| Formats | TOML for configuration, postcard on the wire and at rest, JSON where nix speaks it, WIT for worlds |
| Versions | The release version is the workspace's `version`. A request's or topic's major is in its name |
| Commits | Conventional commits; a breaking change carries `!`. No attribution trailers |

### Errors

- A library returns its crate's `thiserror` enum. A variant exists where a caller acts
  differently, states one condition in one sentence, and carries the specific cause as fields and
  `#[source]`, never as an error's text.
- A message is lowercase with no trailing punctuation, the thing in backticks, and this layer's
  failure only.
- A component answers `Refusal`: `retry` for what may succeed later, `reject` for what will not.
- `anyhow` in `bin/locket` and `lib/deploy` only. An expected condition is a plan line or a
  warning, never `error:`. A timeout or a lost observation is unknown, not failed.
- Panics are `expect("<the invariant>")`, never on input.

| Exit code | Meaning |
|---|---|
| 0 | Converged |
| 1 | Failed |
| 2 | Usage |
| 75 | Unfinished: transient, or hosts pending |
| 130 | Interrupted |

## Stability

A host upgrades through the log: the kernel of release N-1 applies release N's `Declaration` and
runs its `converge`, `store` and `system` to switch to N. So the plug, the wire and the
`Declaration`'s encoding change over two releases: N reads both forms and writes the old, N+1
the new. A request or topic that changes takes a new major beside the old.

## Release

1. The gate: the package, clippy, every test with the compile-fail tests and doctests, and the
   module evaluations, in the sandbox.
2. Bump the workspace's `version`, commit `chore: release <version>`, tag `v<version>`, push both.
3. In the declaration repository: install the release's `locket`, `locket update`, `locket diff`,
   `locket deploy`, and commit the lock.

A base image is released per tag `image-<n>` and locked by pointing the input `image-<system>` at
it.

## Later

| Area | Later |
|---|---|
| Log | A second store host, by Raft; compaction; a transparency log |
| Components | A foreign component's `wasi:keyvalue` and `wasi:blobstore`, answered from a topic and the blob store; a component of every host stated by a locket |
| Operator | Providers and the deploy pipeline as components the command hosts |
| Web | A blob served straight from the store |
| Chain | Deploying every locket of a chain in one command |
