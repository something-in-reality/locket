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
   users is asking. A host that the declaration admits is trusted to behave. What is sealed to another host stays
   closed to it.
3. **A user is the same user everywhere**, on each host that lists them, and nobody anywhere else. Root is `sudo`
   there. Any host with a user can deploy. Locket's own key makes new hosts, and recovers one.
4. **State is a fold of events**, in one database on one host. The log is in the locket's `storage` alone.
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
| `schema` | What outlives a release may grow, and a release leaves out what it cannot read of a later one's |
| `manifest` | What `SPECIFICATION.md` says of the files |
| `net` | A message comes from the host whose key it carries, whole or not at all |
| `kernel` | A component runs in a sandbox, and calls only what its world imports |
| `database` | One total order; an acknowledged event survives a power cut; an append is stored once |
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
| `locket.nix` | The name; the `storage`; the hosts of the `builder`, the `database` and the `proxy`; each host, by its platform or by the provider that makes its machine; each app's hosts and hostnames |
| `chain/<name>.nix` | The same for each of several lockets, which share everything below. A command takes the locket's name |
| `accounts/<provider>/` | `default.nix`, the accounts that the provider works in and their settings, `token.secret`, and `storage.secret`, the key of the locket's bucket |
| `modules/` | By habit, the modules that the hosts list by their paths: a file or a folder of plain NixOS or nix-darwin, or a folder of these; a module's `home/` is placed in the home of each of the host's users, and its `root/` at `/` |
| `users/<user>/` | A module of one user, whose `home/` is theirs alone |

- Nix's option types check the shape (`nix/options`, and in each provider's folder). `manifest`, a pure
  function, checks the meaning and computes the declaration. Anything refused is refused before anything changes.
- No permission and none of locket's own components is written there. A component is an option of the systems of the
  hosts that it runs on, `locket.components.<name>` (`nix/modules/components.nix`): its world, and its settings, memory
  and topics. The `component.nix` beside the world of each of locket's own sets it, and `nix/locket.nix` that of an app. It is
  in the host's system as `/etc/locket/components/<name>.json`, whose build loads the component (`locketd check`).
- A module tells locket what it needs through `locket.state`, `locket.serve` and `locket.records`. A hostname is served
  by exactly one thing.
- A host's root starts empty. What outlives a restart, and is backed up, is each service's `StateDirectory` and
  each folder of `locket.state`; `!` in front of one leaves it out of the backup. The folder of the locket's key is
  in no backup.
- Each host saves that to `backup/<host>/` of the storage each hour, with rustic. A NixOS host with a new disk restores
  it before any service with a `StateDirectory` starts. One without, which reads such a folder, is `after`
  `locket-restore.service`.
- A file `<path>.secret` of a module stands opened at `<path>`: in memory, with a link to it. A systemd service restarts
  when a file changes whose path its unit, its environment, its scripts or its `restartTriggers` name.
- A sealed file, `*.secret`, is an age file whose header names its readers: each component that uses it, on its host,
  and each host with a user. A deploy seals a file again where other readers use it, with no key but its own host's.
- An app is a flake over `lib.app`, which has its settings, a `world.wit` and a `src/lib.rs`: a component that exports
  `wasi:http/handler`, which any host of WASI serves. The flake says values, its output `component`, and no module of it
  is ever imported: what is `root` is a module that a person lists. It is the flake input of its name, in the locket's
  directory or in a repository of its own. It runs on each host that the files list for it, and the first that answers
  serves a request. One that has hostnames and a folder of state, as its world imports `wasi:filesystem`, runs on one
  host.

## The declaration

A declaration is JSON, and is signed as its *envelope*: the serial, the digest of the declaration it was made
from, each host's system, the BLAKE3 hash of the JSON's bytes, who deployed it. The layout of the envelope
never changes: what is new goes into the JSON. Only behind the 64 bytes of the signature may a later release
put another one, which this one passes over.

- **Every release reads the declarations of every other.** A host runs the newest, whichever release made it,
  and so installs the next release. It passes over a field that it does not know, keeps the bytes as it was
  handed them, and hands them on. A word that it does not know is as if nobody had said it: a hostname, a
  user, an interface, a host's name. But what a host needs to reach the next release refuses the whole where
  it cannot be read: the entry of a host or a component whose name it knows, and the builder. Else a host
  would stay behind for good and say that it is settled.
- **A field that is missing allows less, never more, and nothing is deleted for good because it is missing.**
  So a new field is optional, says what is allowed, and limits no other field; and none changes its meaning.
  `core/kernel/src/rights.rs` holds that for every field: it leaves each out, and changes each word, and
  compares what the declaration allows. It also reads the declaration that each release has saved in
  `core/kernel/declarations`, where a release copies `current.*` to the name of its version.
- What a provider makes names the version of the provider that it is written for, and another version leaves everything
  as it is.
- The release that the files lock makes the declaration: a command of another one runs `nix run .#locket` in its
  place.
- What crosses a release keeps its layout: the envelope, `locket/kernel/8` between kernels, the interfaces of
  `core/locket/wit` that a kernel serves, and what is on the hosts' disks. The events are JSON by the
  declaration's rule.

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
on another host, and it runs what the system of its host has, but nothing that the newest declaration places on other
hosts alone. A switch has it read the system's components again, and its status names the version of each: the store path
of its file.

- `Routes::admits` is the one question it asks, on both sides of a call, which lasts as long as it is admitted: a
  component of its own host has the world that its file says, and one of another host that of the declaration. Topics are
  the one other: a component has those that its `locket.components` declares (`Declaration::owns`), `locket.*` among them.
- A component is WebAssembly against WASI 0.3, one long-lived instance per host, in bounded memory. It is replaced once
  its replacement runs, and one that traps is started again after a wait. It keeps no memory that it could not fold
  from events again. An interface passes values and at most one stream each way, never a resource.
- Three components are native, because they answer before there is a declaration or would lose their guarantee
  otherwise: the kernel, `database` and `unsafe`.
- A program of the host calls through `/var/run/locket.sock`. The operating system says which user runs it, so no user
  has a key.
- The kernel opens what is sealed to its host for a user of that host alone, as it signs a deploy. Whoever may deploy can
  already read every secret, by deploying a module that prints it, so this grants nothing new.
- `error` is `retry` or `reject`: may pass later, or never for this declaration. A caller that needs a deadline sets it.

| A world imports | Answered by |
|---|---|
| `wasi:clocks`, `random`, `cli`, whose environment has the component's settings, and `filesystem` for its own directory | the kernel |
| `wasi:http/client` | `proxy`: any site over HTTPS, no local address |
| `wasi:sockets` | the kernel, on the network of its host. Of locket's own only `proxy` imports it. A diff names each component that begins to |
| `locket:key/{derive, open}` | the kernel, for the component's own name |
| `locket:kernel/{host, deploy}` | the kernel of its own host |
| `locket:database/{read, write}` | `database` |
| `locket:programs/unsafe` | `unsafe` on its own host: any program, as root, with the host's disk at `/` |
| any other interface | the component that exports it |

`locket:programs/login` is how a person gets in, for as long as the host lists them. `unsafe` opens a terminal and runs
the host's own login on it, so what is left running outlives the terminal. The locket's key logs in as root, on a host
with any declaration or none, and that and handing over a declaration are all it can do.

## The database

A log in SlateDB, in `log/<locket>/` of the storage, and the files that events carry, in `files/<locket>/<id>`. The storage is a
bucket or a folder, and one path of the code writes both. A process opens the log that is there, or begins one. Whoever
opened it last has it. If anything fails, it closes the log, waits, and opens it.

- `append` writes a batch, all or nothing. Its writer draws an id, and sends it again until it is answered: a known id is
  not written twice. `store` stores a file, which an event then names. `next` returns a page: from the
  start, from each key's newest, or after a position, where it waits up to a minute. `file` streams a file, checked
  against its hash, from any byte on, so a transfer that breaks goes on where it stopped. A table is a fold over pages,
  by one type everywhere.
- A kernel keeps the newest events that its host's components read, on its disk, and answers `newest` with them where the
  database does not answer. So no component keeps a copy, and none waits for the database to act on what it knew.
- Positions are 1, 2, 3 and so on. A reader after a position that the log has not reached is refused, and starts anew.
- A host's clock is right, as NTP keeps it. Nothing here corrects one.
- Each event of `locket.*` is JSON, by the declaration's rule. It has one writer, by its component and host,
  and the database checks that alone (`takes`), as an event of a later release may say what it cannot read:
  the kernel for the first two topics below, a controller for its own resources, `proxy` for the certificates,
  and the component that switches a host for its failures and backups. Any other component that has the topic
  reads it. The newest event of a key stays, and a topic says how long an older one does. A new field is
  optional, and any other change a new major version of the topic, which a database that does not know it
  refuses.
- What a program writes to its log is not a fact. It stays on its host, in the journal. A failure is a fact.

| Topic | What it says |
|---|---|
| `locket.declaration.v2` | Who deployed what |
| `locket.status.v2` | What a host's kernel runs, and its addresses |
| `locket.resource.v2` | How a controller last found a resource, and what it does about it |
| `locket.certificate.v2` | A hostname's certificate |
| `locket.failure.v2` | Why a service failed, or that it runs again |
| `locket.backup.v2` | A backup of a host, with its size |

## Controllers

A build, a host's system, a sealed file on it, a machine, a DNS record, a bucket and a repository are *resources*. A
*controller* is an ordinary component that makes them, one whose resources are in an account is a *provider*, and
`controller::run` is the loop of all of them: follow the declaration, `find`, `plan`, publish each change, make it, look
again. What fails for now is tried again. What is refused waits for a newer declaration, or for the resource to be found
otherwise. The controller's own event, `settled` or `refused`, is what a deploy follows. A controller looks for drift
every fifteen minutes. Asked about a declaration that is not deployed (`locket:controller/look`), it finds and plans the
same way, and makes and publishes nothing.

| Controller | Runs on | Makes |
|---|---|---|
| `builder` | the host that the files name | Systems, one at a time, signed with a key derived for it |
| `nixos`, `nix-darwin` | each host | The host's system, its sealed files |
| `cloudflare`, `github` | the builder's host | Records and zone settings; repositories |
| `google-cloud` | the builder's host | Machines, and the locket's bucket |
| `hypervisor` | the Mac that a guest names | Guests, as directories of the app Hypervisor |

- **A provider is its folder** in `providers/`: its component, the module that a host has it by (`component.nix`), the
  options of its accounts and its machines (`account.nix`, `machine.nix`), and the stand-in for its account in the tests.
  `accounts/<name>/` in the files has it run. The declaration holds what each is to make as one map of `resources`,
  whose settings only the provider reads. `tests/guests/paper` is the smallest.
- A resource carries the locket's mark where its provider has a place for one, and one without is somebody else's: never
  changed, never deleted, and refused where the files want it. A guest has no place for one: it is the locket's if the
  controller's events say that it made it, and any other is never deleted. A resource's *outputs* are the facts that
  only its provider knows, for whoever needs them.
- **What cannot be made again is lost only by name**: a machine's disk, a repository, the locket's bucket. The
  controller refuses to lose anything that the deploy does not name with `--losing`.
- An account that the files no longer have is left as it is, with all that was made in it, and its token stays valid
  until it is revoked there. What is no longer in an account that stays is deleted.
- `builder`, `nixos` and `nix-darwin` do not wait for the database, because they may be what repairs its host.
- **A host copies a build** from the builder by nix's own protocol, over a call. The host's nix checks the signature. A
  host of another platform than the builder's builds its own system, from a derivation it copies the same way.
- **A switch, and a boot into a new kernel, is kept once any other host answers.** Otherwise a timer switches back, or
  boot counting falls back to the entry before. `locket-boot-check.service` alone decides whether a boot was good, and
  counts from the start of `locketd`. Only the `nixos` that the new system has may keep it. A
  host remembers the system it kept, so a restart while the others are away needs nobody.
- **A machine is an image, a credential, and joining.** The release has one image per platform. The controller writes
  the host's credential on it as it passes. The machine boots, joins, and gets its system as any change of it. One that
  would have to move, to another zone or platform, is refused: its disk goes only when its host leaves the files.
- **The locket has one bucket**, or a folder on a disk, as `storage` says, with a folder for the log, for the files and
  for the backups of each host. One key of the vendor's opens the bucket, sealed to the database and to each host. It
  reaches all of the bucket, so what a taken host deletes comes back from the versions that the bucket keeps alone. The
  locket never deletes a bucket: one that is no longer wanted is let go, and stays with all that is in it.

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
- `seal` keeps the readers of a file that is there. Without a path it seals the files again as `deploy` does.
- `read` is the inverse of `seal`: it writes the secret to standard output, byte for byte, and nothing else.
- Only `key`, `new` and a deploy that adds a host need the locket's key.

## The tree

```
bin/{locket, locketd, launcher}
core/{identity, seal, schema, locket, net, kernel, database, unsafe, manifest, controller, provider}
system/{builder, nixos, nix-darwin, host}
providers/{cloudflare, github, google-cloud, hypervisor}
proxy
tests/{whole, simulation, guests}  nix/
```

`core` depends on no other folder, and no tool on another. `nix/tree.toml` lists what each crate may depend on, and the
gate checks it.

- A crate's interface is what its `lib.rs` exports. An item that is public for a test alone is a defect. What the
  simulation gives a kernel (clock, seed, network) is not.
- `kernel` knows no component's logic, no provider, no TLS, and what no topic means. Components do not name each other.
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
message is lowercase, without a period, and says what went wrong and with what: `failed to read credential at {path}`.
What to do about it is a `help:` line. A comment says what the code does, never its history: one sentence on a public
item, and on anything else only what its name and its type do not say.

**Tests.** Standard Rust testing.

1. *Unit tests*, beside the code. A pure function has property tests: carrying out a plan gives what was wanted, and
   planning again gives nothing. The format of what is stored or signed is pinned.
2. *Integration tests*, `tests/whole`. They run whole lockets in a deterministic simulation, with failures drawn from a
   seed, and use only what a person can use: the files, the command, the log and an app's hostname. Every rule of
   `SPECIFICATION.md` is checked there. A failure prints the seed that repeats it (`LOCKET_SEEDS`; `LOCKET_SHRINK=1`
   shortens it, `LOCKET_TELL=1` prints each step).

A new rule is a sentence in `SPECIFICATION.md` and a check in `tests/whole`. Before writing a test for a fault, look for
the design in which it cannot happen. A test that breaks while the code is right is a bad test, and goes. Assert values,
and text only where a person reads it.

There is one fixture, `Declaration::default()`, `Files::default()` and `nix/checks/fixture`, and a test states only what
it needs otherwise. A name says the role and is never a person's: `user` and `other-user`, a host by what it does.

**Checking.** `nix/cg` is cargo, one run at a time on a machine. A branch runs the tests of what it changed. The commit
that is released runs everything once: `nix/gate --full`, and three more: `LOCKET_MAC=<host>
nix/gate mac`, the flake's checks on a Mac; `nix build .#switching`, which boots the real image, switches it, and breaks
a switch and a boot; and `nix build .#restore`, in which a machine that lost its disk restores itself.

**A release** is a commit `chore: release <version>` that changes the file `version`. The crates have no number of their
own, so a release compiles no dependency again.
