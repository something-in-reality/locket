# locket

Locket is the one way its owner uses their computers. Files say which machines, accounts and apps there are.
Locket makes that so, and one command gets a person into any of them.

**A caller calls a component, and what happens is an event.** A shell, a deploy, a build, a saved note and a
failed service all work this way. Nothing has an entrance, a key or a log of its own.

This file is the design. The interfaces are the WIT under `core/locket/wit`; what is signed, stored or sent is
in `core/schema`; components are written against `core/locket`. Their rustdoc and `nix build .#options` are
the reference. Read this file whole before changing anything: it is short so that you can.

| Word | Meaning |
|---|---|
| **Declaration** | What should be: one document, signed by the host that somebody deployed from |
| **Host** | A machine |
| **Component** | A program, placed on hosts. Its WIT world says what it calls and what it offers. An *app* is one that a person writes |
| **User** | A person on a host, `user@laptop` |
| **Event** | Something that happened, in one ordered log |

## The rules

1. **Permissions are the standard component model.** A component can call what its world imports. The one
   component that exports the interface answers, and nothing else is written down.
2. **A caller is `name@host`.** The endpoint's key proves the host, and the host says which of its components or
   users is asking.
3. **A user is the same user everywhere**, on each host that lists them, and nobody anywhere else. Root is `sudo`
   there. Any host with a user can deploy. Locket's own key makes new hosts, and recovers one.
4. **State is a fold of events**, in one database on one host. The hourly backup of that host is the second copy.
5. **Facts go through the database, bytes move by a call.** A build stays on the builder, and hosts copy it.
6. **Everything that makes something works one way**: find what exists, plan with a pure function, make the plan.
   Doing it twice changes nothing the second time.
7. **A diff is a plan.** The hosts' own code makes it, from what they find now, and makes nothing.
8. **Native code has one door, `unsafe`.** What can do anything to a host imports it, so its world says so.
9. **Every secret is derived by name** from one key, or sealed if somebody else issued it. A host generates none.
10. **Delegate.** Nix builds and switches, the operating system logs people in, the hypervisor runs guests,
    standard protocols carry the rest. Locket owns what no existing tool does.

One rule of method: **one way to do each thing.** Where two mechanisms do one job, delete one. Where a case needs a
branch of its own, the model is wrong. Derive state instead of storing it.

## What each part guarantees

| Part | Guarantee |
|---|---|
| `identity` | The same key and name always derive the same secret |
| `schema` | Changing the shape of anything stored or sent changes its hash, which a test pins |
| `manifest` | What `SPECIFICATION.md` says of the files |
| `net` | A message comes from the host whose key it carries, whole or not at all |
| `kernel` | A component runs in a sandbox, and calls only what its world imports |
| `database` | One total order; an acknowledged event survives a power cut; a copy taken while it runs opens |
| `unsafe` | A program runs once, and its output and exit code come back whole; a login is exactly the user's own |
| `builder` | A build marked ready is complete, and is what was declared |
| `nixos`, `nix-darwin` | A host runs the declared system, or the one before it |
| `proxy` | Only declared hostnames are served, each with its own certificate |
| controllers of accounts and machines | What somebody else made is never changed |
| `simulation` | The same seed gives the same run |

## The files

A locket is a directory, and a standard flake. `nix/checks/chain/chain/home.nix` is a whole one, with every word a
person writes.

| Path | Contents |
|---|---|
| `locket.nix` | The name; the `storage`; the hosts of the `builder`, the `database` and the `proxy`; each host, by its platform or by the vendor that makes its machine; each app's host and hostnames |
| `chain/<name>.nix` | The same for each of several lockets, which share everything below. A command takes the locket's name |
| `accounts/<vendor>/` | `default.nix`, a vendor's accounts and their settings, and `token.secret` |
| `modules/<module>/`, `modules/<module>.nix` | Plain NixOS or nix-darwin; `home/` is placed in the home of each of the host's users, and `root/` at `/` |
| `users/<user>/` | A module of one user, whose `home/` is theirs alone |

- Nix's option types check the shape (`nix/options`, and beside each vendor's component). `manifest`, a pure
  function, checks the meaning and computes the declaration. Anything refused is refused before anything changes.
- No permission and none of locket's own components is written there. Each component's `component.toml` says where
  it runs, and its settings, memory and topics.
- A module tells locket what it needs through `locket.state`, `locket.serve` and `locket.records`, and its buckets
  through `locket.buckets`. A hostname is served by exactly one thing.
- A host's root starts empty. What outlives a restart, and is backed up, is each service's `StateDirectory` and
  each folder of `locket.state`; `!` in front of one leaves it out of the backup. The folder of the locket's key is
  in no backup.
- A file `<path>.secret` of a module stands opened at `<path>`: in memory, with a link to it. A systemd service restarts
  when a file that its `LoadCredential` names changes.
- A sealed file, `*.secret`, stays in the declaration as it is in the files, and each host has the key that opens
  it, sealed to the host. So a deploy opens no secret.
- An app is a repository of its own: a flake over `lib.app`, a `world.wit`, a `src/lib.rs` and, if it needs one, a
  `component.toml`. It is the flake input of its name.

## The declaration

A declaration is signed as its *envelope*: the serial, the digest of the declaration it was made from, each host's
system, the format and BLAKE3 hash of the body, who deployed it. A kernel of any version reads any envelope, whose
layout never changes.

Each release of locket has a *format* of its own, a number that nix computes from its sources, and its kernel runs
the declarations of that format alone. One that another release made it stores beside the one it runs, and its host
installs the system that the envelope names, whose kernel runs it: that is how one release installs the next.

- The release that the files lock makes the declaration: a command of another one runs `nix run .#locket` in its
  place. `nix flake update locket` is deployed by itself, as a host switches while it runs the declaration before.
- What crosses a release keeps its layout: the envelope, `locket/kernel/7` between kernels, the interfaces of
  `core/locket/wit` that a kernel serves, what is on the hosts' disks, and the events. The body need not: where the
  command cannot read what runs, it says so and compares nothing.

- `locket deploy` hands it to the `locketd` of its own machine, which signs it with the host's key, for the user who
  asks. A kernel accepts what the locket's key signed, or a host that has that user in the declaration before.
- There is one order, by serial and then digest, and a kernel only moves to a newer one. One made from any but the
  newest is refused. Of two made at once on hosts that cannot reach each other, one wins everywhere, and the other's
  deploy says so.
- Each kernel keeps what it runs on disk, and keeps every other host at the newest: it hands it over, then asks to
  hear once the other stores another one. So a host that was away, or lost its disk, needs no deploy, no database
  and nobody in particular.
- Serial 1 is what a host's first files say, with nobody to ask. No account and no guest changes from it
  (`Controller::OUTSIDE`): that waits for a deploy, which shows it first.

## The kernel

`locketd` is the one program on a host. It delivers a request from a caller to the component that answers it, here or
on another host, and it runs exactly what the newest declaration places on its host.

- `Declaration::admits` is the one question it asks, on both sides of a call. Topics are the one other: a component
  has those its `component.toml` declares (`Declaration::owns`), and `locket.*` are locket's own.
- A component is WebAssembly against WASI 0.3, one long-lived instance per host, in bounded memory. It is replaced once
  its replacement runs, and one that traps is started again after a wait. It keeps no memory that it could not fold
  from events again. An interface passes values and byte streams, never a resource.
- Three components are native, because they answer before there is a declaration or would lose their guarantee
  otherwise: the kernel, `database` and `unsafe`.
- A program of the host calls through `/var/run/locket.sock`. The operating system says which user runs it, so no user
  has a key.
- The kernel opens a sealed file for a user of its own host alone, as it signs a deploy. Whoever may deploy can already
  read every secret, by deploying a module that prints it, so this grants nothing new.
- `error` is `retry` or `reject`: may pass later, or never for this declaration. A caller that needs a deadline sets it.

| A world imports | Answered by |
|---|---|
| `wasi:clocks`, `random`, `cli`, `config`, and `filesystem` for its own directory | the kernel |
| `wasi:http/client` | `proxy`: any site over HTTPS, no local address |
| `wasi:sockets` | the kernel, for locket's own components, of which only `proxy` imports it; for an app, nothing |
| `locket:key/{derive, open, token}` | the kernel, for the component's own name |
| `locket:kernel/{host, apps}` | the kernel of its own host |
| `locket:database/{read, write}` | `database` |
| `locket:programs/unsafe` | `unsafe` on its own host: any program, as root, with the host's disk at `/` |
| any other interface | the component that exports it |

`locket:programs/login` is how a person gets in. `unsafe` opens a terminal and runs the host's own login on it, so what
is left running outlives the terminal. The locket's key logs in as root, on a host with any declaration or none, and
that and handing over a declaration are all it can do.

## The database

One file of events that only grows, or is replaced whole, and a directory of the files that events carry.

- `append` writes a batch, all or nothing, each put on the condition its writer gives. `next` returns a page: from the
  start, from each key's newest, or after a position, where it waits up to a minute. `file` streams a file, checked
  against its hash. A table is a fold over pages, by one type everywhere.
- A position is never given twice, not even after a restore. A reader from before one folds again.
- A host writes only its own keys of `locket.*`. A topic says how long it keeps events. A changed shape is a new
  major version of the topic.
- What a program writes to its log is not a fact. It stays on its host, in the journal. A failure is a fact.

| Topic | What it says |
|---|---|
| `locket.declaration.v1` | Who deployed what |
| `locket.status.v1` | What a host's kernel runs, and its addresses |
| `locket.thing.v1` | How a controller last found a thing, and what it does about it |
| `locket.certificate.v1` | A hostname's certificate |
| `locket.failure.v1` | Why a service failed, or that it runs again |

## Controllers

A build, a host's system, a sealed file on it, a machine, a DNS record, a bucket and a repository are *things*. A
*controller* is an ordinary component that makes them, and `controller::run` is the loop of all of them: follow the
declaration, `find`, `plan`, publish each change, make it, look again. What fails for now is tried again. What is
refused waits for a newer declaration, or for the thing to be found otherwise. The controller's own event, `settled` or
`refused`, is what a deploy follows. A controller looks for drift every fifteen minutes. Asked about a declaration that
is not deployed (`locket:controller/look`), it finds and plans the same way, and makes and publishes nothing.

| Controller | Runs on | Makes |
|---|---|---|
| `builder` | the host that the files name | Builds, one at a time, signed with a key derived for it |
| `nixos`, `nix-darwin` | each host | The host's system, its apps' files, its sealed files, its buckets' access |
| `cloudflare`, `github` | the builder's host | Records and zone settings; repositories |
| `google-cloud` | the builder's host | Machines and buckets |
| `hypervisor` | the Mac that a guest names | Guests, as directories of the app Hypervisor |

- A thing carries the locket's mark where its vendor has a place for one, and one without is somebody else's: never
  changed, never deleted. A guest has no place for one: it is the locket's if the controller's events say that it made
  it, and any other is never deleted. A thing's *outputs* are the facts that only its vendor knows, for whoever needs
  them.
- `builder`, `nixos` and `nix-darwin` do not wait for the database, because they may be what repairs its host.
- **A host copies a build** from the builder by nix's own protocol, over a call. The host's nix checks the signature. A
  host of another platform than the builder's builds its own system, from a derivation it copies the same way.
- **A switch, and a boot into a new kernel, is kept once any other host answers.** Otherwise a timer switches back, or
  boot counting falls back to the entry before. `locket-boot-check.service` alone decides whether a boot was good. A
  host remembers the system it kept, so a restart while the others are away needs nobody.
- **A machine is an image, a credential, and joining.** The release has one image per platform. The controller writes
  the host's credential on it as it passes. The machine boots, joins, and gets its system as any change of it. One that
  would have to move, to another zone or platform, is refused: its disk goes only when its host leaves the files.
- **A bucket admits one writer**, the component whose tokens its vendor exchanges for access. No vendor's key is on a
  host. That component writes the files that reach it from the outputs of the bucket's thing, and nothing else waits
  for them. A bucket that has objects is never deleted.

## The proxy

`proxy` is the only component with sockets. On the host that the files name it answers the internet: it ends TLS for an
app and calls the app's `wasi:http/handler`, and it carries a module's ports to the module's host, with TLS ended,
passed through or untouched, and a PROXY v2 header where the module wants the peer's address. It orders each hostname's
certificate over ACME once the name resolves, and writes it for the services that serve the name themselves. It runs the
relay through which the hosts find each other. On every host it answers the `wasi:http/client` of that host's
components. A host's own software reaches the internet as on any machine.

## The command

`locket` is a caller of its own machine's `locketd`, as the user who types it. It evaluates the files, asks each
controller what it would do, prints that, asks the person, gives the builder the derivations, and hands the declaration
over. The rest is the hosts' work, so closing the terminal stops nothing. Where the builder does not answer, the hosts
have the declaration without it, and a later `locket deploy` gives it the derivations.

`diff`, `deploy`, `log`, `run`, `seal`, `read`, `key`, `new`. Exit codes: 0 done, 1 refused or failed, 2 usage, 75 some
host does not run it yet, 130 interrupted, and for `run` the program's own.

- `diff` prints how the declaration differs, then what each controller would do. What does not run yet, as on a new
  host, has only the first. A controller that does not answer, or waits for something to exist, is a note. A refusal
  fails the diff.
- The same files are deployed again where something was refused, or where a controller would change what it had settled.
- `read` is the inverse of `seal`: it writes the secret to standard output, byte for byte, and nothing else.
- Only `key`, `new` and a deploy that adds a host need the locket's key.

## The tree

```
bin/{locket, locketd, launcher}
core/{identity, schema, locket, net, kernel, database, unsafe, manifest, controller}
system/{builder, nixos, nix-darwin, host}
infrastructure/{cloudflare, github, google-cloud, hypervisor, provider}
proxy
tests/{whole, simulation, guests}  nix/
```

`core` depends on no other folder, and no tool on another. `nix/tree.toml` lists what each crate may depend on, and the gate
checks it.

- A crate's interface is what its `lib.rs` exports. An item that is public for a test alone is a defect. What the
  simulation gives a kernel (clock, seed, network) is not.
- `kernel` knows no component's logic, no vendor, no TLS, and what no topic means. Components do not name each other.
- A type is in `schema` only if it is signed, stored or sent, or if two crates must agree on it.
- Interface types are generated from the WIT, never written by hand.
- `bin/launcher` is what launchd runs on a Mac. Changing a byte of it costs the Mac's owner a grant of Full Disk Access.

## Changing it

- Settle a module's public items before its bodies. When a module is replaced, delete it, and have it written by
  somebody who has not read the old one.
- Use the ecosystem's crate as its maintainers mean it to be used, and its types directly.
- A decision is a pure function of what was observed, with typed refusals. What acts on it is thin.
- A library returns its `thiserror` enum, whose causes are `#[source]`. Whether an error may pass later is decided once,
  where it is detected. Only the command uses `anyhow`.
- No `unsafe` but in generated bindings and the launcher. No `unwrap` outside tests; `expect` names the invariant.
- When the design does not cover a case, stop and say so. Do not add a branch for it.

**Voice.** What a person reads is in the register of cargo, rustc and the standard library. Use the ordinary word. A
message is lowercase, without a period, and says what went wrong and with what: `failed to read credential at {path}`. What
to do about it is a `help:` line. A comment says what the code does, never its history: one
sentence on a public item, and on anything else only what its name and its type do not say.

**Tests.** There are two kinds, few enough to know.

1. *The whole system*, `tests/whole`. A day in the simulation meets each kind of edit, of use and of failure once, in an
   order drawn from a seed, and tries each mistake in the files. Every rule of `SPECIFICATION.md` is checked at noon, when
   what comes in a day is there, and at night, when it has gone. A failure prints the seed that repeats it
   (`LOCKET_SEEDS`; `LOCKET_SHRINK=1` shortens it, `LOCKET_TELL=1` tells the day). A stand-in refuses what the real system
   refuses.
2. *Units per module*: stored formats, derived secrets, hostile bytes, and a rule that no day can meet.

A new rule is a sentence in `SPECIFICATION.md` and a check in `tests/whole`. Break the rule in the code, and see the days fail.

A test that breaks while the code is right is a bad test, and goes. Assert values, and text only where a person reads it.

There is one fixture, `Declaration::default()`, `Files::default()` and `nix/checks/fixture`, and a test states only what it
needs otherwise. A name says the role and is never a person's: `user` and `other-user`, a host by what it does.

**Checking.** `nix/cg` is cargo, one run at a time on a machine. `nix/gate` proves a batch of commits, and `--full` a
release. `LOCKET_SEEDS=<seed> nix/gate test` lives other days. `nix build .#switching` boots the real image, switches it,
and breaks a switch and a boot: run it before a release too.

**A release** is a commit `chore: release <version>` that changes the file `version`. The crates have no number of their own,
so a release compiles no dependency again.
