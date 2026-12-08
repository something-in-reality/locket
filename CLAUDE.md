# locket

Locket makes a set of machines one system. One declaration states every machine and everything
that runs. Every machine runs the same small kernel. Everything the system does is a component: a
stateless function behind an interface, reaching only what its world names. The kernel connects
components by the routes the declaration derives. What happened is in one log.

The contract is the crate `locket`; its rustdoc is the reference, and this file is the map.

## Rules of the design

1. Everything is a component. A component is its world: what it imports and what it exports.
2. A component is stateless. State is an event in the log or a blob. `log` and `blob` alone own
   files.
3. A component is self-contained. A behaviour that needs two components is audited.
4. A boundary is real when what is behind it can be swapped: `log` for Kafka, `blob` for an
   object store, `nixos` for `nix-darwin`, one DNS vendor for another.
5. An implementation is WebAssembly, or native code linked into the kernel. No caller can tell.
   WebAssembly is the default; native is chosen on a measurement. `proc` is native.
6. Standard names and standard interfaces. Nothing is coined.

## Vocabulary

Use these words and no others for these things.

| Word | Meaning |
|---|---|
| host | A machine |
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
| consumer group | The replicas of one consumer, which share a topic's events |
| blob | Content named by its BLAKE3 hash, with a size and media type |
| principal | Who makes a request |
| token | A principal's signed proof of who it is (PASETO) |
| controller | A component that watches state and reconciles toward it |
| provider, resource | A component for one vendor account; a thing it manages |
| declaration | The whole system as stated |

## The tree

| Path | Holds |
|---|---|
| `locket/` | The contract: `Principal`, `Error`, `Request`, `Event`, `Client`, the WIT, and a module of types for each of locket's own packages |
| `macros/` | `component!`: a crate's `world.wit` as Rust |
| `world/` | A `world.wit` parsed into its lines |
| `manifest/` | `locket.toml` as types |
| `provider/` | What the provider components share: the plan's diff, JSON over `wasi:http`, the image |
| `nix-store/` | The nix daemon's protocol over any byte stream, NARs and closures |
| `kernel/` | The kernel as a library: wasmtime, WASI under grants, the wire, admission, `proc`, and the test locket behind `test-utils` |
| `identity/` | The root key and what derives from it: seeds, sealing, tokens |
| `components/<name>/` | One component: `world.wit`, `src/lib.rs` |
| `bin/locket/` | The `locket` command: an operator's kernel, and with `locket kernel` a host's |
| `tests/` | A whole locket in one process |
| `nix/` | The dev shell, the packages, the image, the modules, and the build scripts |
| `proofs/` | The 32 tests that proved the mechanisms on wasmtime 51: code to copy from, removed once ported |

`/home/dyl/code/locket` is the previous design's tree. Read it for implementation to copy
(the nix daemon's protocol, vendor APIs, ACME, the image, the modules); take no interface and no
structure from it.

## The kernel

One operation: deliver a request from a principal to a named export, where a route allows it.

- It applies the newest declaration: fetches each component of its host by hash from `blob`,
  links its routes and grants, runs it, and stops what the declaration drops. It reads the
  declaration as a host principal, as any reader does, and keeps the newest and the components
  it loaded in a cache directory, so a host starts without the log.
- It verifies tokens and names every principal.
- Admission is `Declaration::admits`, and nothing else.
- It handles `locket:kernel`: its status, and a first declaration from an operator.
- It knows nothing of topics, blobs or nix. `wasi:http` it routes by name, verifying the
  person's token and the component's `access`.
- A component runs as one long-lived instance per host, serving requests concurrently, with its
  memory bounded. One that exports `wasi:cli/run` is run once loaded. A trapped instance is
  restarted with backoff, and its requests in flight get `Error::Retry`.
- The wire between kernels is irpc over iroh and carries two things: a request (principal,
  target, package, interface, bytes) and a `wasi:http` request with its bodies.
- WIT is the boundary between a component and its kernel. irpc is the boundary between two
  kernels. Neither appears in the other.

## The components

| Component | Runs on | Handles | Does |
|---|---|---|---|
| `log` | One host | `locket:log` | Keeps the ordered record of events |
| `blob` | Beside `log` | `locket:blob`, `locket:pin` | Keeps content by hash |
| `nix` | Builders | | Realises the derivations the declaration states |
| `nixos`, `nix-darwin` | Every host | | Switches the host to its declared system |
| `reverse-proxy` | The edge | | TLS, certificates, routing by name |
| `authentication` | Placed | `wasi:http` | Proves a person holds an address; issues their token |
| `resend` | Placed | `locket:mail` | Sends a message |
| `cloudflare` | The operator | `locket:dns`, `locket:bucket` | Publishes names; makes buckets |
| `google-cloud` | The operator | `locket:machine`, `locket:bucket` | Makes machines and buckets |
| `hypervisor` | The operator's Mac | `locket:machine` | Makes and deletes guests |
| `deploy` | The operator | `locket:deploy` | Evaluates the files and publishes the declaration |

- A controller watches a topic and reconciles toward the newest state: `nix`, `nixos`,
  `nix-darwin`, `reverse-proxy` and the kernel. It imports `reader`. No controller asks another.
- A consumer must see every event, once across its replicas. It imports `consumer`.
- A provider's resource packages may have several handlers, so no world imports their `client`:
  the `locket` command sends to each provider by name, between `deploy`'s three requests.
- The `locket` command is a kernel. It runs `deploy`, the providers and a `blob` of its own,
  renders their results, and holds the key.

## Machines

- The image is NixOS, the kernel and a credential, and holds no component. A first host is
  handed its declaration by an operator and fetches its components from that operator's `blob`.
- A module says what a machine is and stays nix. Ordinary software a module installs is reached
  through `proc`, a socket grant, or pass-through by name.

## Writing code

- Design first: a crate's public items and its module layout are settled before its bodies.
- Deep modules behind small interfaces. One path: find the model that dissolves an edge case
  rather than handling it. Derive rather than store.
- Use the ecosystem's current, idiomatic crate as its maintainers intend. Do not hand-roll what
  exists.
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
  crosses a component. No shell suites, no virtual machines.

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
