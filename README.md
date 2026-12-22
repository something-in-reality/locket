# locket

Locket runs a set of machines as one system.

You describe all of it in one directory: the machines, and what runs on them.
You deploy it from any of your machines, which signs it. Every machine runs the same program,
`locketd`, which runs exactly what the newest signed description specifies.

## Concepts

**The declaration.** The *declaration* lists every *host* (a machine) and everything that runs
on it, as one signed value. `locket` derives it from the directory's files on each deploy.

**Components.** Everything that runs is a *component*: a stateless function behind typed
interfaces. The interfaces it imports and exports are its *world*, and it can reach nothing
outside its world. Each import is answered by the one component that exports the interface.
Components are WebAssembly, written against WASI 0.3; an *app* is a component you write.

**Requests.** A *request* is a call to one function of an interface. The *kernel*, the program
on each host, delivers it from the component that imports the interface to the component that
exports it, on the same host or another, and identifies the caller.

**The database.** Everything that happens is recorded as an *event* in one ordered *database*, on
one host, the one your files name. An event may have a *file* of any size, kept on that host's disk
too. All state is derived from the database, and that host's backup is its second copy.

**The key.** You keep one secret. Every host key, every component key and every sealed file is
derived from it.

## What it does

- Nix builds each host's system from your *modules*. One host, the *builder*, builds for its
  platform, and the other hosts of that platform fetch from it. A host of another platform builds
  its own.
- Each host switches to its new system, and reverts automatically if the switch is not
  confirmed.
- One host, the *edge*, faces the internet: it serves your apps' *hostnames* over HTTPS, and
  obtains their certificates.
- A *maker* keeps what is at a vendor as your files say, and changes only what it made itself.

## The command

| | |
|---|---|
| `locket diff` | What this change would do: your locket runs it in a simulation |
| `locket deploy` | Shows it, asks, and signs it. Your machines do the rest |
| `locket log [host]` | Everything that happened, and why |
| `locket run <host>` | A shell. With a program after it, that program |
| `locket seal <path>` | Encrypts a secret for your machines |
| `locket key` | Prints, restores or uses your key |
| `locket new app <name>` | A new app's own repository, ready to build |

It runs on any of your machines, as you. Only a new machine needs your key.

## Layout

The design is in `CLAUDE.md`. The interfaces are the WIT files under `crates/locket/wit`. The
reference documentation is `nix build .#options` (the options of `locket.nix` and of a host's
modules) and the rustdoc of `schema` (what is signed, logged or sent) and `locket` (the API a
component is written against).

| Path | Contents |
|---|---|
| `bin/locket/` | The `locket` command |
| `bin/locketd/` | `locketd`, the program each host runs |
| `crates/kernel/` | The kernel that `locketd` runs |
| `crates/database/`, `crates/unsafe/` | The components that run as native code in the kernel |
| `crates/locket/`, `crates/schema/`, `crates/identity/` | The component API; the shared types; the key |
| `crates/manifest/` | The locket's files as types, and the declaration derived from them |
| `crates/net/` | Connections between hosts |
| `crates/infrastructure/`, `crates/system/` | Code shared by the infrastructure components; code shared by the system components |
| `components/` | The WebAssembly components, by area: `system/`, `infrastructure/` |
| `tests/` | A complete locket in one process |
| `nix/` | The package, the image, the NixOS modules and the options of `locket.nix` |
