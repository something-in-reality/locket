# locket

Locket is one way to use all of your computers.

You describe them in one directory of files: your machines, your accounts, and the apps you run on them.
`locket deploy` makes it so, and `locket run <host>` puts you on any of them.

**A caller calls a component, and what happens is an event.** A shell, a deploy, a build, a saved note and a
failed service all work this way.

## Concepts

| | |
|---|---|
| **Declaration** | What should be: your files as one document, signed by the machine you deployed from |
| **Host** | A machine. Each runs the same program, `locketd`, which runs what the newest declaration says |
| **Component** | A program, placed on hosts. Its WIT world says what it calls and what it offers, and it can reach nothing else. An *app* is a component that you write |
| **User** | A person on a host. You are the same user on each host that lists you |
| **Event** | Something that happened, in one ordered log. All state is derived from it, and the backup of the host that keeps it is the second copy |

Components are WebAssembly, written against WASI 0.3. One of them is a door to everything else: `unsafe`
runs any program on its host, so what can do anything to a machine says so in its world.

You keep one secret, the locket's key. Every other one is derived from it by name, or sealed to the machines
that need it.

## What it does

- Nix builds each host's system from your modules, on the host that you name the builder. The others copy it.
- A host keeps a new system once another host answers it. Otherwise it goes back to the one before.
- What you have at Cloudflare, GitHub and Google Cloud, and guests on a Mac, follow your files too. Locket
  changes only what it made itself.
- One host faces the internet. It serves your apps' hostnames over HTTPS, and orders their certificates.

## The command

| | |
|---|---|
| `locket diff` | What a deploy would do: each host is asked what it would change |
| `locket deploy` | Shows that, asks, and hands it over. Your hosts do the rest |
| `locket log [host]` | What happened, and why |
| `locket run <host>` | A shell on a host. With a program after it, that program |
| `locket seal <path>` | Seals a secret for the hosts that read it |
| `locket read <path>` | Prints a sealed secret, as for `TOKEN=$(locket read <path>) <program>` |
| `locket key` | Prints or restores the locket's key |
| `locket new [name]` | A new locket in this directory |
| `locket new app <name>` | A new app in a repository of its own |

It runs on any of your hosts, as you. Only `key`, `new` and a new machine need the locket's key.

## Beginning

In an empty directory:

```console
$ nix run github:something-in-reality/locket -- new home
```

This writes a flake, `locket.nix` and a first module, and creates the key. Keep a copy of the key somewhere else:
nothing can replace it. `locket.nix` shows how to add a host. A whole locket, with every word you can write, is
`nix/checks/locket.nix`, and `nix build github:something-in-reality/locket#options` is the reference.

## The tree

[`CLAUDE.md`](CLAUDE.md) is the design, short enough to read whole.

| Path | Contents |
|---|---|
| `bin/` | `locket`, the command; `locketd`, which each host runs; `launcher`, which starts it on a Mac |
| `core/identity`, `core/schema` | The key; everything that is signed, stored or sent |
| `core/locket` | What a component is written against, and the WIT of every interface |
| `core/net`, `core/kernel` | Connections between hosts; delivery of calls, and the sandbox |
| `core/database`, `core/unsafe` | The two native components |
| `core/manifest` | From files to a declaration |
| `core/maker` | The loop of everything that makes something |
| `system/` | The makers of builds and of each host's system |
| `crates/infrastructure`, `components/infrastructure` | The makers of accounts and machines, and what they share |
| `components/edge` | What faces the internet |
| `tests/simulation` | The locket in one process, with a stand-in for each system outside it |
| `tests/whole` | An owner's days with a locket, in an order drawn from a seed |
| `nix/` | The package, the images, the modules, and the options of the files |
