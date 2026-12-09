# locket

Locket makes a set of machines one computer.

- A **locket** is that computer: its machines, everything that runs on them, and the one key
  every other key derives from.
- A **declaration** is the whole locket as stated, signed by its key. Every machine runs
  exactly what the newest declaration states.
- A **host** is a machine. Each runs one native program, the **kernel**.
- A **component** is a thing the kernel runs: a stateless function behind typed interfaces.
  Its **world** is the interfaces it imports and exports, and is its whole authority.
- An **interface** is typed WIT in WASI 0.3's idiom. A **request** is one call of one of its
  functions, from the component that imports it to the component that exports it.
- A **grant** scopes an import: the directories, ports, hosts, programs and topics it may name.
- The **log** is one ordered record of events, kept by a majority of the store hosts. An
  **event** is a typed value on a **topic**; all state is a fold of the log.
- A **blob** is content named by its BLAKE3 hash, kept while an event names it.
- A **controller** is a component that watches the log and reconciles toward it. A
  **provider** is a component for one vendor account: it plans, then applies, and touches only
  what it made.
- A **principal** is who makes a request: a component on a host, the operator, or nobody.

The design is `CLAUDE.md`. The interfaces are the WIT under `locket/wit`. What is signed, logged
or sent is the crate `schema`, and a component is written against the crate `locket`; their
rustdoc is the reference.

| Path | Holds |
|---|---|
| `schema/` | What is signed, logged or sent |
| `locket/` | What a component is written against, and the WIT |
| `kernel/` | The one native program: `net/`, `runtime/` and the native components joined |
| `net/` | Hosts joined: an iroh endpoint, a message with its streams |
| `runtime/` | Components run, and requests delivered between them |
| `log/`, `blob/`, `ssh/` | The native components |
| `components/` | The WebAssembly components |
| `bin/locket/` | The `locket` command |
| `manifest/`, `identity/` | `locket.toml` as types; the key and what derives from it |
| `examples/` | A verification tool written as two components |
| `tests/` | A whole locket in one process |
| `nix/` | The packages, the image and the modules |
