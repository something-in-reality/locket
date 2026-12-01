# Architecture

Run your NixOS machines, your Mac and your service accounts from one declared directory.

belmont composes each host's system from the directory and activates the Mac's nix-darwin system
itself. `belmont apply` publishes the NixOS hosts' systems to a log; builders build what it
names; each host pulls its system and switches itself to it. `belmont exec` is `ssh` to any
host, over iroh.

This document is the design: the model, the code map, the invariants with the gates that hold
them, and what is left out on purpose. How each part behaves is its crate's rustdoc
(`cargo doc --no-deps --workspace`), and a fact a test pins is stated by that test.

## Intent

belmont is a platform for one person's infrastructure. One seed owns everything: the machines,
what they run, the accounts at outside services, and later the apps built on top. Everything is
declared in one directory and made so by one verb, and the log shows all of it in one place. It
is built for its owner, in public, and holds no feature its owner does not use.

Three measures decide a design, in this order:

1. **It fits in one head.** Few concepts, each a good abstraction; a change that adds a concept
   removes one where it can.
2. **A part can be changed alone.** Each crate has a deep interface, serves a consumer it was
   not written for, and is proven by its own tests.
3. **It reads like what it stands on.** nix's, NixOS's, iroh's, systemd's, OpenSSH's and Rust's
   names and shapes, used as their maintainers intend; no vocabulary of belmont's own.

State is derived, not stored: a system is a function of the declaration, a host is a function of
the log, and a decision is a function of the log's folds. A fold is the value a reader builds by
applying each record of a topic, one kind of record, in order, as an iterator's `fold` does.

## The model

### A declaration

The infrastructure directory holds one or more clusters, each `clusters/<name>/cluster.toml`:

```toml
[cluster]
nixpkgs    = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin = "github:nix-darwin/nix-darwin"
belmont    = "github:something-in-reality/belmont"

[roles]
log     = "dev"
object  = ["dev"]
builder = ["dev"]

[hosts.laptop]
system  = "aarch64-darwin"
modules = ["apps", "dev", "shell"]
users   = ["dyl"]

[hosts.dev]
hypervisor = "laptop"
memory     = "12GiB"
disk       = "64GiB"
shares     = ["code", "notes"]
modules    = ["dev", "shell"]
users      = ["dyl"]
```

- A host's `system` is its platform, and the platform decides its class: `nixos` on Linux,
  `darwin` on a Mac. A host imports `hosts/default`, the files of `hosts/<class>/`,
  `hosts/<class>/<name>/`, each module of `modules/` it lists, and each user of `users/` it
  lists. Each `.nix` file is `{ inputs?; nixos?; darwin?; }`. A directory whose only `.nix` file
  is `default.nix` is one module, imported as the directory; any other is a set of modules, and
  `hosts/<class>/` always is, since its directories are hosts'. A `home/` directory holds files
  placed in each user's home; a `.secret` file is sealed.
- Roles name NixOS hosts: `log` one host, `object` a set, `builder` an ordered list.
- `cluster.lock`, beside it, pins the cluster's id, the log's host and the relay, and records
  each host's `system.stateVersion`. The first lock writes it; a declaration that moves the log
  or the relay is refused. `build`, once nix has locked the flake, evaluates the newest state
  version of each class a host new to `cluster.lock` is of (nixpkgs' `lib.trivial.release`,
  nix-darwin's `system.maxStateVersion`) and hands it to `Declaration::record`, which writes it;
  a recorded host keeps its value across pin updates, and a host the declaration drops leaves
  the file. compose sets `system.stateVersion` from it on both classes.
- Membership: each host's configuration carries the cluster's name and the `[cluster]` table of
  `cluster.lock` (`declaration::Membership`, all public), which its system installs at
  `/etc/belmont/cluster.toml` on both classes. The reaching verbs, `exec`, `proxy`, `status` and
  `read`, read the cluster from the infrastructure directory they run in, else from that file;
  the declaring verbs read the directory alone.
- `declaration` is the one reader of a declaration: it parses `cluster.toml`, walks the tree,
  and seals each secret again for the hosts that read it, and spawns no process. `build` derives
  the cluster's `flake.nix` (the inputs `[cluster]` and the modules state), has nix lock it, and
  evaluates each host through one expression, `lib.compose`. Rust passes each host's
  configuration to nix as TOML, typed by the option tree `options.belmont`: Rust decides what the
  declaration states (the class, the imports, each managed file as its owner and its path below
  the owner's home); nix decides what a system holds (users' homes and groups, a guest's share
  tags and MAC address). hjem places the managed files, each replacing a file already at its
  path. Each system's toplevel links `configuration.json`: the configuration it was composed
  from, its inputs' revisions and its sources' store paths, which `plan` compares between the
  applied system and the new one to say what changes (`build::SystemConfiguration`).
- A declaration is evaluated once, by the `belmont` that applies it. What leaves that machine is
  derivations.

### Hosts, the Mac and its guests

- A **NixOS host** has an id and a credential, holds roles, is named by the topology, and runs
  one process, `belmont daemon`. The topology is the hosts' names, ids and roles, which each
  `Declaration` record holds: who may do what.
- A **darwin host** is a Mac, a workstation. belmont composes its nix-darwin system (programs,
  settings, home files, a launchd daemon per guest) and activates it on the Mac, as
  `darwin-rebuild switch` does. It has no credential or role and is in no topology; its seed
  derives from the root seed the Mac holds. Its process, `belmont daemon <host>`, a launchd
  daemon run as the Mac's primary user, `system.primaryUser`, serves exec alone, logging in that
  user, under the endpoint key its seed derives; it follows no log and switches nothing. The Mac is the darwin host its host name names, and `belmont apply` alone makes it
  that host: on a Mac whose name names no host it asks, at a terminal, whether to take the Mac
  for the one darwin host declared; without a terminal the machines are left as they are.
- A host that states `hypervisor`, `memory` and `disk` is a **guest**: a NixOS virtual machine
  on that Mac, which runs it as a launchd daemon running vfkit as the Mac's primary user, booting
  the guest's disk once it exists; the guest's directory, `/var/lib/belmont/guests/<name>`, and
  every file the guest writes on the Mac are that user's. `shares` are folders of that user's
  home, which the guest carries and mounts each at the same path relative to home: the Mac's
  `~/code` is the guest's `~/code`. `nix/shares.nix` states each share's path and tag.
- **Enrolment** is a disk. `belmont build <host>` writes a NixOS host's image with its credential,
  or a guest's disk on its hypervisor. `belmont apply` on a Mac brings up each absent guest
  itself, on a temporary Linux builder (nixpkgs' `darwin.linux-builder`) when nix on the Mac
  builds nothing for Linux. A new host boots the base image of its platform and converges, that
  is, switches to the system the newest `Declaration` names once its builder has built it; the
  log's host, an object host and a builder of its own system boot their own image.
- **The first `apply`** on a Mac takes each step whose result is absent, and a later one takes
  none. It prints the whole plan, asks every question, and only then changes the machine, so a
  declined question has changed nothing.
  - The seed: with no seed at its path and no `cluster.lock`, `apply` creates the root seed;
    `plan` creates none and names `belmont seed`. With a `cluster.lock` and no seed it
    refuses: the cluster is under another seed.
  - The plan: `flake.nix` and `flake.lock` beside `cluster.toml` hold the cluster's inputs as nix
    locks them, and `cluster.lock` the cluster's id, the log's host, the relay and each host's
    state version. The guest that holds the log does not exist yet, so the plan says the log did
    not answer and plans every host as new.
  - The Mac: sudo sets the system profile and runs the system's `activate`, as `darwin-rebuild
    switch` does, their output written to `~/Library/Caches/belmont/<cluster>/switch.log`,
    asking for the user's password this once, before the live lines start: the system installs a sudoers rule
    that lets the primary user run exactly those two commands, `nix::System::switch_commands`, as
    root without one. The system sets the Mac's host name, creates each guest's directory, owned by
    the Mac's primary user, and runs for each guest, as that user, a launchd daemon that boots the
    guest's disk once it exists.
  - The guest's disk: `apply` builds the guest's image and writes it to
    `/var/lib/belmont/guests/<name>/disk.raw`. When nix on the Mac builds no Linux, it runs
    nixpkgs' `darwin.linux-builder` from the cluster's nixpkgs, 6 GiB, 6 cores and a 40 GiB disk,
    as the user, with its disk in `~/Library/Caches/belmont/linux-builder` and a key the root seed
    derives, and stops it once the images are built. A failed bring-up keeps that directory, so
    the next `apply` starts the builder with the store it had; one that ends with every guest
    answering deletes it.
  - The cluster: it waits until each new guest answers, reads the log again, then publishes as
    every later `apply` does.

### Identity and secrets

- One root seed derives every key: `Seed<Root>` → `Seed<Cluster>` → `Seed<Host>`, each a BLAKE3
  derivation by name. A seed's id is the public half of its ed25519 endpoint key. A host's seed
  derives its endpoint key, its sealing key and its SSH keys; the root seed derives the Linux
  builder's key. Every persistent key derives; a `belmont` process binds a fresh endpoint key
  for each run, which the cluster's key signs.
- A NixOS host's credential holds its seed and the ids it boots with, on its ESP at
  `/boot/belmont`, which systemd hands the unit with `LoadCredential=`. `belmont build` writes it
  once; it is trusted as read, as an SSH host key is.
- Every endpoint binds with one iroh preset, `protocol::Relay`: n0's relays, or the cluster's
  declared relay alone. A host admits the hosts the newest `Declaration` names and any `belmont`
  process that presents the cluster key's signature over its endpoint id, and closes every other
  connection.
- `belmont secret` seals a file under the root seed. `declaration` rekeys it under each reading
  host's seed. A NixOS host's rekeyed secrets are part of its system; its process opens them into
  a new directory on `/run` and swaps one link to it. A darwin host's are written into place by
  `belmont apply` on the Mac, mode 0600.

### The log and its records

The log is one totally ordered store of records, on the log's host, reached over iroh (irpc,
postcard, fjall). Each record is under a topic, the name of its kind: `declaration`, `deploy`,
`status` or `diagnostic`. Hosts act on records alone. Of two `apply` runs at once, the second's
conditional append is refused, and it publishes nothing. There is one way to write a topic, `Writer::append`, and one way to read it,
`Log::fold`. The author of a record is the authenticated connection that appended it; records
carry no signatures. `Writer::after` makes an append conditional on the topic's newest record,
as Kubernetes' `resourceVersion` does. Appends are at least once, so every fold is idempotent.

| Record | Topic | Written by | Holds |
|---|---|---|---|
| `Declaration` | `declaration` | a `belmont` the cluster's key signed | the topology, and each host's `Build`: its derivation, its closure, its builder |
| `Deploy` | `deploy` | the builders | one build's result: the system's closure, or the error |
| `Status` | `status` | every host | the system it runs or failed to switch to, and the belmont it runs |
| `Diagnostic` | `diagnostic` | every host | one journal entry of belmont's units |

- The newest `Declaration` is the cluster's declaration, and its topology the one source of who
  may do what. One rule in `protocol` decides who writes a topic: `deploy` the builders, `status`
  and `diagnostic` every host, and every other topic a signed `belmont` and the hosts the
  topology states for it; no host writes `declaration`. A payload defined outside `protocol` is
  therefore written through a host's log with no change to `protocol`.
- Every persisted value is an `identity::Format`: a version, then postcard, decoded only from its
  canonical bytes. A belmont reads each format at its own version alone. Each host's `Status`
  reports the belmont it runs, for the day a format first changes.
- A fold skips a record it cannot read and logs it at `error`, so one bad record stops no host.
- Every decision over the log is a method of `protocol::Folds`, the view of the newest
  `Declaration` with the `deploy` and `status` folds: a host's target, the `Status` it owes, what
  a builder has left to build, the closures a store keeps, and what `apply` plans and reports.
  Decisions read time only from records, so a recorded log replays to the same decisions.
- Diagnostics are records: each host forwards the journal of its belmont units to the
  `diagnostic` topic, and `belmont read diagnostic --follow` is the cluster's journal.

### Deploy by pull

1. `belmont apply`'s machines section is three typed steps. The **plan** reads and decides
   everything and changes nothing: it evaluates each host's system to its derivation and prints
   one line per host against the newest `Declaration`; `belmont plan` ends there. The
   **answers** ask every question once, at a terminal.
   **Publish** then switches the Mac, brings up absent guests, appends the `Declaration`
   conditional on the one the plan read, serves each derivation's closure until an object host
   holds it, and reports each host's build and switch as the records arrive.
2. Each builder follows the `declaration` topic, installs the derivation closure of each host
   assigned to it, builds the system, adds the system's closure to its blob store, and appends
   a `Deploy`.
3. Each host, once a successful `Deploy` holds its target's system and no failed `Status` for
   that system is newer, installs the system's closure, switches to it, and appends a `Status`.

A closure is one iroh-blobs hash sequence: a metadata blob, then one NAR per store path. Blobs are
pulled, never pushed, and BLAKE3 verifies each as it streams. Object hosts keep the closures the
folds name; each consumer of a blob store holds its own tags under its own `object::Prefix`, and
iroh-blobs' collector takes the rest.

### The switch

A switch tries, then commits. The process records a trial in its state directory and starts
`belmont switch` as a transient systemd unit, which activates the target as
`switch-to-configuration test` does and reloads the process. Once the process has folded the log
while running the target, it confirms the trial, and the unit commits: the system profile and the
boot entry. Otherwise the unit activates the system that ran before, and the host appends a
failed `Status`. The profile and the boot menu hold only committed systems. A system that fails
at boot is left by systemd-boot's boot counting: `boot-complete.target` requires a check that
belmont serves, whose failure reboots into the generation before.

### Exec over iroh

`belmont exec [USER@]HOST` is OpenSSH's `ssh`, with `belmont proxy` as its `ProxyCommand`;
plain `ssh` does the same with `Include ~/.ssh/belmont/*/config`. Each stream of exec's ALPN on a
host is one `sshd -i`. The OpenSSH that runs is the one in belmont's closure, configured from the
store, and no sshd listens on a port. Both SSH keys of a host derive from its seed, so a client
holding the root seed knows each host's key by its name, and exec reaches nothing but the host it
names. exec's configuration holds one directory per host, each a function of the host's name:
the host it reaches, the NixOS hosts the infrastructure directory declares when exec runs in
one, and each host it holds already; its `ProxyCommand` carries `-C` only when exec ran in the
directory. A user's sessions on a host share one connection, as OpenSSH's `ControlMaster` shares
it: the first runs the proxy, each later one is a channel on it, and it closes ten minutes after
the last ends. A NixOS host's sshd runs as root and logs in root and the host's users; a Mac's
runs as its primary user and logs in that user alone, so `root@` a Mac is refused.

The seed admits a shell as the primary user on the Mac, and that user switches the Mac's system
without a password, so the seed is root on the Mac as it is on a NixOS host. The sudoers rule
permits setting the system profile to any store path and running any store path's `activate`,
and that user can add any store path: it holds root by intent, and `belmont exec laptop --
belmont -C <directory> apply` changes the Mac from any machine of the cluster as `apply` on the
Mac does.

### Services

The owner's accounts at outside services are declared in `services/`, at the infrastructure directory's
root, apart from every cluster. A provider is the company whose API holds an account, named as
OpenTofu names it: `cloudflare`, `github`, `resend`, and `google-workspace` (OpenTofu's
`googleworkspace`); an account is the owner's zone, organisation or domain there.
`services/<provider>/` holds the provider's sealed `token.secret` and one directory per account:
`default.toml` for the account's own settings, and one `<name>.toml` per resource in it. Only
`belmont apply` opens a token; no host holds one.

belmont keeps no record of them. `apply`'s services section, which needs the root seed and
`services/` alone, reads what each account holds and compares it with what is declared, each
resource identified by its kind and name: declared and agreeing, nothing; differing, an update,
each field shown as held and declared; declared and not held, a creation; held and not
declared, listed as undeclared. A DNS record is named by its type, name and content, and by
its type and name alone where the zone declares at most one and holds at most one of its type
there, its content then a field: a changed content is an update. A field a kind defaults (a DNS record's automatic TTL,
unproxied) is declared where the file leaves it out. A removal, a replacement (a field only a new object takes) and a
change that destroys, discloses or grants something (a repository's visibility, a Workspace
user's suspension; a role that rises, `kind::Asked::Rise`, created or changed) are asked by name, at the terminal, printed by `belmont plan`, and otherwise left as
held; without a terminal the resource's line says `left`. An element of a set, a
Workspace alias or group member (by role: `members`, `owners`, `managers`), is a resource of its own, so one held and not declared is
undeclared like any other. A name two held objects share is failed, both are left alone, and
that kind makes no change in its account. A new resource whose fields an undeclared one of its
kind holds is noted as a possible rename, and what a provider's answers hold that belmont's
types do not read (`serde_ignored`) is noted once per provider; a provider's own notes of an
account or a resource (`Listing::notes`) join them in `Plan::notes`. A resource whose own read
fails (`Listing::failed`) is failed, and the rest of its account is planned. A repository is
archived and a Workspace user suspended, never deleted; each question names the removal by its
kind's verb (`kind::Removal`). A kind states which declared fields it compares
(`kind::Kind::compared`): an archived repository, read-only on GitHub, compares `archived`
alone. A declared field the provider's answer lacks is noted and neither compared nor sent. The pass plans again first and makes only a change still as
shown; one that differs is left and named, and an agreed removal whose object is gone is
absent already. The changes run account by account, in one order, through one trait,
`Provider` (`read`, `create`, `update`, `delete`), each within one time limit past which its
outcome is unknown; `create` and `update` return the object as the provider then holds it, and
an object under a name its declaration does not find, a field sent that it does not hold, or a
field not sent that no longer holds its value, as the kind compares them, fails the change. A
removal the provider answers absent is done once a read of its account no longer finds it;
still held, the removal fails with the provider's answer. Every
request goes through `http::retry`: a rate limit is waited out as the provider asks, within a
budget, and reported as rate limited past it; a token's writes keep the gap its provider states
(GitHub's second). A write under an object just made is sent again while the provider answers
it absent or not yet shown (`http::found`, `http::settled`, `Api::unsettled`: Google's 412),
as `http::SETTLING` waits. Each kind states its rules once, as a `kind::Info`. A failure stops its own
account; a failed or interrupted run is recovered by planning again. The machines and services sections of `apply` are
independent: either may fail and the other runs. Google Workspace's calls act as a user by
domain-wide delegation: each token is a JWT bearer grant whose subject is the administrator or,
for a user's send-as addresses, the user.

## Tests

`nix develop` gives the toolchain, and `nix fmt` formats the tree. `nix flake check` is the gate
at every commit: formatting, clippy with warnings denied, the tests, the doc tests, the package
and the composed system of the platform, the base system on Linux and the test darwin host on a
Mac. A test the build sandbox cannot run is `#[ignore]`d with what it needs, and `cargo nextest
run --workspace --run-ignored only`, in `nix develop` on Linux, runs those: the tests that use
the machine's nix daemon, systemd's journal or a login shell.

`nix build .#belmont.tests.cluster` is the cluster test, at every merge: a NixOS test, held as
nixpkgs holds a package's tests, outside the checks. It needs x86_64 Linux with KVM and no
network, and its log holds each checkpoint's time and every guest's console.
`.#belmont.tests.cluster.driverInteractive` builds the driver that runs it by hand. It boots two
x86_64 guests from belmont's own images, on a network with no route out that holds a relay and a
binary cache, and drives them through `belmont`: the images; the first boot; a plan, publish and
deploy, interrupted while a host is pending; a secret read on a host; a second host found
through the relay and converging from the base image over a direct path; commands and a login
shell over ssh as a user and as root; a planned change converging; a secret's change; two broken
systems reported failed, switched back and tried once, each in the diagnostics; reboots; a
host's state directory emptied; a crash during a switch; and the boot loader falling back from a
system that fails at boot.

The cluster test targets x86_64. aarch64-darwin with an aarch64 NixOS guest is the configuration
run for real, by hand. Not yet exercised: NAT between hosts and a connection that stays on the
relay, TLS to the relay, n0's relays, the public cache, several builders, physical machines, and
a belmont locked by revision.

## Code map

In dependency order; `deny.toml` holds it.

```
crates/identity/     seeds, ids, names, sealing, the credential, the persisted Format, a file written whole
crates/exec/         OpenSSH over iroh: the keys a seed derives, sshd per stream, ssh's configuration
crates/nix/          the nix daemon's protocol, evaluation, flakes, profiles, the system's links and a Mac's switch
crates/log/          the log's client (writer and fold) and, under `server`, its server on fjall
crates/object/       the blob store over iroh-blobs: fetch, per-consumer tags, pull only
crates/protocol/     the records, the topology, admission, the relay preset, the folds and decisions
crates/provision/    services/: the accounts, the plan and its questions, the pass, each provider
crates/closure/      a nix closure as a hash sequence: added from nix's store, installed into it
crates/declaration/  the declaration: cluster.toml, the tree walk, cluster.lock, secrets, services/
crates/build/        the cluster's flake, evaluation, each host's configuration, images and disks
crates/daemon/       `belmont daemon` and `belmont switch`: a NixOS host's process (Linux)
bin/belmont/         the one program: the verbs (`plan` and `apply`, `update`, `status`, ...), the
                     settings that find the infrastructure directory and the cluster, the terminal's
                     questions, the layout of what it prints and its live lines, the Mac
                     (`darwin`, `bootstrap`,
                     `linux_builder`), and the dispatch to `daemon`
nix/                 lib.compose, options.belmont, the NixOS and darwin modules, the cluster test
tests/cluster/       the cluster test's infrastructure directory
```

Each crate's `lib.rs` says what it is and what it exports. `object` depends on no crate of the
workspace and `exec` on `identity` alone; `closure` is where `object` and `nix` meet.

## Invariants

Each is held by a gate of `nix flake check`, named by path, so the change that breaks it fails.

- **Dependencies point one way.** `deny.toml`: each crate names the crates that may depend on
  it, and `cargo deny check bans --deny unused-wrapper` fails on any other edge.
- **A running host reads no declaration.** `deny.toml`: neither `declaration`, `build` nor
  `provision` names `daemon` as a dependent.
- **An external tool has one owner.** `clippy.toml`'s `disallowed-methods` refuses
  `Command::new` workspace-wide; each permitted site carries
  ``#[expect(clippy::disallowed_methods, reason = "spawns `<program>`, which <owner> owns")]``, so a
  new spawn fails the build and so does a site that stops spawning. The owners: nix's programs,
  `nix`; OpenSSH, `exec`; systemd's, the daemon's `systemd` module; `sudo` and the Linux builder,
  the binary's `darwin` and `linux_builder`. The `clippy-toml` check refuses a crate's
  `clippy.toml` that drops a rule of the root's.
- **Only `belmont apply` opens a provider's token.** `clippy.toml` disallows `declaration::services`
  everywhere else.
- **Decisions are pure.** `crates/protocol/clippy.toml` refuses the four `now()` reads in
  `protocol`; `crates/protocol/tests/replay.rs` replays a recorded log through the decisions.
- **Illegal states do not compile.** Each `crates/*/tests/ui` case is a program `trybuild`
  holds to the compiler's refusal.
- **An export has a caller.** `nix/exports.py` (Linux) fails on an export no other crate uses
  unless `nix/exports.allowed` lists it with its reason.
- **A persisted value has one encoding.** `crates/protocol/tests/golden.rs` and each format's
  known-answer test pin the bytes; `Format::decode` refuses any other.
- **Failures are records.** The log client's and the daemon's tests that a silent log, a bad
  record, a failed trial and a lost cursor each end as a record or a warning; the cluster test's
  last checkpoint, `quiet` in `nix/tests/cluster.py`, holds the `diagnostic` topic to the
  warnings its checkpoints cause.
- **Derived, not stored.** `out_links_are_those_of_the_hosts_the_newest_declaration_assigns`
  (`crates/daemon/src/tasks/builder.rs`), and the cluster test's `wipe` checkpoint, which empties
  each host's state directory and holds the cluster to what it had.
- **Lints.** clippy runs with warnings denied; `unsafe_code` is forbidden.

The gate is `nix flake check` at every commit. The cluster test, `nix build
.#belmont.tests.cluster`, boots two guests from belmont's own images on a network with a relay
and a binary cache and no route out, and runs at every merge.

## The fourteen tests

The owner's tests of the design, each with what holds it.

| # | Test | Held by |
|---|---|---|
| 1 | A lower crate serves a consumer it was not written for | `object/tests/store.rs`; `log/tests/log.rs`'s topic `note`; `protocol/tests/admission.rs`'s `topic_the_declaration_states_is_written_through_a_hosts_log` |
| 2 | Dependencies point one way | `deny.toml` |
| 3 | A running host reads no declaration | `deny.toml`, for the crate `daemon` |
| 4 | An external tool has one owner | `clippy.toml`'s lint and each site's `#[expect]`, under the `clippy` check |
| 5 | One way to do each thing | review, with the export gate; known second route: `exec::proxy` takes an `EndpointId` where `log` takes an `Id<Host>` |
| 6 | Deep modules | review; the export gate refuses only an unused export |
| 7 | A crate is explained without its neighbour | each `lib.rs`, read on change |
| 8 | Illegal states do not compile | `crates/*/tests/ui`; others are refused by a constructor and a unit test |
| 9 | Standard shapes | `identity`'s `parse_and_try_from_agree`; clippy's `should_implement_trait`; review |
| 10 | Derived, not stored | the builder's out-link test and the cluster test's `wipe` |
| 11 | Decisions are pure | `protocol/tests/replay.rs` and `crates/protocol/clippy.toml` |
| 12 | Failures are records | the tests under "Failures are records" and the cluster test's `quiet` |
| 13 | A part can be deleted | `deny.toml` for `object` and `exec`; nothing for the builder, whose record and decisions are in `protocol` |
| 14 | The system fits on one page | the code map, read on change |

## Deliberately absent

- **Not built:** moving the log
  or the relay to another host; replication of the log; trial activation on macOS, which has
  none; git (the directory and its history are the owner's); tunables, until one is needed, then
  in `cluster.toml`.
- **Later**, each its own designed addition: embedded hosts; apps as WebAssembly components whose
  topics are typed by their WIT; an object host that keeps another consumer's content; whether
  built systems rest in the blob store or in nix stores alone.
- **Stored on purpose:** a host's journal cursor and a switch's trial, facts about the machine no
  record states (`crates/daemon/src/lib.rs` lists every path a host writes). A host runs
  `nix-env` to set its profile, as `nixos-rebuild` does, since the profile is nix's to write.
- **Trusted as read:** a credential, as an SSH host key is: whoever can write a host's ESP holds
  the host.

## Conventions

- **Types.** Parse, don't validate. Standard traits (`FromStr`, `Display`, `From`, `TryFrom`)
  over bespoke methods. A value is named for its type; two types of one name are told apart by
  path (`declaration::Declaration`, the opened directory; `protocol::Declaration`, the record).
- **Formats.** TOML for configuration, postcard on the wire and at rest, JSON only where nix
  speaks it.
- **Errors.** One `thiserror` enum per library crate: what was found, what was expected.
- **Tests.** A unit test where logic warrants one, an integration test per crate, a golden test
  for every persisted format and decision, and one cluster test. A test the sandbox cannot run is
  `#[ignore]`d with its reason and runs with `cargo nextest run --run-ignored only` on Linux.
- **Prose.** Comments state what code does, concisely and affirmatively, with no history.
- **Versions.** Conventional commits; one release semver, `version` in `nix/workspace.nix`, which the build passes as `BELMONT_VERSION` and `identity::VERSION` reads. Cargo's crate versions are `0.0.0`.
