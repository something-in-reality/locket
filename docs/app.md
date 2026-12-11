# Writing an app

An *app* is a component you write: a WebAssembly component for wasm32-wasip3, in a repository of
its own, which a locket's `locket.toml` places on its hosts. `locket new app NAME` writes one.

## The repository

| Path | Holds |
|---|---|
| `world.wit` | The app's world: one WIT package and one world |
| `component.toml` | What it requires: memory, settings, grants, topics |
| `Cargo.toml`, `Cargo.lock`, `src/lib.rs` | The crate, a `cdylib` |
| `deps/` | The WIT of WASI's and locket's packages the world uses |
| `flake.nix` | `packages.<platform>.default`, `component.wasm`; `devShells.<platform>.default`, cargo for wasm32-wasip3 |

The crate depends on `locket` from locket's repository; its first build writes `Cargo.lock`.

## The world

The world is the app's whole authority: it reaches what it imports and nothing else, and is asked
for what it exports. WASI's interfaces are 0.3.2's; `locket:blobstore` is WASI's draft in 0.3's
idiom, and `locket:log` is locket's own, written as WASI's are.

| An import | Reaches |
|---|---|
| `wasi:clocks`, `wasi:random`, `wasi:cli` | The kernel, with no grant |
| `wasi:config/store` | The app's settings |
| `wasi:http/client` | The hosts its grant names |
| `wasi:sockets`, `wasi:filesystem` | The ports, addresses and directories its grant names |
| `locket:identity` | Tokens for the audiences its grant names |
| `locket:log` | The topics its grant names, each to read or to write |
| `locket:blobstore` | The containers its grant names |
| Another interface | The component that exports it |

| An export | Is |
|---|---|
| `wasi:http/handler` | Asked each request for the app's hostnames |
| `wasi:cli/run` | Run once the app is loaded |
| Another interface | Asked each request another component makes of it |

Between two components an interface passes values and `stream<u8>`, no `resource`, and each
function returns `result<_, error>`, `error` being `retry(string)` or `reject(string)`.

## `component.toml`

```toml
memory = "64 MiB"                       # the most memory an instance holds

[settings]                              # values, each a string, read through wasi:config
greeting = "hello"

[grants]
topics = { "app:visits@1" = "write" }            # or "read"; "write" also reads
containers = { "app:uploads@1" = "write" }        # or "read"
http = ["api.example.org"]
sockets = { listen = [8080], loopback = ["port"], connect = ["127.0.0.1:5432"] }
filesystem = { "/var/lib/app" = "read" }
state = true                            # a directory of its own at /state, which the host keeps
keys = ["signing"]                      # a P-256 key it holds itself, as the setting of its name
audiences = ["https://example.org"]

[topics."app:visits@1"]                 # a topic it produces
retention = "30 days"                   # a period, or "forever"; or `compact = true`
```

A *grant* names what an import reaches; an import with no grant reaches nothing. A port is a
number or a setting that holds one. With no `component.toml`, an app requires 64 MiB alone.

## State

A *topic* is a sequence of events on the log, named with its major version, `app:visits@1`; a
changed shape is a new name. Each event has a key, and a key's newest event is its value.
`locket::Topic<E>` reads and writes a topic of one event type `E`, which implements
`schema::Event` (its `TOPIC`, its `Key`, and `key()`) and is stored as its postcard: `set`,
`delete`, `get`, and `set_when`, which appends only while its `When` holds of the key's newest
event, and otherwise returns the conflict, which names that event's offset. A topic whose events
have no key is written with `publish` and read with `newest`.

`Topic::subscribe` returns a `Subscription`: the topic as it stands, then as it changes, with a
bookmark after each batch. `changed` folds it into a `schema::log::Table`, the newest event of
each key, up to the next bookmark; `reach` folds until the table holds the offset an append
returned. An app's state is that fold: a component that acts on events subscribes from
`wasi:cli/run` and keeps the table for as long as its instance runs, and its handlers read the
table (`examples/site`).

A *container* is a topic of objects: content too large for an event, by name.
`locket::Container` writes an object whole through a `Writer` and reads it through a `Reader`,
each a stream of chunks.

`locket::setting` reads a setting, parsed. `locket::retry` runs a round of work again after each
`Error::Retry`, with backoff. Every handle of the crate is `Send`, so a handler of a router such
as axum's holds it across an `await`; `examples/api` is a `wasi:http/handler` that is an axum
`Router`.

## Testing

The bindings compile on every target and reach a host only on WebAssembly: an app's logic is
plain functions of values, unit-tested natively with `cargo test`.

## Placing it

```toml
[apps.NAME]
source = "github:alice/NAME"            # a flake reference: its branch, unless it pins a revision
hosts = ["cloud"]                       # one instance on each
hostnames = ["example.org"]             # served by the edge to its wasi:http/handler
```

A deploy locks the flake to its revision and reads its `world.wit` and `component.toml`; a
builder builds `component.wasm`, and each host fetches and runs it. A hostname is served once.

## Limits

- The log is one Raft group for every topic. An append is synced on a majority of the `log` hosts
  before it is acknowledged; a read is confirmed by the leader, a round trip from other hosts.
- A topic has one read, a subscription of the whole topic or of one key, from `all`, every event
  it holds, or `newest`, each key's newest event, then each change less any that a newer of its
  key in the same batch replaces. Anything else is a fold the app keeps in memory, read again each
  time its instance starts.
- An append is conditional on a key's newest offset alone, with no other comparison.
- A value is at most 1 MiB and held in memory whole; a larger one is an object. An object that no
  key's newest event of a granted container names is deleted after a day.
- An app runs one instance per host, on one core, within its `memory`; a request that computes
  long delays every other. A trap ends the instance: each request in flight is answered `retry`,
  and the instance restarts after a second, doubling to a minute.
- A request from the edge goes to the edge's own instance, else to the app's first host of the
  edge's platform, else to its first host. Requests are not balanced among instances.
