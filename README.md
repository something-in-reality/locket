# locket

Locket makes a set of machines one computer.

You describe the whole of it in one directory: which machines there are, what each one is, and
what runs on them. You sign that description with one key. Every machine runs the same program,
`locketd`, which runs what the newest signed description says and nothing else.

## What it is made of

**One statement.** The *declaration* is every *host* (a machine) and everything that runs on
it, as one signed value. It is derived from the directory's files each time you deploy.

**One kind of thing.** Everything that runs is a *component*: a stateless function behind typed
interfaces. The interfaces it imports and exports are its *world*, and its world is all it can
reach. A *grant* narrows an import to the directories, ports, hosts or topics it may name.
Components are WebAssembly, written against WASI 0.3; an *app* is one you write.

**One way to reach anything.** A *request* is one call of one function of an interface. The
program on each host, the *kernel*, delivers it from the component that imports the interface to
the one that exports it, on the same host or another, and names who is asking.

**One record.** What happened is an *event* in one ordered *log*, replicated among the hosts you
give the role `log`. All state is derived from it. Content too large for an event is an *object*,
kept on disk or in a bucket by the hosts with the role `object`.

**One key.** You hold one secret. Every host's key, every component's key and every sealed file
derives from it.

## What it does with that

- Nix builds each host's system from your *modules*; the host with the role `builder` builds for
  its platform, and the others fetch from it.
- Each host switches to its system and reverts by itself if the switch is not confirmed.
- The host with the role `edge` serves your apps' *hostnames* over HTTPS, with certificates it
  obtains itself.
- A *provider* keeps one vendor *account* as your files state it: it shows a plan, applies it on
  your consent, and changes only what it made.
- You, the *operator*, drive it with one command, `locket`.

## Where things are

The design is `CLAUDE.md`. The interfaces are the WIT under `crates/locket/wit`. The rustdoc of
`schema` (what is signed, logged or sent) and `locket` (what a component is written against) is
the reference.

| Path | Holds |
|---|---|
| `bin/locket/` | The `locket` command |
| `bin/locketd/` | `locketd`, the program a host runs |
| `crates/kernel/` | The kernel `locketd` runs |
| `crates/log/`, `crates/object/`, `crates/ssh/` | The components that are native code inside it |
| `crates/locket/`, `crates/schema/`, `crates/identity/` | The interfaces; the shared types; the key |
| `crates/manifest/` | Your files as types, and the declaration they state |
| `crates/net/` | Hosts joined to each other |
| `crates/provider/`, `crates/nix-store/` | What the provider components share; what the nix components share |
| `components/` | The WebAssembly components |
| `examples/` | Apps: a site, an API, and a verification tool written as two components |
| `tests/` | A whole locket in one process |
| `nix/` | The package, the image, the modules |
