# Architecture

belmont runs clusters of NixOS hosts from one declared directory, and composes and activates the
nix-darwin systems of the Macs that run them. You declare machines, `belmont apply` makes them
so, and `belmont exec` reaches them. A builder turns each
declaration into systems, a blob store holds what they are made of, a log records what every host
should run and does run, and each host moves itself to the system the log names. Hosts reach each
other over iroh, by name.

This document is the design. Crates are built to it.

## Intent

belmont is a platform for one person's infrastructure. One seed owns everything: the machines,
what they run, the data that follows their owner between them, the accounts at outside services,
and later the apps built on top. Everything is declared in one directory and made so by one
verb, and the log shows all of it in one place.

It is built for its owner, in public, and written so that someone else could understand it and
run it. It holds no feature its owner does not use.

Three measures decide a design, in this order:

1. **It fits in one head.** Few concepts, each a good abstraction; a change that adds a concept
   removes one where it can.
2. **A part can be changed alone.** Each crate has a deep interface, serves a consumer it was
   not written for, and is proven by its own tests.
3. **It reads like what it stands on.** nix's, NixOS's, iroh's and Rust's names and shapes,
   used as their maintainers intend; no vocabulary of belmont's own.

State is derived, not stored: a host is a function of the log, a system is a function of the
declaration, and a decision is a function of folds. Each component has one clear purpose, and a
feature that cannot be given one waits.

## The system

1. The infra directory declares a cluster: its hosts, the modules each imports, its managed
   files, its secrets and its roles. A NixOS host is a host of the cluster; a darwin host is a
   Mac, a workstation whose system belmont composes and activates, which holds no role and runs
   no belmont process.
2. One root seed derives every key: the cluster's and each host's.
3. `belmont apply` locks the cluster's flake, derives every id, seals each secret to the hosts that read
   it, evaluates every host to its derivation, and prints which hosts change. It appends a
   `Declaration` naming the cluster's topology and each NixOS host's derivation, provides each
   derivation's closure until an object host holds it, makes the provider changes its hosts
   imply, and then reports each build and each switch as its record arrives. On a Mac it also
   makes the Mac its darwin host: it writes the host's secrets and activates its system.
4. Each builder follows the `declaration` topic, installs the derivation of each host it builds
   for, builds it, adds the system's closure to its blob store, and appends one `Deploy` per
   host.
5. Object hosts are the durable blob stores: they keep the closures of derivations and systems.
6. The log is one totally ordered store of records on one host, reached over iroh.
7. Every NixOS host runs one belmont process, `belmont daemon`, on one endpoint, and boots an
   image carrying its credential. When the system the newest `Declaration` names for it is built
   and is not the one it runs, it installs the closure, tries the system, keeps it once it is
   confirmed, and appends `Status`.
8. `belmont exec` is OpenSSH's `ssh` to any NixOS host, over iroh: a command, or the user's
   login shell.

A running host understands records and derivations, and nothing else of a declaration. The files
of a declaration are read only by the `belmont` that applies it: a declaration is evaluated
once, where it is written.

## Identity

- Seeds form one hierarchy, `Seed<Root>` → `Seed<Cluster>` → `Seed<Host>`, each a BLAKE3
  derivation of its parent by name. Every seed has one id, `Id<L>`: the public half of its ed25519
  endpoint key, typed by level. `Seed::child` is the only derivation; no key is derived from a
  string. Each key derives under a context of its seed's level, so equal bytes read at another
  level hold other keys: a host's seed read as a root opens nothing sealed to the host.
- A seed's bytes leave `identity` only inside a credential or a newly created root seed file.
  A host holds its own seed. The root seed stays with whoever runs `belmont`.
- A host has one endpoint, iroh's standard: its process binds it under the key its seed derives
  and serves every protocol on it. A host's id is the one id that converts into an endpoint id,
  and `log::Log::new` takes the log's host's `Id<Host>`; the cluster's id verifies signatures
  and dials nothing.
- A host has one key, its `Id<Host>`: every record and every decision names a host by it. A
  host's name is in the topology, which gives each id its name, and where a person reads or
  writes one: `cluster.toml` and `lock`, what `belmont` prints, and a provider's resources. An
  endpoint id is the network's: what an endpoint dials and binds, a connection's remote and a
  record's author. No endpoint id converts into a host's: the topology is the one place an
  endpoint becomes a host, `Topology::host`, which answers nothing for an endpoint that is no
  host of it, and admission and `belmont read` ask it. A fold keeps each record's author as the
  log gives it and is read by a host's id, converted the one way the type allows.
- Sealing is `Seed::seal` and `Seed::open`: AES-256-SIV (RFC 5297) under a key the seed derives.
  Equal inputs seal to equal bytes. Associated data is a list of parts, which binds a sealed file
  to its source and destination.
- The credential holds the host seed, the cluster and host names, the cluster's id, the id of
  the log's host, and the cluster's relay when it declares one. It is everything a host knows
  before it reads the log. Minting one takes the root seed, because only the root derives a
  host's seed. A credential is trusted as read, as an SSH host key is: whoever can write a
  host's ESP holds that host.
- A credential is written once, when `belmont build` stamps its host's image, and no host
  rewrites it.
- A NixOS host's credential is a plain file at the root of its ESP, `/boot/belmont`, which the
  host's unit loads with `LoadCredential=`. The ESP mounts with `umask=0077`, and the credential
  never enters the nix store. A darwin host has no credential.
- A host admits two kinds of endpoint, and closes every other connection. It admits a host the
  newest `Declaration` names. And it admits a `belmont` process that holds the cluster's key:
  the process binds a fresh endpoint key, and on the admission protocol, which a host accepts
  from any endpoint, sends the cluster key's signature over belmont's context and its endpoint
  id. The host verifies the signature against the cluster id its credential holds and the
  connection's endpoint id, and the endpoint is admitted while that connection stays open. A
  process presents its signature to a host before its first connection to it, and again before
  a connection once that admission connection has closed.
- An admission connection that has presented no signature is bounded, as a QUIC server bounds
  its handshakes: the host closes it after five seconds, one endpoint holds 4 open, and the host
  256.
- Each host holds one `protocol::admission::Admission`: the newest `Declaration`'s topology and the
  processes whose signature it holds. The endpoint's hook and the log's service ask it, so each
  admits exactly what the other does; exec's connections are those the hook admits, and sshd
  authenticates each user.
- A `belmont` process admits the hosts its declaration names, so a blob store can fetch from it.
- Authorship is the authenticated connection. The log stamps each record's author from it, and a
  topic admits only its writers. Records carry no signatures. The log's host reaches its own log
  in process, `log::server::Server::client(&endpoint)`, and its endpoint's id is the author.
- Every endpoint of a cluster, a host's and a `belmont` process's, is bound with one iroh preset,
  `protocol::Relay`. A cluster that declares no relay runs on n0's relays and lookup. A cluster
  that declares one, `[cluster] relay`, gives every endpoint that relay alone: each endpoint's
  home relay is then known, so an endpoint's address is its id and the relay's URL, and the preset
  resolves every id to it with no lookup service. Two endpoints meet through the relay, exchange
  their addresses and move to a direct path, as with n0's.
- The relay is pinned as the log's host is. The first lock writes it into `cluster.lock`;
  `belmont` binds with the pinned relay and each credential holds it, since a host reaches the
  relay before it reads the log. A declaration that names another relay, adds one or removes
  one is refused by name, as a moved log is: every imaged host holds the pinned one, and moving
  a cluster's relay is not built.
- A relay's URL is `https` under a certificate of a public authority: iroh verifies a relay
  against the roots it embeds, and the host's own trust store is not read. Running the relay is
  the cluster owner's. nixpkgs packages `iroh-relay` and ships no NixOS module for it, so its
  unit, its certificate, its QUIC address discovery, by which a host behind NAT learns its
  public address, and its access control, without which it serves any endpoint, are modules of
  the host that runs it. No role names it.

## The declaration

- `cluster.toml` is the declaration. `cluster.lock` holds the identity the declaration is
  pinned to: the cluster's id, which holds the file to its root seed, and the id of the log's
  host and the cluster's relay, which the first lock pins and which every imaged host's
  credential holds. A host's id is derived from the seed wherever it is read.
  `lock::Declaration::open` reads both, writes `cluster.lock` when it changed, and returns one
  typed value, `lock::Declaration`; it spawns no process. Every verb opens its declaration
  through it. Rust reads the declaration and walks the tree; nix parses neither.

```toml
[cluster]
nixpkgs       = "github:NixOS/nixpkgs/nixos-unstable"
nix-darwin    = "github:nix-darwin/nix-darwin"
belmont       = "github:012-dev/belmont"
state-version = "26.11"
relay         = "https://relay.example.org"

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
shares     = ["code", "notes", ".config/belmont"]
modules    = ["dev", "shell"]
users      = ["dyl"]
```

- A host is `[hosts.<name>]`. Its `system` is its platform, in nix's spelling and values, and
  the platform decides its class, the module system's name for the modules a system evaluates:
  `nixos` on Linux, `darwin` on Darwin, a Mac that nix-darwin configures. A NixOS host is a host
  of the cluster: it has an id and a credential, holds roles, is named by the topology, and has
  a `Build` in the `Declaration`. A darwin host is a workstation: belmont composes its system, its
  modules, users, home files and the service that runs each of its guests, and activates it on
  the Mac; it has no id, credential, role or process and is in no topology. `lock::Declaration`
  holds each host as one `lock::Host`, whose `lock::Class` is the one place the classes differ:
  how the system is composed and activated.
- A host imports, in this order: `hosts/default`, the files of `hosts/<class>`,
  `hosts/<class>/<name>`, each bundle its `modules` lists, a directory of `modules/`, and each
  user its `users` lists, a directory of `users/`. The directories of `hosts/` apply by position,
  and one that is absent applies nothing; a bundle or a user without its directory is refused, as
  is a bundle's name holding `/`. Below `hosts/`, the directories are `default`, `darwin` and
  `nixos`; below `hosts/<class>/`, each directory is a declared host's of that class, and what
  applies to every host of the class is a file there; `hosts/default/` takes files and
  directories of any name. `lock` refuses any other directory, by path, naming the hosts declared,
  before it walks the tree; a plain file directly below `hosts/` or `modules/`, a `.DS_Store` or a
  `README.md`, imports nothing.
- An import is a set of modules: each fragment at its top, and each subdirectory, which is one
  module, imported as itself, when its only fragment is `default.nix`, and else a set of its own.
  A module states the packages it installs. A `home/` directory at any depth of an import holds
  files that land below the home of each user the host declares, and below its own user's for a
  `users/` import; a sealed file is a `.secret` in such a tree.
- A host that states `hypervisor`, `memory` and `disk`, all three, is a guest: a NixOS virtual
  machine on that host, a darwin host the cluster declares, with that memory, that disk and every
  core of its hypervisor. A guest states no `system`: it runs its hypervisor's architecture on Linux.
  A size is written as `bytesize` reads one, in binary units: `12GiB`. `shares` names folders
  below the home of each of the hypervisor's users, a path that may be nested or hidden, which the
  guest mounts at the same path; an absolute path, `..` and an empty entry are refused. The
  hypervisor's configuration names each of its guests with its memory, disk, shares, its users
  and the path of its disk, which the composition turns into the service that runs it, and the
  guest's configuration names its shares and its hypervisor's users. A host has one machine: an instance
  and a hypervisor are not stated together.
- On a darwin hypervisor each guest is a root launchd daemon running vfkit, which launchd starts
  once the guest's disk exists, `/var/lib/belmont/guests/<name>/disk.raw`, a path `build` defines
  and the hypervisor's configuration carries. The machine boots the disk through EFI, whose
  variables are created anew at each start, since the disk alone decides what boots; it has every
  core, the declared memory, Apple's NAT with a MAC derived from the guest's name, virtio-rng, its
  console in `console.log` beside the disk, and each share of each of the hypervisor's users'
  homes over virtio-fs, under a tag derived from its path (`nix/shares.nix`), which the guest
  mounts `nofail` at the same path, `/Users/<name>/<share>`. Before vfkit starts, a missing shared
  folder is created for its user and the disk grows to the declared size, and the guest's next
  boot grows the pool into it. Unloading the daemon asks the guest to power off through vfkit's
  REST interface, `vfkit.sock` beside the disk, and waits for vfkit to exit, up to launchd's
  `ExitTimeOut` of 120 s.
- A guest's disk is its enrolment: `belmont build <guest>`, run on the hypervisor, writes the
  guest's image to a temporary file in the guest's directory and renames it to `disk.raw`, so the
  daemon starts on a whole disk, and refuses when a disk is there. The hypervisor's activation
  creates the guest's directory, root's and the group `admin`'s, mode 0770, so an administrator
  writes a disk without root. `apply` writes no disk.

- A role held by one host is a string, and a role held by several is a list, so the file states
  each role's cardinality and the types hold it: `log` names one host, `object` names a set, and
  `builder` names an ordered list, each naming a host once. `protocol::Roles::new`,
  `Topology::new` and `Declaration::new` are the one constructor of each, which serde reads
  through: a role and a topic's writers name hosts of the topology, and a build is of a host of
  the topology by a builder its roles name. A role names a NixOS host; one naming a darwin host
  is refused.
- `[cluster] nixpkgs` is the flake reference of the nixpkgs every host builds from, and
  `[cluster] nix-darwin` that of the nix-darwin that composes the darwin hosts. A declaration
  with a darwin host names nix-darwin.
- A fragment states the flake inputs its modules read beside its modules,
  `inputs.<name> = "<flake reference>";`, and its modules receive `inputs.<name>`. One name holds
  one reference across the declaration, and a second is refused, naming both files.
- The cluster's inputs are a flake. `build::Cluster::new` derives `flake.nix` beside
  `cluster.toml`, holding inputs alone: `nixpkgs`, `nix-darwin`, `belmont`, and each input a
  fragment the hosts import states, which one evaluation of nix over the infra directory on disk
  reads. Every input's own input of the name of a cluster input follows the cluster's, where
  `flake.lock` shows the input declares it: a cluster input may follow those before it, and a
  fragment's input all three. nix locks it into `flake.lock` beside it, keeping every input the
  lock holds; when the lock nix writes shows other follows than the flake it locked, as for an
  input new to it, `flake.nix` is written and locked again; `belmont apply
  --update` is `nix flake update`, and `belmont apply --update <name>` locks the inputs it
  names. An input no fragment states any longer leaves `flake.nix`, and nix drops it from
  `flake.lock`. The files are written where nixd, `nix repl` and `nix flake` read them as any
  flake, and both reach the store as a tree of their own. Two evaluations of an unchanged
  directory by one belmont give the same systems.
- The cluster's `belmont` is the `belmont` that runs: `flake.nix` names it by its own locked
  reference, `[cluster] belmont` at its commit, or its source's store path when it was built from
  a tree without one. The `belmont` every system carries is therefore built from the belmont
  that evaluated its declaration, and a cluster moves to a newer belmont when a newer `belmont`
  applies it. `apply` and `build` derive and lock the flake; the other verbs read neither.
- A NixOS host's system is built by the first builder whose own platform is the host's, and when
  there is none by the first builder under emulation. The assignment is a function of the
  declaration, `build::builder`, which `apply` computes. A darwin host's system is built by the
  local nix of the Mac that activates it.
- Secrets are sealed at rest. `belmont secret` seals plaintext under the root seed with its source
  path as associated data. As `belmont` opens the declaration, it opens each secret a host reads
  and rekeys it: seals it again under that host's seed, with its source and its path below the
  home, `~/<path>`, as associated data. A NixOS host's rekeyed secret is part of its system and
  is kept nowhere else; equal inputs seal to equal bytes, so an unchanged secret leaves the
  system unchanged. The host's process opens its rekeyed secrets into a new directory held in
  memory, each at `<owner>/<path>`, owned by its user and that user's group as the system's
  account data states them and readable by no one else, and swaps one link to that directory, so
  a secret stays readable across a switch.
- A managed file is its owner, a user the host carries, and its path below the owner's home, and
  is hjem's file of that user, which hjem places below the home the system states for the user:
  a link to its copy in the nix store, or for a NixOS host's secret, to its opened secret below
  the link the process swaps. hjem's linker places the links, creates the directories on the way, moves a file
  it would replace aside, and removes a link infra no longer names: on NixOS through its systemd
  units at activation, on darwin through its launchd agent, which activation starts for each
  logged-in user. A file anywhere else is a module's, as `environment.etc` places one.
- On a darwin host a user's home is `/Users/<name>` (`nix/shares.nix`), and hjem requires infra to
  state `system.primaryUser`. Its secrets are rekeyed under its seed as a NixOS host's are and are
  none of its system's: `belmont apply` on the Mac, which holds the root seed and runs as the user
  who owns them, opens each and writes it below that user's home with mode 0600, the directories
  on the way 0700. A secret of another user is refused, and nothing is written.
- `belmont apply` reads the directory as it stands, leaving out what its ignore files exclude,
  and refuses a declaration that fails to parse, names a host that fails to evaluate, or names
  another host for the log than `cluster.lock` pins. It prints the plan, one line for each
  host: unchanged, changes, new, or removed, against the newest `Declaration` the log holds, or
  against nothing, saying so, when the log does not answer; each guest of the Mac whose disk is
  absent as new, a guest the Mac creates; and on a Mac a line for its darwin host against the
  system the Mac runs; then a line for each provider resource that is not unchanged, as
  "Providers" states. `--dry-run` stops there, having changed nothing.
- `apply` then asks every question before it changes anything: whether the Mac is the one darwin
  host its name does not name, and the provider questions "Providers" states. A declined question
  ends the run with nothing changed. The plan, its answers and the effects are three steps:
  asking consumes the plan into its answers, and answers alone publish, so no effect runs
  unasked.
- On a Mac, `apply` then makes the Mac its darwin host, as "A darwin host on its Mac" states, and
  prints its line: running, or failed with the error, which ends the run with nothing appended;
  then it brings up each guest whose disk is absent. When the log did not answer the plan, as on
  a first run, whose log lives in a guest yet to exist, `apply` reads it again now, and the
  providers wait for the next `apply` to plan them.
- When the log's host or every object host is unreachable, `apply` stops with an error and
  appends nothing. Otherwise it appends a `Declaration`, changed or not, and the newest
  supersedes the ones before it. The append names the `Declaration` the plan was computed
  against, and the log refuses it when a newer one exists, so of two `apply` runs at once the
  second is told and neither change is lost.
- `apply` then stays attached and prints, for each host, its build's result and its switch as the
  records arrive, and with a failed build nix's error from the `Deploy`, then the last lines its
  builder forwarded before the build's `Deploy`, of whichever of its units. It ends when every host that changed runs its declared system
  or has failed, or when nothing has been heard for ten minutes, longer than a host takes to fall
  back from a system that fails at boot, naming the hosts it still waits for. A record or a
  diagnostic from a host it waits for, or from that host's builder, is heard; it reads the
  `diagnostic` topic after its own `Declaration`. It exits non-zero when a build or a switch failed.
  An interrupt ends it and leaves the cluster converging, saying so. A `Declaration` stands whatever
  its builds do: who is in the cluster never waits on a build.
- Derivations are all that leaves the machine that applies. The directory, its history and its
  backup are its owner's, and belmont uses no git.
- belmont's behaviour is defaults in code. A tunable, once one is needed, is declared in
  `cluster.toml`. infra configures NixOS.

## Build

- A host's system is identified by its toplevel's store path. belmont computes no build hash.
- The chain is typed: `lock::Declaration` → `Cluster` → `Derivation<T>` → `System` or `Image`,
  each value made only by the step before it. A `System` is a host's of either class.
  - `build::Cluster::new` derives and locks the cluster's flake, and adds the infra directory
    the declaration was read with and the flake to the nix store. `belmont apply` and
    `belmont build` evaluate through it alike.
  - `Cluster` evaluates `system(host)`, of either class, and of a NixOS host `image(host)` and
    `base_image(platform)`, into a `nix::Derivation<T>`, whose `out_path` identifies the output
    before it is built.
  - `Derivation::build` realises the `T` through the daemon, building it unless the store holds
    it, and roots it at its out-link.
  - `Image::stamp` copies the image with the host's credential in its ESP.
  - A `System` comes from its derivation alone: `Derivation::build` returns the one it built,
    `System::from(&Derivation<System>)` the one a record's derivation names, and
    `System::from_link` the one a link names, as `System::CURRENT`, `/run/current-system`, names
    the system the machine runs. `Output::from_derivation` takes the derivation nix built, and
    `Derivation::new` is `nix`'s own; a test makes either through `nix::test_utils`, behind the
    `test-utils` feature. serde reads both from a record, so the chain holds in a process and
    each record is trusted as its author wrote it.
- A declaration is evaluated once, by the `belmont` that applies it: `belmont apply` evaluates each
  host's system to its derivation, which writes the derivation and every derivation and source
  it is built from into the local nix store. A builder evaluates nothing: it installs a host's
  derivation from its closure and builds it, as `nixos-rebuild --build-host` does. The
  `Declaration` record is the one contract between the belmont that applies and the belmonts
  that run.
- The flake exports the composition as `lib.compose host infra inputs`. Every evaluation goes
  through one constant expression, which reads the cluster's flake from the infra directory in the
  store with `builtins.getFlake` and applies its `belmont`'s `lib.compose` to its locked inputs. It reads infra one module at a time, each module's store copy less the `home/` trees below it, whose files have store copies of their own, so a change outside what a host
  imports leaves the host's store path unchanged. Evaluation is pure and refuses
  import-from-derivation.
- The host's platform decides its class, which the configuration states, and each class has its
  evaluator: nixpkgs' `nixos/lib/eval-config.nix` for `nixos`, and nix-darwin's `eval-config.nix`
  for `darwin`, given what nix-darwin's own flake states of a system evaluated from pinned
  sources. A fragment of infra is `{ inputs?; nixos?; darwin?; }`: a module for each class and
  its `inputs`; a host imports its class's, evaluated with the cluster's locked inputs as
  `inputs` in its arguments, and any other key is refused. The name, the platform, the package
  set, belmont's overlay and the `belmont` package every host carries are the same options in
  both classes (`nix/configuration.nix`).
- A darwin host's users are accounts the Mac has, and the composition states each one's home.
  nix-darwin's `system.stateVersion` is infra's to state, in a `darwin` module. A darwin system
  carries the belmont that evaluated it, which applies the next one.
- Both classes set `nixpkgs.flake.source` to the locked nixpkgs, as `lib.nixosSystem` and
  nix-darwin's flake do, so the registry and `NIX_PATH` name it.
- `services.belmont` is the NixOS host's process, and importing its module runs it as a systemd
  unit. A darwin system runs the guests `belmont.guests` lists and no process.
- Rust resolves one configuration per host of either class, `build::Configuration`, and passes
  it as TOML on standard input, which `lib.compose` reads with `builtins.fromTOML` as the value of
  the option tree `belmont`: the host's name, class and platform, the name of the `home/` trees,
  its modules, its users and the managed files that link to the store
  (`nix/configuration.nix`); of a NixOS host its state version, emulated systems, the hypervisor
  it runs on as a guest with that host's users and the folders it shares, and its `process` table
  (`nix/nixos/configuration.nix`); of a darwin host its guests (`nix/darwin/configuration.nix`).
  The module system checks each value against its option. Rust decides what the declaration
  states: the class, the imports, the files and their owners. Nix decides what a system holds:
  each user's home and group (`users.users`), the darwin homes, and the share tags and MAC
  addresses derived from names. A path both Rust and nix use is defined in one and passed to the
  other: a guest's disk is `build::disk`, which the hypervisor's configuration carries. The base
  system is the composition of a configuration without a host.
- The `process` table is `protocol::process::Process`, what the host's process acts on: the
  users exec runs as, the managed files that hold a secret, and the roles the host holds. Rust
  writes it, the host's module writes the table as it is into the closure as the process's
  `--config`, and the process reads it as the same type, so `belmont daemon` reads it through
  neither `lock` nor `build`. A change to a host's modules therefore leaves the process running.
  Nothing in a closure names the rest of the cluster: the topology reaches a host through the log, so adding
  a host rebuilds no other.
- NixOS hosts boot as NixOS machines: systemd-boot with boot counting keeps the newest generations on the
  ESP, and `boot-complete.target`, which systemd starts on a boot it counts, requires a check that
  `belmont.service` serves, as systemd's own `systemd-boot-check-no-failures.service` is a check
  before that target. A boot whose belmont process fails to serve fails the check, whose
  `FailureAction=` reboots the host, and systemd-boot returns to the generation before; a kernel
  that panics reboots after 10 s, and an initrd that fails panics it. The process of the generation
  booted in its place appends a failed `Status` for the system the profile names. A host that cannot
  reach the log stays up and retries. `nix.gc` collects old generations, so the ESP and `/nix` stay
  bounded.
- An image is a composed system's own `system.build.image`, from nixpkgs `image.repart`: an ESP
  holding systemd-boot and the system's generation, and one ext4 pool holding the closure and its
  nix database. Rust copies an image and writes only the credential into its ESP.
- The filesystem is a tmpfs root, the ESP at `/boot`, and the pool, which the initrd's
  systemd-repart grows to fill its disk. `/nix`, `/var`, `/home` and `/etc/machine-id` come from
  the pool.
- A NixOS host boots the base image for its architecture plus its credential, then converges. A host
  whose first closure no running host can build or provide boots its own image, which carries
  its closure: the log's host, an object host, and a builder that builds its own system.
  `belmont build <host>` decides which from the declaration, and builds through the local nix
  daemon and its remote builders.
- `nix` speaks to nix in two ways. `nix::Daemon` speaks nix's worker protocol to the daemon that
  holds the store, and every store operation goes through it. The `nix` command runs evaluation
  and locks the cluster's flake, in `belmont` alone. A host speaks only to its daemon, and its switch sets the
  system profile through `nix::Profile::set`, which runs `nix-env`, as `nixos-rebuild` does: of
  nix's programs a host needs `nix-env` and no other. A Mac's switch runs the same command,
  `Profile::set_command`, under `sudo`. The system's profile and links are `nix`'s:
  `Profile::SYSTEM`, `System::CURRENT` and `System::BOOTED`.

## A darwin host on its Mac

- A darwin host is the Mac the first label of its host name names, which its system sets
  (`networking.hostName`). `belmont build <host>` on a Mac makes it that host, whatever its name;
  `belmont apply` on a Mac whose name names no host, while one darwin host is declared, asks at
  the terminal whether the Mac is that host, naming both, and goes on only on yes; without a
  terminal it refuses, naming `belmont build <host>`. A Mac whose name names its host is never
  asked, and from its first activation `belmont apply` on the Mac finds its host by name. On any other machine no darwin host is found, and `apply` changes no Mac:
  changing the Mac from a NixOS host is not built.
- Both take one value, `darwin::Mac`, which holds the host and its seed, and refuses on any
  machine but a Mac before anything is evaluated; and its one path, `Mac::switch`, given the
  host's system. It first writes the host's secrets: each is the user's
  `belmont` runs as, opened with the host's seed, which the root seed derives, and written
  through a temporary file beside its destination with mode 0600. A secret of another user is
  refused before any is written. The destinations written are listed, one per line, in the
  user's `~/Library/Application Support/belmont/<cluster>/secrets`; each one that list holds and
  the declaration no longer names is removed before the rest is written, and a file the list does
  not hold is never removed. Then, when the system's derivation names another system than
  `/run/current-system`, it builds the system with the local nix daemon, rooted at an out-link
  while it activates, and runs, through `sudo -H`, what `darwin-rebuild switch` runs:
  `nix-env --profile /nix/var/nix/profiles/system --set <system>`, then `<system>/activate`.
  sudo asks for the user's password at the terminal. A failed activation is reported as
  `darwin-rebuild` reports it; macOS has no trial activation and no boot check.
- The Mac's system holds its users with their homes, its home files through hjem's launchd
  agent, belmont, and a launchd daemon for each guest. `belmont build <guest>` on the Mac writes a
  guest's disk, and launchd starts the guest once it is there.
- `belmont apply` on the Mac brings up each guest whose disk is absent once the plan is printed,
  its questions answered and the Mac switched, which creates the guests' directories and daemons
  (`bootstrap::guests`): it builds each guest's image and writes it as the guest's disk, as
  `belmont build <guest>` does, and waits until each guest answers on exec's protocol. A disk
  present skips all of it, and a dry run takes none of it.
- When nix on the Mac builds nothing for the guests' platform (`nix::Config`: its `system`,
  `extra-platforms` and the machines of `builders`), the images build on a Linux builder
  (`linux_builder`): nixpkgs' `darwin.linux-builder` of the cluster's nixpkgs, 6 GiB, 6 cores
  and a 40 GiB disk, run under QEMU as the user, its disk, key and runner in
  `~/Library/Caches/belmont/linux-builder`. The guest admits the ed25519 key the root seed
  derives (`Seed::ssh_builder_key`), written to that directory at each start, through the
  profile's `keys` share, a store path; nix
  trusts the profile's fixed host key, stated in the machines entry. The builds go over a
  daemon connection whose `builders` setting names that entry (`Daemon::set_options`, the
  worker protocol's `SetOptions`, which a trusted user's `--builders` sends), so nix's
  configuration is untouched. QEMU is stopped by its process id once the images are built; the
  directory is deleted once every guest answers and kept otherwise, so a retry starts warm.

## Closures and the blob store

- A blob store is iroh-blobs. `object::Store` is the one store a host runs, on disk, and the
  store a `belmont` process holds in memory while it publishes, each on its process's endpoint.
  It holds blobs and hash sequences and knows nothing of what they mean. It dereferences to
  iroh-blobs' own API, as iroh-blobs' stores do, through which a consumer adds bytes, a stream
  or a file, reads and exports a blob, and names content by iroh-blobs' hash. To that API
  `object` adds three things: `fetch`, a download through iroh-blobs' downloader, each provider
  in turn, that reads the content's sizes first and refuses what the disk lacks room for;
  `tag`, the tags of one consumer held exactly; and `await_completion`, the wait for a peer to
  hold content.
- The cluster's object hosts hold closures alone: the host's tags task is the one consumer that
  tags there. Any other consumer of `object` runs a store of its own.
- A closure is one consumer of the blob store, the `closure` crate, which holds what `object`
  and `nix` each leave out: the layout and the installation. A closure is one hash sequence: a
  metadata blob holding each store path's `nix::PathInfo`, references first, then one NAR blob
  per path. `closure::add` adds one to a blob store from nix's store, and `closure::install`
  adds one to nix's store through the daemon. A record names a closure by its hash,
  `protocol::Closure`, 32 plain bytes: `protocol` links no blob store, and `closure` alone reads
  the hash as a hash sequence, `closure::content`, where a store tags, fetches and awaits one. A declaration is published as the closure of each host's derivation: the derivations
  and sources a builder builds that system from. A system is published as the closure of its
  toplevel. Equal closures add as equal hash sequences, and closures that share a path share its
  blob.
- Blobs are pulled, never pushed: the store refuses a push request. A record's author provides
  each closure the record names until an object host holds it: `belmont apply` waits until one
  does, for 300 s, and a builder keeps what it built. A fetch that no provider sends any of, as
  one from an author not yet reached through its relay, is `object::Error::Unserved`: the host's
  tags task tries it again on its backoff and logs it at `debug` for those 300 s, and only then
  counts the fetch failed and warns of it, once. A `Declaration` whose closure no store holds is
  superseded by the next `apply`.
- A store tags a closure before it fetches it, and fetches from the cluster's other stores and
  from the author of the record that names it. BLAKE3 verifies every blob as it streams.
- The closures a store tags are one pure function of the folds and the topology, with no clock.
  An object host tags the newest declaration's closures, and for each host the topology names,
  the closure of its successful `Deploy` for that declaration. A builder tags the closures of the
  derivations the newest declaration assigns it, and the closures of those `Deploy`s it
  appended. iroh-blobs' collector takes every blob no tag names.
- Tags are per consumer. `Store::tag` holds exactly the content it is given under its caller's
  `object::Prefix`, and lists and removes no tag outside it. A prefix is one segment of a tag's
  name, non-empty and without `/`, which the type ends with `/`: an empty prefix or one that
  begins another's fails to parse, so no consumer names another's tags. The host's task that
  keeps closures tags under `closure/`.
- The process shuts its blob store down with its router, on SIGTERM and when a task fails. A
  store that was not shut down says so as it opens, which reaches the `diagnostic` topic, and
  reports no more of a closure than its files hold, so the host fetches the rest again.
- A host installs a closure only when its nix store lacks the closure's root. A host with a blob
  store fetches the closure into it and installs from it, holding the closure by a temporary
  tag from before the fetch until its last path is in the nix store, and streams from a
  provider what its own store fails to give; any other host streams each NAR from a provider
  into the daemon, each path a temporary root first. A NAR whose provider fails part way ends its
  stream, the daemon refuses it, and the installation continues on the same connection with the
  next provider at the paths the store lacks, as `nix copy` resumes. No host dials its own
  endpoint.

## The log

```rust
pub trait Payload: Format + Send + 'static {
    const TOPIC: &'static str;
}

impl Log {
    pub fn new(endpoint: Endpoint, log: Id<Host>) -> Log;
    pub fn after(&self, offset: Offset) -> Log;
    pub fn writer<T: Payload>(&self) -> Writer<T>;
    pub async fn fold<T: Payload, S: Default + Send + Sync + 'static>(
        &self,
        f: impl FnMut(&mut S, Record<T>) + Send + 'static,
    ) -> Result<watch::Receiver<S>>;
}

impl<T: Payload> Writer<T> {
    pub fn after(self, newest: Option<Offset>) -> Writer<T>;
    pub async fn append(&mut self, payload: &T) -> Result<Offset>;
    pub async fn append_all<'a>(
        &mut self,
        payloads: impl IntoIterator<Item = &'a T>,
    ) -> Vec<Result<Offset>>;
}

pub struct Record<T> {
    pub offset: Offset,
    pub time: Timestamp,
    pub author: EndpointId,
    pub payload: T,
}
```

- There is one way to write a topic and one way to read one. `writer` appends: `append` is
  `append_all` of one payload, and the payloads of one `append_all` reach the log together and
  are committed as a group. `fold` folds a
  topic's records into a state from the topic's first record, or for a log read after a record,
  `Log::after`, from the first record after it, resolves when it has folded the topic's
  history, and keeps the state current while a receiver is held; when the log is found
  empty again it folds from `S::default()`. Every reader is a fold: each decision, `belmont` and
  `belmont read` alike.
- Who may write a topic is decided when an append arrives, by the log's `Admission`.
- Every wait for the log's answer has one bound, `log::ANSWER`, 30 s: the time after which iroh
  gives up a relayed path that carries no traffic, so past it the transport itself counts the
  log's host lost. An append the log answers nothing to within it ends with an error, as does a
  fold that receives none of its topic's history, and the log may hold an append that ends so.
  `belmont` waits on the log through the client's bound alone and bounds each connection to
  another host by it, and a host's task bounds its wait for a fold to hold the record it
  appended. A fold that has resolved holds what it read and subscribes again
  for as long as it is held. A client logs at `warn` once the log has answered none of its
  writers and folds for the bound, once for each outage and naming the log's host, and at `info`
  when the log answers again, so the journal holds both and the forwarder appends them once it
  can.
  Its waits between subscriptions double up to the bound, and a record or the end of the topic's
  history resets them: a subscription the log opens and then ends, as one whose store fails to
  read the topic, counts as no answer.
- An append is authorized when it arrives: the log's service asks the host's `Admission` whether
  the author writes the topic. Appends are at least once, so the function of a fold that
  decides is idempotent under redelivery. `belmont read` is the one fold that is not: it prints
  the records the log holds, an append stored twice as the two records it is, and its function
  writes each line itself, so standard output paces the log's stream.
- A writer that names the topic's newest record it expects, `Writer::after`, appends
  conditionally, as Kubernetes refuses an update at a stale `resourceVersion`: the log stores the
  append only while that record is the topic's newest, and otherwise answers a conflict with the
  newest record's offset and stores nothing. Each stored append becomes the record the writer's
  next append expects, and a conditional append delivered again is answered with its offset.
- One global sequence of offsets spans every topic. The log holds every record.
- The service speaks irpc over iroh with postcard, on fjall, with group commit. Every admitted
  endpoint reads every topic. A read creates no storage.
- There are five records, each a `Format`:

| Record | Topic | Writers | Holds |
|---|---|---|---|
| `Declaration` | `declaration` | a `belmont` process the cluster's key signed | `topology` (the hosts, the roles and the writers of other topics), and by each host's id its `Build`: `derivation` (its `.drv` and the system it builds), `closure`, `builder` (its id) |
| `Deploy` | `deploy` | the builders | `host`, `declaration`, `result`: the system's `closure`, or the error |
| `Status` | `status` | every host | `system`, `result`, `belmont` |
| `Diagnostic` | `diagnostic` | every NixOS host | a journal entry: its unit, priority, time and message |
| `Provision` | `provision` | a `belmont` process the cluster's key signed | `resource` (account, kind, name), `action`, `outcome`: none while the provider is asked, then done with its id, refused, or unknown |

- A topic beyond these five is written by the hosts the newest `Declaration` states for it.
  The topology holds, for each `protocol::Topic`, the set of hosts that write it, as it holds
  the hosts of each role, and `lock` fills it from each feature of the declaration that owns a
  topic; no feature states one yet. A `Topic` is none of the five names, so no declaration
  restates who writes belmont's own records, and a topic no topology states is written by no
  one. A payload defined outside `protocol` is therefore written and folded through a host's
  log with no change to `protocol` and no new belmont on the hosts, which `protocol`'s
  `topic_the_declaration_states_is_written_through_a_hosts_log` holds with a payload of its
  own.
- A `Declaration` names the topology (each host's name and id, the hosts of each role, and the
  writers of each topic beyond the records') and, for each host, its derivation, the system that derivation builds, the derivation's closure,
  and the builder that builds it. A `Deploy` is a builder's report of one build: it names its
  declaration by its offset and the host, and holds the closure of the system that
  `Declaration` names for the host, or the error. A `Deploy` counts only from the builder its
  `Declaration` assigns the host.
- The newest `Declaration` is the cluster's declaration: the log's order is the only order, and
  its topology is the one source of who may do what. Each host watches that one topology and
  derives from it what it needs: the hosts it admits, the stores that provide blobs, and on the
  log's host the writers of each topic. A host that has read no `Declaration` admits no host,
  and its log takes a `Declaration` and nothing else. A host's closure decides only which roles
  the host runs.
- `protocol` owns the records, the topology, admission and the decisions over their folds,
  each that reads more than one fold a method of `protocol::Folds`, the view of the `deploy`
  and `status` folds with the newest `Declaration`: the system each host should run, the
  closures a store tags, what a builder has yet to build, what `belmont apply` plans and whom
  it then waits for and hears, and each host's progress toward its system and the outcome of
  them all, which `belmont` and `belmont apply` report.
  A host's `Deploy` from the newest declaration is the one that counts, so a builder that
  finishes an older one late changes nothing.
- A cluster moves across a change of format by Kubernetes' version skew rule. A belmont reads
  each record and persisted format at its own version and the one before: a format whose
  encoding changes keeps the type of the version before beside its own, in the format's module,
  with the conversions between the two and a golden test for each. Each host's `Status` reports
  the belmont it runs, as a kubelet reports its version. While the newest `Status` of any host
  the declaration names reports an older belmont, or none, `belmont apply` appends the
  `Declaration` at the version before, which every host reads; once every host reports this
  belmont it appends its own version. A change of format therefore reaches the log one `apply`
  after the cluster has moved to the belmont that brings it. A fold logs and skips a record of
  any other version, so a host that missed two versions reads no newer `Declaration`, and is
  re-imaged.
- A switch is started by the belmont that was running and confirmed by the belmont its target
  carries, so the trial the two share is a format of its own, at version 1. A change of what a
  persisted value means changes its version as a change of its bytes does.
- A fold skips a record that fails to decode as it skips one of another version, and logs it at
  `error`, which reaches the `diagnostic` topic. One record a faulty writer appends therefore
  ends no fold and fails no host's start, and the cluster stays able to apply its repair. A
  skipped record is shown where an operator reads: `belmont read` prints it in its place as
  skipped, with the reason, since it folds the topic's payloads undecoded (`log::Undecoded`); and
  `belmont` and `belmont apply` say when the newest record of the `declaration` topic is one
  they skip, since a host that reads it acts on it: its topology is then the one that admits.
- Every decision over the log is a function of folds, in `protocol`, and reads time only from
  records, so a recorded log replays to the same decisions: the system a host switches to, the
  `Status` the log is missing, what a builder has yet to build, the closures a store tags, who
  writes a topic, and what `belmont apply` plans and reports. Golden tests replay a recorded
  log through each. `protocol` reads no clock, which its lint holds.
- What is decided outside `protocol` reads something no fold holds, each a pure function
  beside its read or a bound. A host's `observed` reads the machine: the links to the systems
  it runs, booted and has committed, and the trial of a switch under way, which rests on the
  host because the system on trial may be one that cannot reach the log. The builder's
  `retries` reads an installation's error, which tells a provider that was not reached from a
  closure that is wrong. The builder's wait for a failed build's output reads the host's clock,
  as the process and as journald read it, and `apply`'s quiet bound reads its own. `apply`
  reads a failed build's last lines from its own fold of the `diagnostic` topic.
- Diagnostics are records. Every belmont process logs to journald, the switch's transient unit
  included, and a build's output reaches the journal under the builder's unit. Each host follows the
  journal of `belmont.service` and `belmont-switch.service` with `journalctl --output=json --follow`
  after its saved cursor, as Vector's journald source does, appends one `Diagnostic` per entry, the
  entries the journal has yielded together in one burst that the log commits as a group, and saves
  the cursor of the last entry stored when the log answers, so a restarted process resumes after the
  last entry the log holds. The forwarder appends only where a cursor can be saved, as
  `systemd-journal-upload` checks its state file before it uploads and ends when a save fails: it
  writes beside the cursor's file before its first append, and a cursor that fails to save, as on
  a full disk, stops the forwarding until it saves. The host says so in its journal and in one
  `Diagnostic` it appends as it is, which needs no cursor, so the cluster reads why the host's
  journal has gone quiet; everything else the host logs meanwhile waits in its journal. An entry
  is therefore appended once however long the disk stays full, and a process killed between an
  append and its cursor's save appends that one burst again. An entry longer than 1 MiB, under
  the 16 MiB one message of the log's protocol carries, is skipped, and the host logs that it
  was. `belmont read diagnostic --follow` is the cluster's journal of belmont, each entry named
  by its host. What belmont logs is the topic's only bound: forwarding logs nothing per entry,
  and the log's service nothing per append, so the topic never feeds itself.
- The topic is the cluster's journal, so a warning in it is belmont's own. A host's process logs
  at `info` and above, and of iroh's router and QUIC's state machine their errors alone: the
  router warns of each connection no protocol took, which any endpoint that reaches the host's
  port causes, and the state machine of each path it gives up on. A peer that leaves is an
  ordinary end of its connection: `belmont` closes its endpoint as each verb ends, and the log's
  and exec's handlers end as on a closed connection when a peer left without closing, as a killed
  process or a sleeping machine does. sshd logs each login to the process's standard error. A request that fails to read on an open connection is the
  handler's warning. The warnings and errors belmont itself adds are the ones a person acts on:
  a host whose log has gone unanswered for the log's bound, once for each outage; a record a fold
  skips; a reconcile that failed; a switch going back; and a forwarder that a cursor failing to
  save has stopped. The cluster test holds the topic, at its end, to the ones its checkpoints
  cause: a host's that tried a bad system, and a host's whose log's host restarted, which it
  holds to name the log away and then answering again.

## The host process

- `belmont daemon` is each NixOS host's one process, a subcommand of the one program `belmont`,
  as `nix daemon` is nix's, built on Linux alone. It reads its configuration from `--config`, the
  path it shares with the host's modules from `--secrets`, which the NixOS module passes, and its
  credential and state directory from systemd, binds the host's
  endpoint, serves its protocols on one `iroh::protocol::Router`, and runs its tasks in one set.
  Each is an iroh `ProtocolHandler`, a future, or both; belmont adds no trait of its own.
- Every host serves admission and exec, converges, and forwards its journal. A host serves the
  log and the blob store, and runs a builder, when its configuration gives it that role.
- Converge is level-triggered and pure in its decision. A host's target is the system the
  newest `Declaration` names for it. When the host has committed another system, a successful
  `Deploy` for that host and declaration exists, and the log holds no failed `Status` for the
  target newer than that `Deploy`, it installs the closure and starts the switch, a transient
  systemd unit. An installation ends once
  the newest `Declaration` names its system for no host, and a switch's reload ends the
  reconcile, the wait or the backoff under way.
- A switch tries, then commits, and each step rests on a record it read: the trial in the state
  directory, where a reboot keeps it, whose phase is unconfirmed, confirmed or failed. The
  process starts the unit and records the trial. The unit activates nothing until it reads that
  record: a trial that fails to record, as on a full disk, activates nothing, and the process
  appends the switch's failed `Status`. The unit activates the target without recording it in
  the profile, as `switch-to-configuration test` does, reloads `belmont.service`, and waits a
  bound to read the trial as confirmed: the host's process, restarted or reloaded, observes the
  system it runs, and records the confirmation once a new fold of the log resolves while it runs
  that system. A trial removed or replaced meanwhile is a failed switch. Confirmed, the unit sets
  the system profile and the boot entry, and reloads the process. Unconfirmed, failed, or failing
  to commit, it records the failure, activates the system that was running, by its store path,
  and the host appends the failed `Status`. The failure is recorded once, before the way back,
  whose activation may start the process that reads it, so one try yields one failed `Status`; a
  way back that fails too is in the unit's journal, and reaches the log as diagnostics. The way
  back runs whatever recording the failure does. The profile and the boot menu therefore hold
  only systems that were confirmed and committed, and a reboot during a trial boots the system
  from before it.
- The process settles a switch from what it left on the disk, which it reads at its start, on
  each reload, and once a switch's unit has ended without one; while the unit runs, converge
  waits for it, and leaves its trial to it but for the confirmation, so a process restarted
  mid-activation reads no failure in a switch still under way. Once no switch runs, an
  unconfirmed trial of another system than the host runs is a switch that did not complete, so a target that takes the machine down is tried once, and a trial that fails
  to decode is a failed `Status` of its own. A switch that commits and then fails its last
  reload is read as the committed system it left. A switch cut short once its system ran, as one
  whose unit is killed, leaves the host on a system it has not committed: that system is then
  the host's target again and converge starts the switch again by itself, and once a switch of
  it has failed, the next `Deploy`, which a repeated `belmont apply` brings, starts it.
- Once the newest `Declaration` names the host, the process appends `Status` when the system it
  runs, or a failed switch, is one the log does not yet hold. It reports a system as running
  once the host has committed it: its profile names it, or the host booted it. A new `Deploy`
  for the host is how a failed switch is tried again. A reconcile that fails for another reason,
  as when no provider serves the closure or the log does not answer, retries on a doubling
  backoff, logs each failure, and records nothing.
- A builder reconciles on each change of the newest `Declaration` or the `Deploy` fold. For each
  host the declaration assigns it that has no `Deploy` for this declaration, it installs the
  derivation's closure unless its store already holds the system, builds the derivation, adds the
  system's closure, and appends `Deploy`. A build nix reports failed appends a `Deploy` that holds
  nix's error, the failed derivations with the lines that carry why, once the host has forwarded
  the build's output, or after 30 s without it, so on the log a failed build's output precedes its
  `Deploy` unless the forwarder is that far behind, which the builder logs. A derivation's closure
  that fails to install from the providers that were reached and a built system the blob store
  fails to take append a failed `Deploy` too. A reconcile that fails for another reason, as when
  no provider is reached, the nix daemon refuses or stops, or the log does not answer, retries on a doubling backoff, logs each failure, and records nothing. A
  `Deploy` the log fails to take is kept and appended by the next reconcile before anything is
  built, so a build runs once for its record. An installation or a build ends once the newest
  `Declaration` names its system for no host.
- State lives in the unit's `StateDirectory=`, which a switch's transient unit is handed. The
  process exits when a task fails, and systemd restarts it, without a limit and without a reboot:
  the check runs once a boot, so the reboot is for a boot that fails. The unit's open-file limit is
  systemd's hard limit, which a blob store installing a closure of thousands of paths needs.
- The daemon is the crate `daemon`, built on Linux alone, whose `Command` the `belmont` binary
  dispatches to; it depends on neither `lock`, `build` nor `provision`. Its modules are `serve`,
  which binds the endpoint and spawns the tasks; `systemd`, what binds the process to systemd:
  the credential and state directory systemd hands the unit, the journal as its subscriber and
  its diagnostics, `sd_notify`, NixOS's links, and the switch's transient unit; `tasks`:
  converge, the builder and the blob store's tags, each a reconcile that one driver runs on the
  folds of the `declaration`, `deploy` and `status` topics, with its backoff; and what they
  share: the installer, the trial and the secrets. The switch is the hidden subcommand `belmont switch`.
- A host stores what it derives. Each path its process writes, or has written for it, is a
  function of the log, of the host's closure or of what the host runs, but for two:

| Path | Written by | A function of |
|---|---|---|
| `log/` in the state directory | the log's service, on the log's host | nothing: it is the source |
| `blobs/` | the blob store | the closures the folds name for the host, fetched from its peers; on an object host, the cluster's durable copy of them |
| `builder/systems/<host>` | the builder | the hosts the newest `Declaration` assigns it: each link roots the system built for one, and a link of any other host is removed |
| `journal-cursor` | the forwarder | the journal alone: the last entry the log answered for |
| `trial` | converge, the switch and the process that confirms it | a switch under way alone |
| the opened secrets, below the directory `/run/belmont-secrets` links to | the process, at its start | the closure's rekeyed secrets and the host's seed |
| store paths and their temporary roots | the nix daemon | the closures the records name |
| the system profile and the boot entries | the switch | the systems that were confirmed and committed |
| `/run/current-system` and the units | the switch, through `switch-to-configuration` | the system |

- The journal's cursor is the forwarder's place in the journal, which no record states: a
  `Diagnostic` holds its entry's time, and the journal holds entries of one time. A host that
  loses its cursor forwards again what `journalctl --follow` yields without one, the journal of
  the host's current boot, after the entries the log holds.
- The trial is the record of a switch under way. It rests beside the log because the system on
  trial may be one that cannot reach the log, and the boot after it must still find it was tried.
- A host that loses its state directory therefore loses, for the cluster, only what it alone
  held. Its cursor and its out-links return with its work: the process forwards its boot's
  journal again and reports nothing the log holds, and the builder links each system it builds
  for the next `Declaration`. A blob store's closures return from the cluster's other stores. A closure no
  other store holds, as a built system no object host has fetched yet or anything on a cluster's
  only object host, stays lost until the next `apply`: it publishes each derivation again, and
  each builder builds for its `Declaration` and adds its systems again. A log's host that loses
  its store serves a new log, which every fold finds empty and folds again from the first record
  the next `apply` appends.
- A wait of the process for something that can fail has a bound, and each bound ends as a
  record, as a `warn` the forwarder appends as a `Diagnostic` once the log takes it, or as the
  process's exit, which its service manager restarts: the log's answer, 30 s; the nix daemon's connection and
  each query, and the blob store's tagging, a minute; an installation and a fetch, two hours; a
  build, six; a built system's addition to the blob store, two; and each step of a switch, its
  own. While the log is away a running host keeps its folds, each task's append fails its
  reconcile after the log's bound, which the reconcile's backoff logs and tries again, and the
  forwarder sends its burst again and logs nothing.
- Four waits have no bound, each for the one event that ends it. The process's first folds wait
  for the log: until it answers the process serves admission and exec to a signed `belmont`
  process, admits no other host, so an object host that restarts while the log is away serves no
  closure, and starts no task. A resolved fold subscribes again until the log answers. The
  forwarder waits for a cursor to save. The log's client logs once that the log is away, and the
  forwarder once that it waits. And after an
  append the log refuses, the forwarder waits for the next `Declaration`, the record that names a
  host a writer.

## Providers

- A provider is a service whose API holds resources for the cluster, named as OpenTofu names
  it: `google`, `cloudflare`, `github`, `resend`. Its directory,
  `clusters/<cluster>/providers/<provider>/`, holds its one token, `token.secret`, sealed with
  `belmont secret`, which reaches every account of the provider, and its accounts, each a
  directory: `default.toml` holds the account's own settings, and each other `<name>.toml` one
  thing of the account, named by its file and holding that thing alone. An account directory
  without `default.toml`, a file other than TOML in one, and a file under a provider other than
  `token.secret`, and a directory naming no provider, are refused. `lock` reads the directory and
  `provision` the grammar of an account's files. `belmont apply` opens the tokens with the root
  seed, through `lock::Declaration::accounts`, and no other verb opens one. No host holds a
  token.
  - A Google account is a project: `default.toml` names it, and the token is a service
    account's key.
  - A Cloudflare account is a zone, named by its directory: `default.toml` holds its settings
    and bot management, and each other file a group of its records, whose name is for people
    and is no part of a record's identity. The token is an API token with Zone Read and DNS
    Write on every zone, and Zone Settings Write and Bot Management Write where a zone declares
    either.
  - A GitHub account is an owner, a user or an organization, named by its login: `default.toml`
    holds an organization's settings and members and the settings its repositories share, and
    each other file is the repository of its name, its own settings over the shared ones, and
    its deploy keys. The token is a personal access token that reaches every owner; GitHub says
    whether an owner is the token's user or an organization.
  - A Resend account is a sending domain, named by its directory: `default.toml` holds its
    region. The token is an API key with full access.

  ```toml
  # providers/cloudflare/012.dev/default.toml
  settings       = { ssl = "strict", always_use_https = "on" }
  bot-management = { fight_mode = false }

  # providers/cloudflare/012.dev/mail.toml
  [[records]]
  type     = "MX"
  name     = "012.dev"
  content  = "aspmx.l.google.com"
  priority = 1

  # providers/github/012-dev/default.toml
  [members.someone]
  role = "admin"

  [repository]
  visibility = "private"

  # providers/github/012-dev/website.toml
  description = "012.dev"

  [deploy-keys.deploy]
  key       = "ssh-ed25519 AAAA..."
  read_only = true

  # providers/resend/012.dev/default.toml
  region = "ap-northeast-1"
  ```

- A resource is one object a provider's API holds, of a kind the provider names: an `instance`, an
  `address`, a `firewall`, a `dns_record`, a `setting`, a `bot_management`, an `organization`, a
  `membership`, a `repository`, a `deploy_key`, a `domain`. It has a name, declared fields that
  belmont holds it to, and assigned fields the provider sets: its id, an address. A field the
  declaration leaves out is the provider's. A resource prints as
  `<provider>/<account>/<kind>/<name>`, and its name holds nothing of its account: a record of a
  zone is `cloudflare/012.dev/dns_record/A/cloud.012.dev`, a repository of an owner
  `github/012-dev/repository/website`. A DNS record is named by its type, name and content, and a
  CNAME, the one record at its name, by its type and name; belmont compares a record's content, TTL,
  proxying and priority. A zone's setting and bot management and an organization exist with their
  parent: the provider creates and deletes none on request. A change of a deploy key's key or of a
  domain's region needs a new object.
- An account's files declare its resources, and a host's `instance` table derives its own: the
  instance `belmont-<cluster>-<host>`; and with `hostname`, a static address of that name in the
  zone's region, which the instance takes as its external address, a firewall rule of that name that
  passes all ingress to the instance, and an `A` record of the name in the declared zone it ends in,
  named without its content, which the address assigns. The host's own firewall, which NixOS
  enables, states its ports. A darwin host has no instance, and neither has a host holding the log
  or an object store: replacing or removing its instance would delete the records that hold the
  cluster's ownership. Two declarations of one object are refused.

  ```toml
  [hosts.cloud.instance.google]
  machine-type   = "e2-micro"
  zone           = "us-west1-b"
  boot-disk-size = 30
  hostname       = "cloud.012.dev"
  ```

- A key belmont defines is kebab case. A key that is the provider's data, a zone's name or a
  provider's field, keeps the provider's spelling.
- `Provision` is the record of one change at a provider. `apply` appends it before it asks
  the provider, naming the resource and the action, and again with the outcome: done, with
  the provider's id; refused, when the provider answered no; unknown, when no answer came. A
  resource is pending from the record of its creation or adoption, owned from a done outcome,
  and neither after a refusal, a deletion or an orphaning. The cluster changes and deletes only
  what it owns, and finds it at the provider by its id. A Compute Engine call carries a request
  id derived from its record's offset, so the same call sent again is the same operation.
- belmont writes the cluster's id, lower-case base32, on what it creates where the kind holds
  it: an instance's and an image's and a bucket's label `belmont-cluster`, and `belmont <id>` as
  an address's and a firewall rule's `description` and a Cloudflare record's `comment`. A
  resource that bears it and that the log does not name is the cluster's, which is how a cluster
  whose log was lost finds the resources that bear it.
- `apply` reads each account with one list per kind, the accounts at once, and plans. An
  account lists the zone, owner or domain it is and those of every resource the cluster owns in
  it, so an owned resource the listing lacks is gone. Declared and held by nobody, a
  resource is `new`; one that exists only with its parent fails its step instead. Owned and
  held, it is `unchanged`, or `changes` with the declared fields that differ, an instance's
  machine type, address and that it runs among them, and a domain's verification; a field only
  a new object takes, an instance's zone, or `--replace <host>`, replaces it. Owned and
  no longer declared, it is `removed`; gone from the provider, its deletion is recorded.
  Pending, it is confirmed when the provider holds it with the cluster's id, and otherwise
  `pending`, which a person settles: create it again, or forget it. Declared and held with the
  cluster's id while the log names no owner, it is `import`. Declared and held at its name
  without the cluster's id, it is `adopt`. Held without the cluster's id, neither declared nor
  owned, and of a kind the provider creates, it is `unmanaged`: printed with what it holds and
  left alone, so a zone's stray records and an owner's undeclared repositories stay visible. A
  cluster that declares no account and owns nothing reads nothing and plans nothing.
- A plan asks before anything is appended; its questions are `provision::Question`s, which the
  plan derives and `apply` asks in order. Adopting, once for every adoption: the cluster owns
  each such resource, `apply` writes the cluster's id on it where its kind holds one, and sets
  the declared fields that differ; no answer ends `apply`, and without a terminal `apply` ends.
  Every change that would delete is asked per resource, naming it: a removal, `delete`, or for a
  repository `archive`, each answered yes, orphan, which leaves it at the provider and ends the
  cluster's ownership, or no, which ends `apply`; and a replacement `--replace` does not name,
  including an adoption whose difference needs a new object, answered yes or no. Without a
  terminal, `--delete <resource>`, as the plan prints it, agrees to that one, and any other
  question ends `apply`. A repository is archived, never deleted: belmont sets `archived`, then
  orphans it, and GitHub's client refuses a repository's deletion. A change GitHub refuses
  because the repository is archived, of its fields or its deploy keys, is made between an
  unarchive and an archive. A resource whose account is no longer declared, or whose kind exists
  only with its parent, can only be orphaned.
- `apply` appends the `Declaration`, then makes the changes as steps in one order: addresses;
  instances, each deletion before a creation; firewall rules; DNS records; zone settings; bot
  management; organizations; memberships; repositories; deploy keys; domains; then the
  deletions of the same kinds in reverse. An address is released only after every removed
  record is deleted or read as gone; while a removed record's account is no longer declared,
  the address is kept and its line says why. A record therefore stands only over an address that
  stands, and one host's seed runs on one machine. The first change that fails stops the pass,
  and `apply` names the steps that did not run. An account that cannot be read fails its
  step.
- An instance boots the image `belmont build <host>` writes: `apply` builds it, stamps the
  host's credential into it, packs it as Compute Engine imports a disk, uploads it to a bucket
  of a random name it creates with the cluster's label, public access prevention enforced and
  soft delete off, makes it an image, deletes the upload and the bucket, creates the instance
  and deletes the image. Staging whose deletion fails is named at the end of `apply`, which
  exits non-zero; an interrupt during the pass deletes the run's staging first. A run that died
  leaves staging that the next `apply`, once its `Declaration` is appended, deletes by its
  label. From its first boot an instance is a host like any other. After the pass `apply`
  waits for each host whose instance it created, replaced or restarted to answer on the new
  machine; a host that does not within the follow bound is failed, with the last lines of the
  instance's serial output.
- Nothing a provider assigns reaches a host's system: `apply` evaluates the hosts and appends
  the `Declaration` before it asks a provider for a change, and no credential a provider mints
  is a resource. A change is recorded before it is asked, so the log's host is no instance
  `apply` creates.
- `provision` owns the providers, each one module with its account's grammar, its kinds and its
  client, and owns `Provision`, its fold and the plan's decision. Every provider's client implements
  one trait, `provider::Provider`: `read` (every resource of the declared and owned kinds, as
  `Listed`); `create`, `update`, `mark` and `delete`, each one call under the `Provision` the pass
  appends around it, whose offset Google derives its request id from; `replace`, which deletes what
  a resource replaces and then creates it, and which Google overrides to stage an instance's image
  first; and `sweep`. A create returns the provider's id and the fields it assigned, an address's
  IPv4 address, which the resources that take it resolve. The pass reaches every provider through
  `provider::DynProvider` and nothing else. Each kind states once, in its provider's module, a
  `kind::Info`: its step, whether it exists on request or with its parent, how it is removed
  (deleted, deleted before its successor, or archived), the fields only a new object takes, the
  kinds that may point at it, and what the plan prints of its changes; the pass's order and the
  plan's rules derive from it. The wire is each provider's own client where one fits: GitHub's
  through `octocrab`, its typed calls where it has them and its generic ones for a PATCH;
  Resend's through `resend-rs`, its list of domains read as JSON through the SDK's `send_raw`,
  whose typed `Domain` refuses a status it does not list; Google's through its official crates,
  `google-cloud-compute-v1`, `google-cloud-storage` and `google-cloud-auth`; and Cloudflare's,
  which has no Rust client, over `reqwest`, retried with `backon`. Every client runs on rustls
  with ring.
  Removing a provider is removing its module and its lines in `provision`.

## Exec

- `belmont exec [<user>@]<host> [-- <command>]` is OpenSSH's `ssh` to the host: the command's
  words, each quoted so the remote shell executes the vector as given, with its standard streams
  and exit status; or, with no command, the user's login shell in a terminal. The user is the
  client's own unless it names another. Plain `ssh <host>` does the same with one line of
  `~/.ssh/config`, `Include ~/.ssh/belmont/*/config`. Sessions that outlive their client are the
  user's own tool's, declared as any package.
- Exec is OpenSSH behind iroh, and the OpenSSH that runs is the one in belmont's closure,
  `opensshPackages.openssh`, whose configuration directory is in the store: it reads nothing
  under `/etc/ssh`, and no sshd listens on any port.
- A host's process serves exec's ALPN: each connection's first stream is the standard input and
  output of one `sshd -i`, inetd mode, with the configuration the process writes to
  `<state>/ssh/sshd_config` beside the host key and the authorized user key. sshd authenticates
  by that user key alone, for the users the host carries and root, and logs to the process's
  standard error.
- `belmont exec` writes the client's configuration to `~/.ssh/belmont/<cluster>/`: one `Host`
  block naming every host of the cluster, its `ProxyCommand` the hidden `belmont proxy %n`, with
  the infra directory and the root seed by absolute path; `known_hosts`, each host's host key
  under its name, the only key ssh accepts for it; and `keys/<host>`, the user key each host
  authorizes. It then replaces itself with `ssh -F` of that configuration. `belmont proxy`
  reads the root seed and `cluster.lock` alone (`lock::Lock`): it derives the host's id from the
  cluster's name and the host's, binds on the relay the lock pins, and joins its standard streams
  to a stream of a connection to the host, which the cluster's key admits as it admits any verb.
- Keys derive from the seed, so none is generated, stored or copied by hand. A host's seed
  derives its SSH host key and the SSH user key its sshd authorizes, each under a BLAKE3 context
  of its own: the host derives both from its own seed, and a client from the root seed, so a
  host is recognised by the key its name implies. The root seed derives the key nix builds with
  on a Mac's Linux builder. Every `belmont` holding the root seed reaches every host as root:
  the blast radius of the root seed, and of nothing below it.
- A session is sshd's: the user's login shell from the passwd database, a pseudo-terminal, and
  PAM's `sshd` service, whose logind session gives it `XDG_RUNTIME_DIR` and the user's manager.
  sshd's privilege separation user is `sshd`, which the NixOS module declares.
- `belmont exec` reaches the hosts of the cluster: a darwin host serves no exec and is refused.
  The client runs on a Mac as on any machine.
- A session lives as long as its connection, which the host's process carries: a restart of the
  process ends it.

## CLI

```
belmont                    each host: declared, progress, running
belmont apply [--update [<name>...]] [--dry-run] [--delete <resource>...] [--replace <host>...]
                           bring up what is absent, plan, publish, make the provider
                           changes, switch this Mac, and report each build and switch
belmont build <host>       enrol a host: a new machine's image, a guest's disk on its
                           hypervisor, or on a Mac a darwin host's system, activated
belmont exec [<user>@]<host> [-- <command>]
                           ssh to a host, through iroh
belmont read <topic> [--follow]
belmont secret <path>      seal a secret from standard input
belmont seed new           create the root seed
belmont daemon --config <path> --secrets <path>
                           a NixOS host's process, which systemd runs
```

- The declaration is the current directory, or where `--infra` or `BELMONT_INFRA` names. The
  root seed's path is `--seed`, or `BELMONT_SEED`, with no default; `belmont seed new` writes
  there and refuses to overwrite, and a verb that needs the seed without either names both.
  `belmont apply` creates the seed at its path when neither it nor the cluster's `cluster.lock`
  exists, and refuses a missing seed beside a `cluster.lock`; any other verb refuses a missing
  seed with `belmont seed new` named. With
  one cluster declared no cluster is named; otherwise `--cluster` or `BELMONT_CLUSTER` names it.
- `belmont` shows, for each host the newest `Declaration` names, the system it declares, the
  host's progress toward it (pending, built, running, or failed with the error's first line), and
  the system the host runs. `belmont apply` reports with the same words, one line per host and
  event on standard output, `<host> <word> <detail>`, and what it does between them on standard
  error.
- A `belmont` process appends `Declaration` and `Provision`, and nothing else. `belmont read`
  names a topic of the records and prints each record as one line, its author named by the newest `Declaration`'s
  topology, or by its endpoint id, and a record this belmont fails to read as `skipped:` and
  the reason.

## Later

Each returns as its own designed addition, in this order of intent. Its research is under
`~/notes/transcripts/001/claude/agents/106-research-*.md`.

- Embedded hosts.
- Apps: WebAssembly components whose topics are typed by their own WIT, validated before they
  deploy; `belmont new` writes one from a template. A topic named at run time, which `log`'s
  client, typed by `Payload::TOPIC`, has yet to take; and who reads a topic.
- An object host that keeps another consumer's content: the declaration states the prefixes a
  store keeps, and the tags task removes every prefix no consumer claims, so a tag never
  outlives the consumer that set it.
- Moving the log to another host; replication of the log.
- Whether built systems rest in the blob store or in nix stores alone, decided with apps.

## Code map

```
crates/identity/     seeds and ids, names, sealing, the credential, the persisted Format
crates/nix/          store types, the daemon client, evaluation, nix's structured log
crates/log/          the writer and the fold; `server`: the irpc service over fjall
crates/object/       the blob store: blobs and hash sequences, fetched, tagged and served
crates/protocol/     the records, the topology, admission, the relay preset, the decisions, the process's configuration
crates/provision/    provider accounts, Provision and its fold, the Plan and its questions, the `Provider` trait, the pass; `google`, `cloudflare`, `github`, `resend`
crates/closure/      a nix closure in the blob store, added from and installed into nix's store
crates/lock/         the declaration, the tree walk, cluster.lock, secrets and provider tokens; no process
crates/build/        the cluster's flake, Cluster, the builder choice, the host's configuration, evaluation, images and disks
crates/exec/         OpenSSH over iroh: the keys a host's seed derives, sshd per stream, ssh's configuration and proxy
crates/daemon/       each NixOS host's process, `belmont daemon`, and its switch; Linux alone
bin/belmont/         belmont, the one program: the verbs, `apply`: its plan, its answers (`apply/answers`) and publish, `darwin`: `Mac`, the Mac a verb runs on as its darwin host, `bootstrap` and `linux_builder`: what `apply` brings up on a Mac, and the dispatch to `daemon`
nix/                 the workspace's flake module, lib.compose, options.belmont, the NixOS modules, the darwin guests, the cluster test
tests/cluster/       the cluster test's infra directory and its hosts' configurations
```

- Dependencies point one way: `identity`, then `nix`, then `log` and `object`, then `protocol`
  and `provision`, then `closure` and `lock`, then `build` and `daemon`, then `belmont`. `object` depends on
  no crate of the workspace, and `exec` on `identity` alone. `object` knows no nix and `nix`
  knows no iroh: `closure` is where the two meet, above `protocol`, whose records name a closure by a hash of its own,
  and outside `build`, which the daemon leaves out. Only `daemon` and the binary depend on
  `closure`, and only `closure`, `daemon` and the binary on `object`, so removing the blob store
  changes no record. `provision` depends on `identity` and `log` alone. Neither `exec` nor
  `daemon` depends on `lock`, `build` or `provision`.
- An external tool has one owner. In what a host or `belmont` runs, only `nix` spawns a program
  of nix's or opens its daemon's socket, only `identity` touches a seed and seals, only
  `provision` speaks to a provider's API, and only the daemon speaks to systemd: its
  credentials directory and state directory, `sd_notify`, `systemctl`, `systemd-run` and
  `journalctl`. On a Mac, only `belmont`'s `darwin` runs `sudo`, for the system profile, with
  the command `nix` builds, and the system's `activate`, and only its `linux_builder` runs the
  Linux builder's `run-nixos-vm`. `exec` spawns OpenSSH's `sshd` and `ssh`. Tests of `belmont`
  still prepare fixtures with `nix-instantiate`, `nix-store`, `nix-env` and `nix`, each call
  expected by name.
- The flake has one module, which builds the workspace with crane: the package `belmont`, which
  every host installs, the checks, the dev shell and the formatter. No crate holds nix.

## Conventions

- **Types.** Parse, don't validate: invalid states are unrepresentable, and dependency types are
  used as they are. Standard traits (`FromStr`, `Display`, `From`, `TryFrom`, `Stream`) over
  bespoke methods. Modules export a few deep types, with types only where they carry a guarantee.
- **Interfaces.** One way to do each thing. An exported item has a caller in another crate or
  a stated reason, which the export gate holds; that it has more than one, and that a concept
  has one type and one name, is review. Encoding is `Format::encode` and
  `Format::decode`, but for a credential, which holds a seed and is written only by
  `Credential::to_bytes` into a buffer zeroized on drop; parsing is `FromStr`, and a key's raw
  bytes are `as_bytes`, as iroh's are.
  `nix flake check` holds both checks of the types: each crate's `tests/ui` holds the illegal
  states its types refuse, a program each that `trybuild` compiles and that fails with the
  compiler's message in the `.stderr` beside it, so a change that makes one compile fails the
  gate; and `exports`, on Linux, which walks rustdoc's JSON of each library crate, finds each
  export's symbol in rust-analyzer's SCIP index of the workspace, and fails on an export that no
  other crate's live code references, implements, names in a used export's signature or holds as
  a used record's data, unless `nix/exports.allowed` lists it with the reason its rustdoc
  states. The `.stderr` files are the pinned toolchain's messages: a toolchain bump rewrites
  them with `TRYBUILD=overwrite` and each diff is read, as a golden test's.
- **Dependencies.** belmont mirrors its dependencies' primitives: the log's service, the blob
  store, admission and exec are iroh protocol handlers, and the daemon client names nix's own
  operations.
- **Names.** A value is named for its type, and an id for what it identifies. Standard vocabulary
  only, from std, the ecosystem, nix, iroh and systemd; full names over abbreviations. Two types
  of one name are told apart by their paths: `lock::Declaration` is an opened directory, and
  `protocol::Declaration` the record naming a published one.
- **Formats.** TOML for configuration. Postcard on the wire and at rest. JSON only where nix
  speaks it. Every persisted value is a `Format`, which states its version, reads it and the
  one before, and refuses every other by number.
- **Errors.** One `thiserror` enum per library crate: what was found, what was expected. An
  error a record carries is its message, as text.
- **Lints.** `clippy::all` is denied; `unsafe_code` is forbidden.
- **Boundaries.** Two checks of `nix flake check` hold the code map. `cargo deny check bans`
  reads `deny.toml`, which names for each crate of the workspace the crates that depend on it,
  and fails on any other edge: dependencies point one way, `object` depends on no crate of the
  workspace, `exec` on `identity` alone, and `daemon` on neither `lock`, `build` nor
  `provision`, so a running host reads no declaration. clippy's
  `disallowed-methods`, in `clippy.toml`, refuses `Command::new` wherever no expectation
  stands: each allowed call carries `#[expect(clippy::disallowed_methods)]` with its reason on
  its own statement, and `clippy.toml` names the owners. An external tool has one owner. clippy
  reads only the `clippy.toml` nearest a crate, so a crate's own file restates the root's
  rules, and the check refuses one that lacks any.
  `object`'s integration test is its second consumer, a 300 MiB file published, fetched,
  reopened and exported between two stores with no nix in its tree; its unit tests hold that a
  tagged blob outlives the collector and an untagged one does not.
- **Tests.** A unit test where logic warrants one, an integration test per crate over its real
  behaviour, a golden test for every persisted format and every decision, and one cluster test.
  `nix flake check` is the gate, at every commit. A test the sandbox cannot run is ignored with
  its reason and runs with `cargo nextest run --run-ignored only` on Linux. The cluster test is
  a NixOS test, `nix build .#belmont.tests.cluster`, held as nixpkgs holds a package's tests,
  outside the checks, and run at every merge: `belmont` on one node forms a cluster of two
  guests booted from belmont's own images, on a network with no route out. What a cluster
  reaches outside itself is a node of the test: iroh's relay server, which the declaration
  names, so the guests find each other as hosts do, through the relay and then directly; and a
  binary cache, which the builder substitutes from as from cache.nixos.org. The test's images
  are composed from the configurations `build` renders of the test's cluster, which a golden
  test holds, so `belmont build` finds them built. Its script waits on events with the test
  driver's own waits. The test models one LAN, and states what it leaves out: NAT between
  hosts, so no connection stays on the relay and no host needs QUIC address discovery; TLS to
  the relay, which serves plain HTTP at an address, so neither its certificate nor its name is
  resolved; n0's relays and lookup; the public cache; and `belmont build` building an image,
  which it finds built.
- **Checks.** A principle the design states is held by a check in a gate, so the change that
  breaks it fails:
  - *Failures are records.* `log`'s `fold_skips_a_record_that_fails_to_decode`; its client's
    `append_to_a_log_that_does_not_answer_times_out`,
    `fold_of_a_log_that_does_not_answer_times_out`,
    `client_says_once_per_outage_that_its_log_is_away_and_answers_again` and
    `subscription_the_log_opens_and_ends_backs_off`; the host's
    `fold_outlasts_a_log_that_does_not_answer_and_says_so_once`,
    `forwarding_stops_while_the_cursor_fails_to_save`,
    `trial_that_fails_to_record_is_a_failed_status`,
    `trial_that_fails_to_decode_is_a_failed_status`,
    `confirmed_trial_whose_switch_ended_uncommitted_is_switched_to_again`,
    `committed_trial_is_removed_and_its_system_reported` and
    `deploy_the_log_fails_to_take_is_kept_and_appended_once`; and `belmont`'s
    `a_record_that_fails_to_read_is_shown_as_skipped` and
    `newest_declaration_that_fails_to_read_is_the_skipped_one`, all in `nix flake check`.
    Against this machine's nix daemon, the switch's `removed_trial_commits_nothing`,
    `switch_killed_before_its_commit_leaves_the_confirmed_trial` and
    `switch_without_its_trial_activates_nothing`.
  - *A belmont reads its version and the one before.* The golden test of each format's
    versions, the trial's among them (`trial_is_the_known_answer`,
    `trial_of_another_version_is_refused`).
  - *Derived, not stored.* The builder's
    `out_links_are_those_of_the_hosts_the_newest_declaration_assigns`, and the cluster test's
    checkpoint "a wiped state directory", which empties each host's state directory of its
    journal's cursor and the builder's of its out-links, keeps the log and the cluster's only
    blob store, and holds the log to every record it held, the boot's diagnostics appended
    again and the out-links back with the next `apply`. A blob store emptied and fetched again
    is held by `object`'s own tests, and by no test of a cluster.
  - *Decisions are pure.* `protocol`'s replay of the recorded log; its `clippy.toml`, which
    refuses a clock read in the crate; and the host's
    `observation_settles_each_boot_and_trial`, the one decision it makes from the disk.
- **Prose.** Comments state what code does, in concise technical English, and are rewritten when
  the code changes. No history, alternatives, negation-defined terms or em-dashes.
- **Versions.** Conventional commits; one workspace semver (pre-1.0: a breaking change bumps the
  minor version).
- **The fourteen tests.** The owner's tests of the design, each kept by a check in the gate
  where one can be:
  1. *A lower crate serves a consumer it was not written for*: `object`'s `tests/store.rs`,
     `log`'s `tests/log.rs`, whose topic `note`
     is defined outside `protocol`, and `protocol`'s
     `topic_the_declaration_states_is_written_through_a_hosts_log`.
  2. *Dependencies point one way*: `deny.toml`'s order, which `cargo deny check bans` holds.
  3. *A running host reads no declaration*: the deny check, which holds the crate `daemon` to
     depending on neither `lock`, `build` nor `provision`.
  4. *An external tool has one owner*: the spawn lint, `disallowed-methods` in `clippy.toml`,
     and the clippy check's test that each crate's `clippy.toml` restates the root's rules.
  5. *One way to do each thing*: no check counts routes. The export gate and the compile-fail
     cases remove some second routes; the rest is review. Two are known: `exec::proxy` names a
     host by its endpoint id where `log` takes an `Id<Host>`, and `Declaration::build` sits
     beside `builds`.
  6. *Deep modules*: no check measures depth. The export gate, `nix/exports.py` with
     `nix/exports.allowed`, runs on Linux and refuses one thing: an export that no other crate
     uses and the allowed list does not name. An export with a single caller passes it, and
     most of the allowed list is public for an integration test.
  7. *A crate is explained without its neighbour*: each crate's `lib.rs` rustdoc, read on
     change; no check is mechanical.
  8. *Illegal states do not compile*: the compile-fail cases in `crates/*/tests/ui` hold the
     states the compiler refuses. Others are refused by a constructor when a value is made or
     decoded, which a unit test holds. One is refused by neither: `System::from_link` takes
     any store path that exists.
  9. *Standard shapes*: `identity`'s `parse_and_try_from_agree` holds one; clippy's
     `should_implement_trait` catches a method that shadows a standard trait's, and nothing
     catches a parse or a conversion written as a method of another name. The rest is review.
  10. *Derived, not stored*: the cluster test's wipe checkpoint (`wipe` in
      `nix/tests/cluster.py`) and the builder's
      `out_links_are_those_of_the_hosts_the_newest_declaration_assigns`.
  11. *Decisions are pure*: `protocol`'s replayed log, `tests/replay.rs`, and
      `crates/protocol/clippy.toml`, which refuses a clock read.
  12. *Failures are records*: the tests "Checks" names above, and the cluster test's end
      assertion, `quiet`, which holds `b` to name its log away and answering again.
  13. *A part can be deleted*: `deny.toml` holds it for `object`, which depends on no crate of
      the workspace, and `exec`, which depends on `identity` alone and only `daemon` and the
      binary on it.
      Nothing holds it for the builder, whose `Deploy` record and decisions are in `protocol` and whose result converge reads.
  14. *The system fits on one page*: the code map above, read on change.

  Four exceptions are decisions. A host runs `nix-env` to set its profile, as `nixos-rebuild`
  does, and no other nix command, since the profile is nix's to write. The journal's cursor and
  a switch's trial are facts about this machine that no record states, and so are stored. A
  credential is trusted as read, as an SSH host key is, since whoever can write a host's ESP
  holds that host. Who writes a topic is decided when an append arrives, by the log's
  `Admission`, since authorship is the connection the append arrives on.
