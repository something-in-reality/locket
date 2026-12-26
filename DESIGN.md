# The design of Locket

Locket turns one directory of files into running machines. A command reads the files and signs what they say. A
program on each host, `locketd`, makes its host so.

This text says how that works, for people who read or change the code. [`SPECIFICATION.md`](SPECIFICATION.md) has
every guarantee, one sentence each. The documentation of each crate has the details: `cargo doc --open`.

## One deploy

`locket deploy`, from the command to a host that runs the new system:

| | Step | Where |
|---|---|---|
| 1 | **Evaluate.** Nix evaluates each host's system, and prints what the files say as JSON. Nothing is built yet | `bin/locket/src/nix.rs`, `nix/lib.nix`, `nix/locket.nix` |
| 2 | **Declare.** A pure function checks what the files mean, and computes the *declaration* | `core/manifest/src/declare.rs` |
| 3 | **Compare.** Each controller on each host says what it would do with the declaration, and does nothing | `bin/locket/src/diff.rs`, `core/controller/src/run.rs` (`look`) |
| 4 | **Ask.** The command prints that, and the person agrees | `bin/locket/src/deploy.rs` |
| 5 | **Encrypt.** A secret whose readers change is sealed again, for its new readers | `bin/locket/src/files.rs`, `core/seal` |
| 6 | **Give.** The builder's host gets the derivations | `bin/locket/src/deploy.rs` (`copied`), `system/builder` |
| 7 | **Sign.** The `locketd` of the person's machine signs the declaration with its host's key | `core/kernel/src/inner.rs` (`deploy`) |
| 8 | **Hand over.** Each `locketd` hands it to every other one, until all have it | `core/kernel/src/own.rs` (`hand`) |
| 9 | **Build.** The builder builds the systems, and signs them | `system/builder/src/lib.rs` |
| 10 | **Copy.** Each host copies its system from the builder | `system/system/src/fetch.rs` |
| 11 | **Switch.** Each host activates its system, or restarts into it | `system/system/src/lib.rs`, `bin/trial/src/lib.rs` (`locket-trial`) |
| 12 | **Confirm.** The host waits until another host answers it, and keeps the system. Otherwise it goes back | `bin/trial/src/lib.rs`, and after a restart `nix/modules/nixos.nix` (`locket-boot-check`) |

From step 8 on, the hosts work without the command, which only shows what they report. So closing the terminal stops
nothing.

If the builder does not answer in step 6, the hosts get the declaration without it. A later `locket deploy` gives the
builder the derivations.

## Words

| Word | Meaning |
|---|---|
| **Host** | A machine |
| **Declaration** | What should be: the files as one document, signed by the host that somebody deployed from |
| **Component** | A program that runs on hosts, as WebAssembly. Its *world* lists the interfaces that it calls and those that it answers |
| **App** | A component that a person writes |
| **Kernel** | `locketd`, which runs a host's components and carries the calls between them. It is not Linux |
| **User** | A person on a host, `user@laptop` |
| **Event** | Something that happened, in one ordered log |
| **Controller** | A component that makes something exist, such as a DNS record or a host's system |
| **Resource** | One thing that a controller makes |
| **Provider** | A controller whose resources are in an account elsewhere |

*World*, *import* and *export* are words of WebAssembly's [component
model](https://component-model.bytecodealliance.org), and mean here what they mean there.

## The rules

Everything goes one way: a caller calls a component, and what happens is an event. A shell, a deploy, a build and a
failed service all work so. None of them has an entrance, a key or a log of its own.

1. **Permissions are the standard component model.** A component can call what its world imports. The one component
   that exports the interface answers. Nothing else is written down.
2. **A caller is `name@host`.** The host's key proves the host, and the host says which of its components or users
   asks. A host that the declaration lists is trusted to say the truth. What is sealed to another host stays closed to
   it.
3. **A user is the same user on each host that lists them**, and nobody on any other. They become `root` with `sudo`.
   Any host with a user can deploy. The locket's key makes new hosts, and recovers a host.
4. **State is computed from events.** One database on one host has them, and keeps them in the locket's `storage`
   alone.
5. **Facts go through the database, bytes move by a call.** A build stays on the builder, and hosts copy it.
6. **Whatever makes something works one way:** find what exists, plan with a pure function, carry out the plan. A
   second time changes nothing.
7. **A diff is a plan.** The hosts' own code makes it from what it finds now, and carries out nothing.
8. **Native code has one entrance, `unsafe`.** A component that can do anything to its host imports it, so its world
   says so.
9. **Every secret is derived by name from one key**, or sealed if somebody else issued it. A host generates none.
10. **Existing tools do their own work.** Nix builds and switches, the operating system logs people in, the hypervisor
    runs guests, and standard protocols carry the rest. Locket does what no existing tool does.

## One key

```text
the locket's key           also written as 24 words
└─ locket  home            signs the first declaration
   ├─ host  vm             vm's address; signs what is deployed from vm
   │  ├─ component  nixos    "backup", the password of vm's backups
   │  ├─ component  builder  "builds", which signs what it builds
   │  └─ component  proxy    "certificate <hostname>", the key of a certificate
   └─ host  cloud          cloud's address; signs what is deployed from cloud
```

Each key is a hash of the one above it and a name (`core/identity`). A hash goes one way: a host stores its own key
alone, computes those of its components from it, and can compute neither the locket's nor another host's.

**A host's key is its address.** A host is reached at the public half of a key pair that is derived from its key
(`core/net`). iroh checks at each connection that the other side has the private half, so a connection proves which
host is there. Between two hosts there is no certificate, token or password. Whether that host is let in, and what it
may call, is for the declaration to say, which lists the address of each host. Any other is disconnected, except the
locket's own key, which logs in as `root`. A host without a declaration lets anybody connect, and takes nothing but a
declaration that the locket's key signed, with those that follow it.

**What somebody else issued cannot be derived**, such as the token of an account. It is sealed: encrypted to the
public keys of its readers, which are derived from the same tree, and always to the locket's key.

## The files

A locket is a directory with a standard flake. `nix/checks/chain/chain/home.nix` is a whole example.

| Path | Contents |
|---|---|
| `locket.nix` | The name, the `storage`, and the hosts of the `builder`, the `database` and the `proxy`. Each host, with its platform or the provider that makes its machine. Each app, with its hosts and hostnames |
| `chain/<name>.nix` | The same for each of several lockets that share the directory. A command takes the locket's name |
| `accounts/<provider>/` | `default.nix`, the accounts that the provider works in and their settings. `token.secret`, the token of the service, and `storage.secret`, the key of the locket's bucket |
| `modules/` | By custom, the modules that the hosts list by path: a file, a folder of one module, or a folder of modules, all plain NixOS or nix-darwin. The `home/` of a module is placed in the home of each of the host's users, and its `root/` at `/` |
| `users/<user>/` | A module of one user, whose `home/` is theirs alone |

Nix's option types check the shape of the files (`nix/options`, and each provider's folder). `core/manifest` checks
their meaning. What is refused is refused before anything changes.

**Components.** The files list no permission, and none of Locket's own components. A component is an option of the
system of each host that it runs on, `locket.components.<name>` (`nix/modules/components.nix`): its world, settings,
memory and topics. `nix/locket.nix` sets it for an app and for a provider of accounts, and a `component.nix` beside
the world for each other one of Locket's own. The system has it as `/etc/locket/components/<name>.json`. Building that
file loads the component (`locketd check`), so a component that does not load fails the build.

**Apps.** An app is a flake over `lib.app`: a `world.wit`, a `src/lib.rs`, and the settings. It exports
`wasi:http/handler`, so any WASI host serves it. The flake gives values, its output `component`, and no module of it
is imported: what runs as `root` is a module that a person lists. The app is the flake input of its name, from the
locket's directory or a repository of its own. Of the hosts that run it, the first that answers serves a request. An
app with hostnames and a folder of state (its world imports `wasi:filesystem`) runs on one host.

**What a module asks for.** `locket.state` names folders to keep, `locket.serve` hostnames to serve, and
`locket.records` DNS records. One thing alone serves a hostname.

**State.** `/` of a NixOS host is empty at each start. What outlives a restart, and is backed up, is each service's
`StateDirectory` and each folder of `locket.state`. A `!` in front of a folder leaves it out of the backup. The folder
of the locket's key is in no backup. A folder of these is kept on the host's own disk, below `/persist`, unless
`fileSystems` mounts another disk there.

**Backups.** Each host backs up to `backup/<host>/` of the storage each hour, with rustic. A NixOS host with a new
disk restores that before any service with a `StateDirectory` starts, but leaves alone what is on other disks. A
service without one that reads such a folder is ordered `after` `locket-restore.service`.

**Secrets.** A file `<path>.secret` of a module is opened at `<path>`: it is in memory, with a link to it. For a
service, put it below `/run/secrets`: `modules/photos/root/run/secrets/photos.env.secret` is opened at
`/run/secrets/photos.env`. A systemd service restarts when such a file changes, if its unit, environment, scripts or
`restartTriggers` name the file's path. A sealed file is an age file whose header names its readers: each component
that uses it, on its host, and each host with a user. A deploy seals a file again for other readers, with no key but
its own host's.

## The declaration

A declaration has a body, and an *envelope* that is signed. The envelope has:

- the *serial*, one more than that of the declaration it was made from, and the digest of that declaration,
- each host's system,
- the BLAKE3 hash of the body, which is JSON,
- who deployed it.

**Who may sign.** `locket deploy` hands the declaration to the `locketd` of its own machine, which signs it for the
user who asks. A kernel accepts what the locket's key signed, or a host that has that user in the declaration before.

**Order.** There is one order, by serial and then by digest, and a kernel only moves to a newer declaration. One that
was not made from the newest is refused. If two are made at once, on hosts that cannot reach each other, one wins
everywhere, and the deploy of the other says so.

**Distribution.** Each kernel stores what it runs. It hands every other host the newest declaration, and then asks to
hear once that host stores another. So a host that was off, or lost its disk, catches up by itself: that needs no
deploy and no database.

**The first declaration** of a host comes from the files that a person installs it with, and has the serial 1. It
names nothing outside the hosts, no account and no guest. Those come with the first deploy, whose diff shows them.

**Releases.** Every release of Locket reads the declarations of every other. A host runs the newest declaration,
whichever release made it, and installs the system that it names. That is how one release installs the next.

- A kernel passes over a field that it does not know. It keeps the bytes as it got them, and hands them on. A word that
  it does not know, such as an interface or a host's name, is as if nobody had said it.
- What a host needs to reach the next release is the exception: its own entry, those of the components that it knows,
  and the builder. If a kernel cannot read one of them, it refuses the declaration and says so. Otherwise the host would
  keep its old system and report that all is done.
- A field that is missing allows less, never more, and nothing is deleted for good because it is missing. So a new
  field is optional, says what is allowed, and limits no other field. No field changes its meaning.
  `core/kernel/src/rights.rs` checks that for every field: it leaves each out, changes each word, and compares what the
  declaration allows. It also reads the declaration that each release saved in `core/kernel/declarations`.
- What a provider makes names the version of the provider that it is written for. Another version leaves everything as
  it is.
- The files lock the release that makes the declaration. A command of another release runs `nix run .#locket` instead
  of itself.
- These keep their layout from one release to the next: the envelope, the protocol between kernels
  (`locket/kernel/8`), the interfaces of `core/locket/wit` that a kernel answers, and what is on the hosts' disks. What
  is new goes into the JSON. Only behind the 64 bytes of the envelope's signature may a later release put another one,
  which this one passes over.
- What a controller is told, and what it answers for a diff, is JSON by the same rule. So a provider that was built with
  an earlier release still works.

## The kernel

`locketd` runs the components that its host's system has, except those that the newest declaration places on other
hosts alone. It carries each call from a caller to the component that answers, on its host or on another. After a
switch it reads the system's components again. Its status names the version of each: the store path of its file.

**Who may call.** `Routes::admits` decides that, at both ends of a call, and the call lasts as long as it is admitted.
For a component of its own host the kernel goes by what the host has: the world in the component's file, or its own if
the component is native. For one of another host it goes by the declaration. Topics are the one other permission: a
component has those that `locket.components` gives it (`Declaration::owns`).

**Components.** A component is WebAssembly against WASI 0.3: one long-lived instance per host, in bounded memory. A
new version takes over once it runs. One that traps is started again after a wait. A component keeps nothing in memory
that it could not compute from events again. An interface passes values and at most one stream each way, and never a
resource of WebAssembly.

Three components are native: the kernel itself, `database` and `unsafe`. They answer before there is a declaration, or
could not keep their guarantee otherwise.

**Programs on the host** call through the socket `/var/run/locket.sock`. The operating system says which user runs the
program, so no user has a key. The kernel opens what is sealed to its host for a user of that host alone. That grants
nothing new: whoever can deploy can read every secret, by deploying a module that prints it.

**Errors** are `retry`, which may pass later, or `reject`, which does not pass for this declaration. A caller that
needs a deadline sets it.

| A world imports | Who answers |
|---|---|
| `wasi:clocks`, `wasi:random` | the kernel |
| `wasi:cli`, whose environment has the component's settings | the kernel |
| `wasi:filesystem`, for the component's own folder | the kernel |
| `wasi:sockets`, on the network of the host | the kernel. A diff names each component that begins to import it |
| `wasi:http/client` | `proxy`: any site over HTTPS, and no local address |
| `locket:key/{derive, open}` | the kernel, for the component's own name |
| `locket:kernel/{host, deploy}` | the kernel of the component's host |
| `locket:database/{read, write}` | `database` |
| `locket:programs/unsafe` | `unsafe` on the component's host: any program, as `root`, with the host's disk at `/` |
| any other interface | the component that exports it |

**Logins.** `locket run` calls `locket:programs/login`. It is admitted while the host lists the user. `unsafe` opens a
terminal and runs the host's own login on it, so what the user leaves running outlives the terminal. The locket's key
logs in as `root`, on a host with any declaration or none. That, and handing over a declaration, is all that the key
can do.

## The database

The database is a log of events. It is not a database for an app's tables. It uses SlateDB, and stores the log in
`log/<locket>/` of the storage and the files that events carry in `files/<locket>/<id>`. The storage is a bucket or a
folder, and the same code writes both.

A process opens the log that is there, or begins one. The process that opened it last has it. If anything fails, it
closes the log, waits, and opens it again.

- `append` writes a batch of events, all or none. The writer gives it an id, and sends it again until it is answered.
  An id that is known is not written twice.
- `store` stores a file, which an event then names.
- `next` returns a page of events: from the start, from the newest of each key, or after a position, where it waits up
  to a minute.
- `file` streams a file from any byte on, and checks it against its hash. So a transfer that breaks continues where it
  stopped.
- A table is computed from pages, by one type everywhere (`Topic`, in `core/locket`).

Positions are 1, 2, 3 and so on. A reader after a position that the log has not reached is refused, and starts anew.

A kernel keeps the newest events that its host's components read on its disk, and answers `newest` from there when the
database does not answer. So no component keeps a copy, and none waits for the database to act on what it knew.

Each event of `locket.*` has one writer: the kernel for the first two topics below, a controller for its own resources,
`proxy` for the certificates, and the component that switches a host for its failures and backups. Any other component
that has the topic only reads it. The newest event of a key stays, and the topic says how long an older one does.

These events are JSON, and grow as the declaration does: a new field is optional, and who does not know it passes over
it. Any other change gives the topic a new major version. An event may come from a later release, so the database checks
who writes it, and not what it says. Whoever cannot read an event goes on as if it were not there.

What a program prints is not an event. It stays in the journal of its host. That a service failed is an event.

Locket assumes that the clocks of the hosts are synchronized, as by NTP. It corrects none.

| Topic | What it says |
|---|---|
| `locket.declaration.v2` | Who deployed what |
| `locket.status.v2` | What a host's kernel runs, and its addresses |
| `locket.resource.v2` | How a controller last found a resource, and what it does about it |
| `locket.certificate.v2` | A hostname's certificate |
| `locket.failure.v2` | Why a service failed, or that it runs again |
| `locket.backup.v2` | A backup of a host, with its size |

## Controllers

A controller is an ordinary component that makes resources: a build, a host's system, a secret on it, a machine, a DNS
record, a bucket or a repository. All of them run one loop, `controller::run`:

1. Follow the declaration, and ask the controller what it wants (`wanted`).
2. Read what there is (`find`).
3. Compare the two, in a pure function (`plan`).
4. Publish each change, and carry it out (`make`).
5. Look again, and every fifteen minutes, for what somebody else changed.

What fails for now is tried again. What is refused waits for a newer declaration, or until the resource is found to
have changed. The controller's own event, `settled` or `refused`, is what a deploy follows. For a declaration that is
not deployed (`locket:controller/look`) the controller finds and plans the same way, and makes and publishes nothing.

No controller waits for the database. The log gets a controller's events once the database answers.

| Controller | Runs on | Makes |
|---|---|---|
| `builder` | the host that the files name | Systems, one at a time, signed with a key derived for it |
| `nixos`, `nix-darwin` | each host | The host's system and its secrets. Both are the crate `system/system` |
| `cloudflare`, `github` | the builder's host | DNS records and zone settings; repositories |
| `google-cloud` | the builder's host | Machines, and the locket's bucket |
| `hypervisor` | each Mac that has a user | Virtual machines, as directories of the app Hypervisor. The app is on a Mac that a host is a guest of |

**Providers.** A provider of accounts is a component in a flake: its code, its world, and the options of an account
(`account.nix`). With a folder `accounts/<name>/` in the files it runs on the builder's host, and it alone gets the
token there. `<name>` is a provider of Locket's own, which says the same in `providers/<name>/provider.nix`, or else a
flake input. The declaration has what each provider is to make as one map of resources, whose settings only the
provider reads. What a controller needs to know of others, such as a host's address, it reads from their events
(`Facts`). The documentation of the crate `provider` is the guide to writing one, and `nix/templates/provider` a whole
example.

**What Locket may change.** Locket marks what it makes, in a field of the thing itself, such as a comment or a label.
A guest has the mark in its folder, in the file `.locket`. What has no mark is somebody else's: it is never changed
and never deleted, and it is refused where the files want it. The one exception is a repository that the files name,
which gets the mark.

**What is lost only by name.** Some things cannot be made again: a machine's disk, a repository, the locket's bucket.
A controller refuses to lose one that the deploy does not name with `--losing`.

**Accounts.** What is no longer in an account's files is deleted there. An account that the files no longer have is
left as it is, with all that was made in it. Its token stays valid until somebody revokes it.

**Builds.** A host copies its build from the builder by nix's own protocol, over a call, and the host's nix checks the
signature. A host of another platform than the builder's copies the derivation the same way, and builds its own
system.

**Switches.** A host keeps a new system once another host answers it, within ten minutes of its activation. Otherwise it
goes back. The program `locket-trial` does that on NixOS and on a Mac, beside `locketd`, which a switch may restart. It
writes each step down before it begins it. So whatever ends the program, it finds the switch when it starts again, and
goes back. A NixOS system that needs a restart is kept in the same way: systemd-boot counts the boots of its entry, and
falls back to the entry before. `locket-boot-check.service` alone decides whether a boot was good, and counts from the
start of `locketd`. Only the component of the new system, `nixos` or `nix-darwin`, says that another host has answered.
A host remembers the system that it kept, so a restart while the others are off needs nobody. A host that is alone in
its locket needs no answer.

**Machines.** A provider makes a machine from an image and a credential. There is one image per platform. The
controller writes the host's credential into the image as it copies it to the machine. The machine boots, joins, and
gets its system as at any change. A machine that would have to move, to another zone or platform, is refused. Its disk
goes only when its host leaves the files.

**The bucket.** The locket has one bucket, or a folder on a disk, as `storage` says, with folders for the log, for its
files and for the backups of each host. One key of Google's opens the bucket. It is sealed to the database and to each
host that backs up there. It opens all of the bucket, so a host that is taken can delete the log and all backups. The
versions that the bucket keeps bring them back. Locket never deletes a bucket. One that is no longer wanted stays,
with all that is in it.

## The proxy

`proxy` is the only component of Locket's own that opens sockets.

**On the host that `proxy` names**, it answers the internet:

- For an app, it ends TLS and calls the app's `wasi:http/handler`.
- For a module, it carries the connection to the module's host: with TLS ended, passed through, or untouched, and with
  a PROXY v2 header if the module wants the client's address.
- It orders each hostname's certificate over ACME, once the name resolves. A service that ends TLS itself gets the
  certificate as files.
- It decides who may use the locket's relay, through which hosts reach each other. The relay itself is a service of
  the same host (`nix/modules/relay.nix`).

**On every host**, it answers the `wasi:http/client` of the host's components. Programs that are not components reach
the internet as on any machine.

## The command

`locket` calls the `locketd` of its own machine, as the user who types it. Its commands are `diff`, `deploy`, `log`,
`run`, `seal`, `read`, `key` and `new`.

- `diff` prints how the declaration differs, and then what each controller would do. For what does not run yet, as on
  a new host, it has only the first. A controller that does not answer within 20 seconds, or cannot say all, is a
  warning. A refusal fails the diff.
- `deploy` does the same files again if something was refused or failed before, or if a controller finds something
  changed.
- `seal` keeps the readers of a file that is there. Without a path it seals the files again, as `deploy` does.
- `read` is the inverse of `seal`: it writes the secret to standard output, byte for byte, and nothing else.
- Only `key`, `new` and a deploy that adds a host need the locket's key. The command says so, and changes nothing
  without it.

| Exit code | |
|---|---|
| 0 | Done |
| 1 | Refused, or failed |
| 2 | Wrong usage |
| 75 | Some host does not run it yet |
| 130 | Interrupted |

`run` exits with the code of the program that it ran.

## The tree

```
bin/{locket, locketd, trial, launcher}
core/{identity, seal, schema, locket, net, kernel, database, unsafe, manifest, controller, provider, disk}
system/{builder, system, host}
providers/{cloudflare, github, google-cloud, hypervisor}
proxy
tests/{whole, simulation, guests}  nix/
```

`core` depends on no other folder, and no tool on another. `nix/tree.toml` lists what each crate may depend on, and
`nix/gate` checks it.

`bin/launcher` is what launchd runs on a Mac, so that macOS grants its permissions to one program that does not
change.

The interfaces are the WIT below `core/locket/wit`. What is signed, stored or sent is in `core/schema`. Components are
written against `core/locket`.

| Part | What it guarantees |
|---|---|
| `identity` | The same key and name always derive the same secret |
| `schema` | What outlives a release may grow. A release leaves out what it cannot read of a later one's |
| `manifest` | What `SPECIFICATION.md` says of the files |
| `net` | A message comes from the host whose key it carries, whole or not at all |
| `kernel` | A component runs in a sandbox, and calls only what its world imports |
| `database` | One order of all events. An event that was acknowledged survives a power cut. An append is stored once |
| `unsafe` | A program runs once, and its output and exit code come back whole. A login is exactly the user's own |
| `builder` | A build that is marked ready is complete, and is what was declared |
| `system`, `trial` | A host runs the declared system, or the one before it |
| `proxy` | Only declared hostnames are served, each with its own certificate |
| controllers of accounts and machines | What somebody else made is never changed, but for the exception above |
| `simulation` | The same seed gives the same run |
