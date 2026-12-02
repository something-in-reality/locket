# Locket

Run NixOS machines, a Mac and service accounts from one declared directory. `README.md` is for
users; this file is the design and the rules for working here. Behaviour lives in rustdoc
(`cargo doc --no-deps --workspace`); a fact a test pins is stated by that test. Update a line here
when a change makes it false.

## Intent

One seed owns one person's infrastructure. Three measures decide a design, in order:

1. It fits in one head. A change that adds a concept removes one where it can.
2. A part can be changed alone. Each crate has a deep interface and its own tests.
3. It reads like what it stands on: nix's, NixOS's, iroh's, systemd's, OpenSSH's and Rust's names
   and shapes, used as their maintainers intend.

State is derived: a system is a function of the declaration, a host of the log, a decision of the
log's folds.

## Layout

In dependency order:

```
crates/identity/     seeds, ids, names, sealing, the credential, the persisted Format, the version, Report
crates/ssh/          OpenSSH over a stream: keys a seed derives, sshd per connection, ssh's configuration
crates/nix/          the nix daemon's protocol, evaluation, flakes, profiles, a Mac's switch
crates/log/          the log's client (writer and fold) and its server on fjall
crates/object/       the blob store over iroh-blobs: fetch, per-consumer tags, pull only
crates/protocol/     the records, the topology, admission, the relay preset, the folds and decisions
crates/provision/    accounts/: the accounts, the plan, each provider, cloud hosts
crates/closure/      a nix closure as a hash sequence: added from nix's store, installed into it
crates/declaration/  the cluster file, the tree walk, secrets, accounts/
crates/build/        the cluster's flake, evaluation, each host's configuration, images and disks
crates/daemon/       `locket daemon`: one process over a platform, systemd's or launchd's, and its switch
bin/locket/         the verbs: apply's pipeline, how a machine is created, a host's line, the settings
nix/                 lib.compose, options.locket, the NixOS and darwin modules, the package
```

The declaration locket runs lives in `~/code/infrastructure`, a separate repository.

## The model

- **Declaration.** `clusters/<name>.toml` names the inputs, the roles (`log` one host, `object` a
  set, `builder` a list of NixOS hosts; a Mac may hold `log` and `object`), `[defaults]` (modules,
  users and a `state-version` per class of host), and the hosts, each with `system`, `description`,
  `modules`, `users`, `state-version` and `ports`. A host's `system` is its platform, or the table of the Mac
  (`hypervisor`) or Google Cloud project it runs in. Each `.nix` file is `{ inputs?; nixos?;
  darwin?; }`; `home/` holds files placed in each user's home, and a module's
  `secrets/<name>.secret` a named secret, which units read; each `.secret` file is sealed under
  the root seed, and a host holds each name once. `declaration` is the one reader; `build`
  evaluates each host through the generated flake, whose lock is `clusters/<name>.lock`. `locket`
  is an input of that flake; its `lib.schema` (`nix/schema.nix`) must match the applying
  locket's.
- **Identity.** `Seed<Root>` → `Seed<Cluster>` → `Seed<Host>`, BLAKE3 derivations by name; a
  seed's id is the public half of its endpoint key. `Seed<Cluster>` also derives `Seed<Log>`, apart
  from any host, sealed to the host that holds `log`; its id names the log. A NixOS host's
  credential (`/boot/locket`) holds its seed, the cluster's names and id, the log's id and the
  relay; a Mac derives its own from the root seed. `apply` holds each NixOS host's credential to
  the derived one over `locket ssh root@<host>`: one that differs is rewritten and the host's
  process restarted (`plan` shows `~ <host>` with `credential`); an unreachable host is listed and
  checked by the next `apply`. A host admits the hosts the newest `Declaration` names and any
  `locket` the cluster's key signed.
- **Hosts.** Every host runs `locket daemon`, one process over its service manager (systemd on
  NixOS, launchd on a Mac), which follows the log, switches the host and reports what it runs.
  Each kind of machine comes to exist one way (`bin/locket/src/create.rs`): a Mac by `apply` on
  it; a machine of its own from the image `locket build` writes; a guest by
  `apply` on its Mac, run by the hypervisor (an input of locket's flake); a cloud host by
  `apply`'s services section, in the project its `system` or `[cluster] project` names. A cloud
  host holding `builder` needs about 8 GB of memory, to build locket.
- **Images.** A new NixOS host boots the base image of its platform and state version, which
  composes no host and is the same for every host of them, whenever the cluster can then deliver
  its system: when the log answers it, because another host holds the log, and a builder other
  than the host builds its system. It boots, reaches the log, is admitted once a `Declaration`
  names it, installs its system and switches, as from any system to the next. Only the bootstrap
  boots its own image, which carries its whole system: the host that holds the log, and a host no
  builder but itself builds (`build::boots_own_image`). An image carries no credential until it
  is given one: `Image::stamp` writes it into the ESP of a guest's or a machine of its own's disk;
  otherwise a NixOS host's system takes it at boot, when `/boot/locket` is absent, from the file
  `locket` of a FAT volume labelled `locket` (`build::volume`), writes it to `/boot/locket` and
  removes it from the volume. A cloud host's instance boots its image, which the cluster keeps in
  the project as `<cluster>-<digest>` for every instance of it, imported by the first creation
  that needs it from the machine running `apply`, and the volume as a second disk; the machine
  running `apply` refuses an image the project lacks and it cannot build before it changes the
  project. Every object locket makes in a Google Cloud project is named `<cluster>-<host>` (the
  network `<cluster>`) and belongs to one cluster by a mark carrying the cluster's id, its
  `description` (a staging bucket's labels); a read lists the cluster's marked objects alone, so a
  project holds several clusters and an object without the mark is never changed. A
  machine of its own can take its credential the same way from a USB stick formatted FAT,
  labelled `locket`, holding the credential as `locket`.
- **The log.** One totally ordered store of records, each under a topic, written one way
  (`Writer::append`, conditional on the topic's newest when asked) and read one way
  (`Log::fold`). Appends are at least once, so every fold is idempotent. Records: `Declaration`
  (topology, each host's derivation, closure and builder), `Deploy` (a build's result), `Status`
  (what a host runs or failed to switch to), `Diagnostic` (a journal entry), `Progress` (a stage
  of a host's way to its system, build, fetch, switch or confirm, with its counts: derivations
  built as nix's `Builds` activity reports them, bytes of the closure held). Every decision is a
  method of `protocol::fold::Ref` and reads time only from records, so a log replays to the same
  decisions. Every persisted value is an `identity::Format`: a version, then postcard.
- **Moving the log.** The log's host binds a second endpoint under `Seed<Log>`'s key, serving
  admission and the log. iroh authenticates the key it dials, so the id names the log, not a host,
  and the process that orders appends can change without a credential changing. The host the
  newest `Declaration` names serves the log: it follows the log into its own store until the
  previous holder ends it, then serves it, as Kafka moves a partition's leader.
  - A store leads, is a replica, or has ended (`log::server::Mode`, in the store's meta keyspace).
    Converge creates a named host's store as a replica before it switches to the system carrying
    the log's seed.
  - A process holding the seed starts by one rule (`daemon::seat::start`): an absent store
    bootstraps; any other store asks the log's id first. Opened: follow to the marker, then serve.
    Refused: plain. Unanswered: a replica waits, an ended holder serves the stream to the named
    host only, a primary serves.
  - A follower folds its own store, so its `Status` for the `Declaration` naming it proves it holds
    that record. Once the log holds that `Status` (`Ref::successor`), the holder ends the log on its
    store in the batch that stops its appends, and sends the remaining records and the end marker.
    Acknowledged, it becomes a replica and its process ends, restarting plain; unacknowledged for
    `log::ANSWER`, its process ends and the rule decides again.
  - The follower leads from the marker in the same process, at the same id and offsets, binding
    the log's key before it acknowledges. A holder keeps its system until it has handed over
    (`Ref::next`).
  - `plan` and `apply` refuse to move a log that answers unless both hosts have a `Status` from a
    release that moves logs.
- **Deploy by pull.** `apply` plans, creates absent machines, then publishes, asking nothing: it
  appends the `Declaration` and serves each derivation's closure until an object host holds it. A builder installs the derivation closure, builds, appends a `Deploy`. A host
  installs its system's closure, switches, appends a `Status`. A Mac has no builder: it builds its
  own. A closure is one iroh-blobs hash sequence, verified by BLAKE3. Each appends a `Progress`
  as its stage changes and at coarse steps within one, best-effort through one task per process
  (`daemon`'s `tasks::progress`), so an append never delays or fails a deployment; `status` shows
  the furthest toward the newest `Declaration` until the host's `Status` names its system.
- **Secrets.** On NixOS the oneshot `locket-secrets.service` alone opens the host's secrets, on
  a ramfs behind the link `/run/locket`: a named secret at `/run/locket/<name>`, root's; a home
  file at `/run/locket/home/<user>/<path>`, linked into the home. `locket.secrets.<unit>` lists
  the named secrets a unit reads, which orders the unit after the opener, loads each as a
  credential, and restarts the unit when the sealed bytes of one of them change. A Mac's process
  opens its secrets at its start: launchd orders nothing.
- **The switch.** `locket switch`, a transient systemd unit, records its trial, activates as
  `switch-to-configuration test`, and commits the profile and boot entry once the process has
  folded the log while running the target; otherwise it reactivates the previous system and the
  host appends a failed `Status`. systemd-boot's boot counting covers a system that fails at boot.
  A Mac switches through `darwin-rebuild`'s commands, with no trial, in a process group of its own
  holding the lock of its output.
- **SSH.** OpenSSH's `ssh` through one `ProxyCommand`; each connection is one `sshd -i` with keys
  the host's seed derives. From a Mac to its own guest over `hypervisor connect`; otherwise over
  iroh through `locket proxy`.
- **Services.** `accounts/<provider>/<account>/`, one file per resource beside the provider's
  sealed token. An account named in `accounts/` is held to the declaration, so `plan` is where a
  removal is seen before it happens. `apply` reads what each account holds and creates, updates,
  replaces and removes, asking nothing. Each kind states its rules once as a `kind::Info`; each
  provider implements `Provider`.

Not built: recovering a log whose named host is gone for good; moving the log between hosts that
do not both run a release that moves logs, or to a host the same `apply` creates; replication of
the log beyond one follower during a move; trial activation on macOS; tunables; compaction of the
`progress` topic, whose superseded records the log keeps. Stored on
purpose: a host's journal cursor and a switch's trial, and the mode of a log's store.

## Invariants

| Invariant | Held by |
|---|---|
| Decisions are pure | `crates/protocol/clippy.toml` refuses `now()`; `protocol/tests/replay.rs` |
| Illegal states do not compile | `crates/*/tests/ui`, held by `trybuild` |
| A persisted value has one encoding | `protocol/tests/golden.rs` and each format's known-answer test |
| Failures are records | `apply::cluster::{failed_build, failed_switch}`; the log client's and the daemon's tests |
| Derived, not stored | `apply::cluster::wiped_state`; the builder's out-link test |

## Where the next thing goes

- A place a host runs: a variant of `declaration::Machine`, and its row in
  `bin/locket/src/create.rs`.
- A kind of host: a class in `nix/compose.nix`, and a `Platform` in `daemon`.
- A record: a `log::Payload` with its topic, its writers in `protocol`'s `Writers::of`, its
  decisions on `protocol::fold::Ref`.
- A provider: a module of `provision` implementing `Provider`, each kind with its `Info`.
- A secret a NixOS unit reads: `modules/<module>/secrets/<name>.secret`, and
  `locket.secrets.<unit> = [ "<name>" ]` (`nix/nixos/secrets.nix`), read at `%d/<name>`.

## Working here

- Tools load through direnv. While writing, `cargo check -p <crate>` and `cargo test -p <crate>`;
  the workspace's log crate is `-p log@0.0.0`. Build rules on dev: `~/.cache/BUILD.md` (each
  worktree its own build directory; at most two cargo builds at once).
- The rapid gate, before every merge: `nix run .#test` (fmt, clippy, the tests in the dev profile
  on the warm build directory; `-- --ignore-default-filter` adds the compile-fail tests).
- Tests are in-process Rust. Design them so the suite runs in seconds; test behaviour that will
  stay, not code likely to be replaced. No VM tests.
- The cluster is tested in one process, on Linux and macOS and in the build sandbox:
  `bin/locket/src/apply/cluster.rs` runs `apply`'s steps against hosts that each run
  `daemon::test_utils::serve` on a `Platform` of the test's, over a `nix::test_utils::Store` (nix's
  worker protocol, in memory) and iroh on loopback. The real machines alone show NixOS's switch,
  trial and boot counting, a Mac's launchd and switch, `locket ssh` sessions, relays and direct
  paths across networks, a booted image, and the journal's forwarding.
- macOS-only code compiles on the Mac, in a Mac-local clone: `locket ssh laptop -- sh -c 'cd
  <clone> && nix develop -c cargo check -p daemon -p locket --all-targets'`.
- Never run a locally built `locket deploy` in `~/code/infrastructure`; measure in a scratch clone.
- Never read or print a key, token or `*.secret` file.
- A credential a host, a service or a user on it needs is a `.secret` file in a module's `home/`,
  or one a unit names in `locket.secrets.<unit>`: sealed in the repository, opened by that host's
  key, placed at its path, and found there by the tool that needs it. Nothing reads a secret out
  for a caller, and no token is passed by hand or per command.
- A provider account changes only through its files under `accounts/` and `deploy`; `diff` reads
  its state. No provider CLI, dashboard or one-off API call changes or inspects what the locket
  holds. An account's token is used by `deploy` on the machine that runs it and is never placed on
  a host.
- A value one account requires of another, such as the DNS records a mail provider asks of a zone,
  is derived by the tool, not copied by a person; where that is not built, `diff` prints the value
  in full.
- A command or flag is added only when a declared file and `deploy` cannot do the thing.

## Conventions

- Writing follows Rust RFC and std rustdoc idioms. Comments state what the code does: concise,
  technical, affirmative; never history or alternatives.
- Types: parse, don't validate; standard traits (`FromStr`, `Display`, `From`, `TryFrom`) over
  bespoke methods.
- Formats: TOML for configuration, postcard on the wire and at rest, JSON where nix speaks it.
- Errors: a library returns its crate's `thiserror` enum; a variant exists where a caller acts
  differently, states one condition in one sentence on the variant, and carries the specific
  cause as fields and `#[source]`, never as an error's text. `# Errors` names variants.
- Messages: lowercase, no trailing punctuation, the thing in backticks, this layer's failure only:
  never the source's text (the chain prints it), never a join of a list that may be empty.
- Transience is `is_transient()` on each error, an exhaustive match delegating to its sources;
  retries, log levels, records and exit codes read nothing else.
- `anyhow` in `bin/locket` and `daemon` only, `.context` naming the operation and its subject.
  A terminal shows `{:?}` (the message, then `Caused by:`); one line (journal, table, record) shows
  the chain joined, `{:#}` or `identity::Report`; a library logs a handled error as
  `%Report::new(&error)`.
- An expected condition is a plan line or a warning, never `error:`. A timeout or a lost
  observation is unknown, not failed: once the `Declaration` is appended, records decide.
- An error is dropped only where its absence is the meaning, said in a comment; a cleanup's error
  never replaces the primary one; an answer carrying an error in-band is checked before use.
- Exit codes: 0 converged, 1 failed, 2 usage, 75 unfinished (transient, or hosts pending), 130
  interrupted. Panics are `expect("<the invariant>")`, never on input.
- Versions: the release version is one line in `nix/workspace.nix`; the crates are `0.0.0`. A
  persisted form that changes bumps `nix/schema.nix`.
- Conventional commits; a breaking change carries `!`. No attribution trailers.

## Release

1. The rapid gate, `nix run .#test`, then the build gate, `nix flake check`: the package, every
   test with the compile-fail tests and doctests, and the module evaluations, in the sandbox.
2. Bump `version` in `nix/workspace.nix`, add the release to `CHANGELOG.md`, commit `chore:
   release <version>`, tag `v<version>`, push both.
3. In `~/code/infrastructure`: `locket update locket`, `locket plan`, `locket apply`, commit
   `clusters/<name>.lock`.
