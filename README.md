# locket

Locket runs a set of machines as one system.

You describe all of it in one directory: the machines, the role of each, and what runs on them.
You sign that description with one key. Every machine runs the same program, `locketd`, which
runs exactly what the newest signed description specifies.

## Concepts

**The declaration.** The *declaration* lists every *host* (a machine) and everything that runs
on it, as one signed value. `locket` derives it from the directory's files on each deploy.

**Components.** Everything that runs is a *component*: a stateless function behind typed
interfaces. The interfaces it imports and exports are its *world*, and it can reach nothing
outside its world. A *grant* limits an import to specific directories, ports, hosts or topics.
Components are WebAssembly, written against WASI 0.3; an *app* is a component you write.

**Requests.** A *request* is a call to one function of an interface. The *kernel*, the program
on each host, delivers it from the component that imports the interface to the component that
exports it, on the same host or another, and identifies the caller.

**The database.** Everything that happens is recorded as an *event* in one ordered *database*,
replicated across the hosts with the role `database` and copied to those with the role `replica`.
An event may carry a *body* of any size, kept in the locket's bucket or on those hosts' disks. All
state is derived from the database.

**The key.** You keep one secret. Every host key, every component key and every sealed file is
derived from it.

## What it does

- Nix builds each host's system from your *modules*. The host with the role `builder` builds for
  its platform, and the other hosts of that platform fetch from it.
- Each host switches to its new system, and reverts automatically if the switch is not
  confirmed.
- The host with the role `edge` serves your apps' *hostnames* over HTTPS, and obtains their
  certificates.
- A *provider* manages one vendor *account* to match your files. It shows a plan, applies it
  when you approve, and changes only resources it created.
- You, the *operator*, run everything through one command, `locket`.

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
| `crates/database/`, `crates/shell/` | The components that run as native code in the kernel |
| `crates/locket/`, `crates/schema/`, `crates/identity/` | The component API; the shared types; the key |
| `crates/manifest/` | The locket's files as types, and the declaration derived from them |
| `crates/net/` | Connections between hosts |
| `crates/infrastructure/`, `crates/system/` | Code shared by the infrastructure components; code shared by the system components |
| `components/` | The WebAssembly components, by area: `system/`, `infrastructure/` |
| `examples/` | Example apps: a site, an API, and a verification tool split into two components |
| `tests/` | A complete locket in one process |
| `nix/` | The package, the image, the NixOS modules and the options of `locket.nix` |
