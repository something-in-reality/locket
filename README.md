# locket

Locket makes a set of machines one computer.

A person states the whole system in one directory: its machines, what each is, and what runs on
them. One key signs that statement. Every machine runs the same small program, which runs exactly
what the newest signed statement says and nothing else. What happened is in one ordered log, and
all state is a fold of it.

- A **locket** is that computer: its hosts, everything that runs on them, and the one key every
  other key derives from.
- A **host** is a machine. Each runs one native program, the **kernel** (`locketd`).
- A **declaration** is the whole locket as stated, signed by its key. A host runs what the
  newest declaration states.
- A **component** is a thing the kernel runs: a stateless function behind typed interfaces. Its
  **world** is the interfaces it imports and exports, and is its whole authority. Most are
  WebAssembly; a few are native code linked into the kernel, and no caller can tell.
- An **interface** is typed WIT in WASI 0.3's idiom. A **request** is one call of one of its
  functions, from the component that imports it to the component that exports it, on one host
  or across two.
- A **grant** scopes an import: the directories, ports, hosts, programs, topics and audiences it
  may name. An import with no grant reaches nothing.
- The **log** is one ordered record of events, replicated among the hosts of the role `log`. An
  **event** is a typed value on a **topic**.
- An **object** is content with a name, kept by the hosts of the role `object`, on disk or in a
  **bucket**, while an event names it.
- A **module** is nix configuration that says what a host is. Nix builds a host's system; the
  **builder** of a platform builds for its hosts, and each host fetches from it.
- An **app** is a component a person writes against WASI, placed on hosts and given
  **hostnames**, which the **edge** serves over HTTPS.
- A **provider** is a component for one vendor **account**: it plans, then applies, and changes
  only what it owns.
- A **controller** is a component that watches the log and reconciles toward it.
- A **principal** is who makes a request: a component on a host, the **operator**, who holds the
  key and runs the `locket` command, or nobody.

The design is `CLAUDE.md`. The interfaces are the WIT under `locket/wit`. What is signed, logged
or sent is the crate `schema`, and a component is written against the crate `locket`; their
rustdoc is the reference.

| Path | Holds |
|---|---|
| `identity/` | The key and what derives from it |
| `schema/` | What is signed, logged or sent |
| `locket/` | What a component is written against, and the WIT |
| `net/` | Hosts joined: an iroh endpoint, a message with its streams |
| `log/`, `object/`, `ssh/` | The native components |
| `kernel/` | The one native program: components run, requests delivered, the native components joined |
| `manifest/` | The locket's files as types, and the declaration they state |
| `provider/`, `nix-store/` | What the provider components share; what the nix components share |
| `components/` | The WebAssembly components |
| `bin/locket/` | The `locket` command |
| `examples/` | A verification tool written as two components |
| `tests/` | A whole locket in one process |
| `nix/` | The package, the image, the modules and the checks |
