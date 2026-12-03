# Locket

Run your machines and accounts: NixOS hosts, a Mac and provider accounts, kept in a locket and
opened by one key. `README.md` is for users; this file is the design and the rules for working
here. Behaviour lives in rustdoc (`cargo doc --no-deps --workspace`); a fact a test pins is stated
by that test. Update a line here when a change makes it false.

## Intent

One key owns one person's lockets. Three measures decide a design, in order:

1. It fits in one head. A change that adds a concept removes one where it can.
2. A part can be changed alone. Each crate has a deep interface and its own tests.
3. It reads like what it stands on: nix's, NixOS's, iroh's, systemd's, OpenSSH's and Rust's names
   and shapes, used as their maintainers intend.

State is derived: a system is a function of the locket's files, a host of the log, a decision of
the log's folds.

## Vocabulary

| Word | Meaning |
|---|---|
| locket | Hosts that share one log, and the file that states them. |
| host | A machine in a locket. |
| chain | Several lockets under one key, one file each in `chain/`. |
| account | A provider account the lockets hold: a DNS zone, a cloud project. |
| key | The one secret a person holds, `~/.config/locket/key` or `LOCKET_KEY`; every locket's keys derive from it. |

In the code, `declaration::Locket` is a locket resolved onto its hosts, `Declaration` the log's
record of one, and `Seed<Root>`, `Seed<Locket>` and `Seed<Host>` the key and its derivations.

## Layout

In dependency order:

```
crates/identity/     seeds, ids, names, sealing, the credential, the persisted Format, the version, Report
crates/ssh/          SSH over a stream: keys a seed derives, sshd per connection, the client session
crates/nix/          the nix daemon's protocol, evaluation, flakes, profiles, a Mac's switch
crates/log/          the log's client (writer and fold) and its server on fjall
crates/object/       the blob store over iroh-blobs: fetch, per-consumer tags, pull only
crates/protocol/     the records, the topology, admission, the relay preset, the folds and decisions
crates/provision/    accounts/: the accounts, the plan, each provider, cloud hosts
crates/closure/      a nix closure as a hash sequence: added from nix's store, installed into it
crates/declaration/  the locket's file, the tree walk, secrets, accounts/
crates/build/        the locket's flake, evaluation, each host's configuration, images and disks;
                     nix/: lib.compose, lib.outputs, options.locket, the NixOS and darwin modules
crates/app/          the runtime apps run in: wasmtime, WASI 0.3's `wasi:http/service` and `locket:app`'s handler, one call per instance
crates/app/template/ the repository `locket new app` writes, its name `app-template`, with `wit/app.wit`, `locket:app@0.1.0`
crates/gateway/      the public edge: HTTPS by ACME and TCP to listeners, over iroh to their hosts; the origin
crates/daemon/       `locket daemon`: one process over a platform, systemd's or launchd's, and its switch
bin/locket/          the commands: deploy's pipeline, discovery, how a machine is created, a host's line, the settings
bin/launcher/        `Locket`, launchd's daemon on a Mac: runs the process, forwards SIGTERM; TCC names it
nix/                 locket's package, checks and development shell
```

The lockets this locket deploys live in `~/code/infrastructure`, a separate repository.

## The model

The declaration keeps five rules:

1. A locket's file states machines only: `[locket]`, `[roles]` and `[hosts.*]`, and no other
   table.
2. Everything else is a folder beside it, each entry one whole thing: `modules/<module>/`, which a
   host's `modules` names; `users/<user>/`, which a host's `users` names; `apps/<app>.nix`, which a
   host's `apps` names; and `accounts/<provider>/<account>.toml`, which a cloud host's `project` or
   a domain something uses names.
3. A fact lives with the thing it is about.
4. Every name is checked both ways: a name with no entry is refused, naming the file to write, and
   an entry nothing names is a note of `diff` (`declaration::Locket::unnamed`).
5. Nothing is defaulted or guessed.

- **Layout.** A locket is `locket.toml`, which states its `name`, or a file `chain/<name>.toml`,
  named by its stem; `chain` is no locket's name. `accounts/`, `apps/`, `modules/` and `users/`
  sit beside it and are shared by a chain's lockets. `locket` finds the nearest `locket.toml` or `chain/`
  from the current directory or `-C`; a command that runs on a host with no files reads
  `/etc/locket/membership.toml`. `locket new` writes `locket.toml`, `new chain` moves it to
  `chain/<name>.toml`, and nothing derived from the name changes.
- **The locket's file.** `[locket]` names `nixpkgs`, `nix-darwin`, `relay`, the `state-version`
  of each class of host the locket has (a host states none) and `modules`, those whose parts'
  `locket` module states what the locket holds beside its hosts (none when absent); the file also holds the roles, each a
  list of hosts: `store`, whose hosts hold the object store and whose first holds the log, and
  `builder`, NixOS hosts in order (a Mac may be a `store` host), and `gateway`, the public edge, one
  Google Cloud host at most. The topology keeps the log's host
  and the object set, derived from `store`; `store = { log = [...], object = [...] }` is the form a
  later split takes. The file also holds the hosts, each stating all it takes: `system`,
  `description`, every module in `modules`, every user in `users` (none, no accounts) and every
  app in `apps` (none, no apps); there are no defaults. A host's `system` is its platform, or the table of the Mac (`hypervisor`) or Google
  Cloud project it runs in. A module, `modules/<module>/`, is a folder of parts and nothing else:
  each `<part>.nix`, or `<part>/default.nix` beside the part's data, `home/` (plain files placed in
  homes), `secrets/<name>.secret` (its own secrets, each sealed under the key) and any file its
  `default.nix` reads. A user's folder, `users/<user>/`, is one part. Each part is `{ inputs?;
  nixos?; darwin?; locket?; }`; `declaration::tree` walks them and refuses any other shape, naming
  the path. `lib.compose` imports a host's class's module of each part it takes, and `lib.locket`
  evaluates the `locket` module of each part of `[locket] modules` with `lib.evalModules`.
  An app, `apps/<app>.nix`, is a plain attribute set of strings, `{ source = "<flake reference>";
  domain = "<domain>"; }` with `domain` optional, which `declaration::app` reads with rnix and
  refuses in any other shape; a domain no zone of `accounts/cloudflare/` holds is refused. Each app
  a host lists is the generated flake's input `app-<app>`, pinned in the lock like a module's input
  and moved only by `locket update`; locket never creates or changes an app's repository.
  `declaration` is the one reader; `build` evaluates each host through the generated flake, whose
  lock sits beside the locket's file, `locket.lock` or `chain/<name>.lock`.
- **The tool deploys itself.** The generated flake's input `locket` is the running binary's own
  source: the package is built with `LOCKET_SOURCE`, the `path:` reference of this flake's source
  in the store, which the binary references and so keeps in its closure
  (`build::inputs::source`; a cargo build names its own checkout). The configurations, the
  records and the hosts' processes are therefore of the deploying binary's commit, and the lock
  follows the binary. No input pins locket and no schema number is compared: one commit writes
  the flake and composes it. Upgrading is installing a new `locket` and deploying.
- **Identity.** `Seed<Root>` (the key) → `Seed<Locket>` (a locket's, by its name) → `Seed<Host>`,
  BLAKE3 derivations by name under fixed context strings: those with values keep the word `belmont`,
  since changing one changes every id and unseals nothing; a new one says `locket`. A seed's id is
  the public half of its endpoint key. `Seed<Locket>` also derives `Seed<Log>`, apart from any host,
  sealed to the first `store` host, which holds the log; its id names the log. A NixOS host's
  credential (`/boot/locket`) holds its seed, the locket's names and id, the log's id and the relay;
  a Mac derives its own from the key. `deploy` holds each NixOS host's credential to the derived one
  over `locket ssh root@<host>`: one that differs is rewritten and the host's process restarted
  (`diff` shows `~ <host>` with `credential`); an unreachable host is listed and checked by the next
  `deploy`. A NixOS host also holds its credential to the relay the newest `Declaration` states
  (version 2): on a difference it writes `/boot/locket` again on that relay and ends, and systemd
  starts it on it (`daemon::relay`). A renamed host or locket is another one, created anew. A host
  admits the hosts the newest `Declaration` names and any `locket` the locket's key signed.
- **Hosts.** Every host runs `locket daemon`, one process over its service manager (systemd on
  NixOS, launchd on a Mac), which follows the log, switches the host and reports what it runs. Each
  kind of machine comes to exist one way (`bin/locket/src/create.rs`): a Mac by `deploy` on it; a
  machine of its own from the image `locket build image` writes below `~/.cache/locket/`; a guest by
  `deploy` on its Mac, run by the hypervisor (an input of locket's flake); a cloud host by
  `deploy`'s accounts section, in the project its `system` names, which
  `accounts/google-cloud/<project>.toml` declares. A cloud host holding `builder` needs about 8 GB
  of memory, to build locket, as `declaration::Role::Builder`'s definition states. A Mac's system
  writes each guest's file for the hypervisor (`crates/build/nix/modules/darwin/guests.nix`, its
  keys in the hypervisor's CLAUDE.md "Interface") from the guest's `system` table, `memory`,
  `disk`, `shares` and `nested-virtualization`, and from the guest's own system its devices, `crates/build/nix/modules/devices.nix`'s options:
  `locket.displays`, the windows of its desktop, a `u32` as the hypervisor reads it, and
  `locket.sound`, which modules set and a host that is not a guest is refused. `lib.compose` takes
  the locket's systems by name, and a darwin host reads each guest's devices of them; a guest's
  system reads nothing of its hypervisor's. The hypervisor powers a guest with a display off at stop
  instead of saving it; `diff` names a change of a guest's memory, disk, displays or sound, and that
  power-off where a guest gains a display. A guest's vsock socket runs `locket sshd`
  (`hypervisor connect` from its Mac): the one way into a guest whose process does not serve, as a
  guest listens on no TCP port.
- **Images.** A new NixOS host boots the base image of its platform and state version, which
  composes no host and is the same for every host of them, whenever the locket can then deliver
  its system: when the log answers it, because another host holds the log, and a builder other
  than the host builds its system. It boots, reaches the log, is admitted once a `Declaration`
  names it, installs its system and switches, as from any system to the next. Only the bootstrap
  boots its own image, which carries its whole system: the host that holds the log, and a host no
  builder but itself builds (`build::boots_own_image`). An image carries no credential until it
  is given one: `Image::stamp` writes it into the ESP of a guest's or a machine of its own's disk;
  otherwise a NixOS host's system takes it at boot, when `/boot/locket` is absent, from the file
  `locket` of a FAT volume labelled `locket` (`build::volume`), writes it to `/boot/locket` and
  removes it from the volume. A cloud host's instance boots its image, which the locket keeps in
  the project as `<locket>-<digest>` for every instance of it, imported by the first creation
  that needs it from the machine running `deploy`, and the volume as a second disk; the machine
  running `deploy` refuses an image the project lacks and it cannot build before it changes the
  project. Every object locket makes in a Google Cloud project is named `<locket>-<host>` (the
  network `<locket>`) and belongs to one locket by a mark carrying the locket's id, its
  `description` (a staging bucket's labels); a read lists the locket's marked objects as their
  kinds and leaves those of its chain's other lockets, so a project holds a chain's lockets.
  Everything else of the kinds locket manages (network, subnet of a custom-mode network, address,
  firewall rule, instance, a disk no instance uses, image, bucket) is undeclared and removed:
  `diff` shows each as `- google-cloud/<project>/undeclared <kind> <location>/<name>` and
  `deploy` deletes them in reverse step order; an object marked by a locket outside the chain
  fails the read, named; an object Google made for a service of its own (`goog-*` labels, a
  managed instance group's `created-by`, `gke-*`/`k8s-*` rules) is a note and left. A machine
  of its own can take its credential the same way from a USB stick formatted FAT, labelled `locket`,
  holding the credential as `locket`.
- **The log.** One totally ordered store of records, each under a topic, written one way
  (`Writer::commit` of a `log::Batch`: records of any topics stored whole or not at all, each
  conditional on its topic's newest when asked, held to the log as it stood before the batch, as
  etcd's `Txn` compares) and read one way (`Log::fold`). A batch is one fjall write batch in one
  journal entry, so no crash stores part of one; a replica, which may hold part of a batch, leads
  only from the end marker. Batches are stored at least once, so every fold is idempotent.
  Records: `Declaration` (topology, each host's derivation, closure and builder), `Deploy` (a
  build's result), `Status` (what a host runs or failed to switch to), `Diagnostic` (a journal
  entry), `Progress` (a stage of a host's way to its system, build, fetch, switch or confirm, with
  its counts: derivations built as nix's `Builds` activity reports them, bytes of the closure
  held), an app's `Entry` on its own topic `<app>/<name>` (a key's value, the newest entry of the
  key as a Kafka Streams changelog topic holds it, and the blobs it names) and its `Position` (the
  newest record of one input its host has handled, committed in the batch of its entries, and the
  topics they wrote), a `Job` (derivations `locket build` submits, or its withdrawal) and a `Run`
  (a builder's take of a job, then its outcome). Every decision is a method of `protocol::fold::Ref` and reads time only from records, so
  a log replays to the same decisions. Every persisted value is an `identity::Format`: a version,
  then postcard.
- **Moving the log.** The log's host binds a second endpoint under `Seed<Log>`'s key, serving
  admission and the log. iroh authenticates the key it dials, so the id names the log, not a host,
  and the process that orders appends can change without a credential changing. Naming another host
  first in `store` moves the log; the host the newest `Declaration` names serves it: it follows the
  log into its own store until the previous holder ends it, then serves it, as Kafka moves a
  partition's leader. Every other store host's process is a replica: it follows the log's id into
  its own store without end (`Start::Replicate`), holds no seed, and reads and writes at the log's
  holder; after a move its stream ends and it dials the log's id again, which the new holder
  answers. A replica named first holds the log already, so its follow is short.
  - A store leads, is a replica, or has ended (`log::server::Mode`, in the store's meta keyspace).
    Converge creates a named host's store as a replica before it switches to the system carrying
    the log's seed. Admission answers how an endpoint follows (`log::Follower`): the named host as
    the successor, which alone reads the end marker and counts as caught up, each other store host
    as a replica.
  - A process holding the seed starts by one rule (`daemon::seat::start`): an absent store
    bootstraps; any other store asks the log's id first. Opened: follow to the marker, then serve.
    Refused: plain. Unanswered: a replica waits, an ended holder serves the stream to the named
    host only, a primary serves.
  - A follower folds its own store, so its `Status` for the `Declaration` naming it proves it holds
    that record. Once the log holds that `Status` (`Ref::successor`), the holder ends the log on its
    store in the batch that stops its appends, and sends the remaining records and the end marker.
    Acknowledged, it becomes a replica and its process ends, restarting as a replica while it is a
    store host and plain otherwise; unacknowledged for `log::ANSWER`, its process ends and the rule
    decides again.
  - The follower leads from the marker in the same process, at the same id and offsets, binding
    the log's key before it acknowledges. A holder keeps its system until it has handed over
    (`Ref::next`).
  - `diff` and `deploy` refuse to move a log that answers unless both hosts have reported a
    `Status`.
- **Apps.** An app is a component of the world `locket:app/app` (`crates/app/template/wit/app.wit`, the
  one copy, which `app` binds and `new app` writes), exporting `wasi:http/handler`, the handler,
  or both. The host hands it a record (`app::App::handle_record`), one per instance; it reads its
  state (`state.get`, the newest entry of a key of its own topics) and blobs as streams
  (`blobs.read`, `blobs.add`), so a blob of any size passes through bounded memory, the
  instance's memory being a setting of `app::Apps`; it answers done with its outputs, retry or
  reject. An output names a topic of the app's and only blobs the call named or added.
  `daemon`'s `tasks::apps::Runner` hands an app its inputs' records in offset order, a failure or
  a retry again after a backoff, and commits the outputs and the app's `Position` in one batch; a
  blob an output names stays tagged `produced/` on the running host, set before the commit, until
  a store host holds it, and the next record waits for that. Each store host's `Keeper` tags
  `app/` the blobs of each key's newest entry and fetches them from its author, so a superseded
  entry's blobs are released. An app's logic is plain functions
  that its own `cargo test` tests on the native target, with the bindings a shim over them; the
  template depends on nothing of locket; the flake builds its component, its tests passing,
  which locket's in-process tests load (`LOCKET_TEMPLATE_COMPONENT`).
- **Deploy by pull.** `deploy` plans, prints what `diff` prints, asks once on the terminal when
  something changes (`-y` skips the question; with no terminal and no `-y` it is refused), builds
  what the machine running it builds (its Mac's system, the images of the machines it creates)
  before anything changes, creates absent machines, then publishes: it appends the `Declaration`
  and serves each derivation's closure until a store host holds it. A builder installs the derivation closure, builds, appends a `Deploy`. A host installs its
  system's closure, switches, appends a `Status`. A Mac has no builder: it builds its own. A
  closure is one iroh-blobs hash sequence, verified by BLAKE3. One path installs it: the blob protocol
  (`object::ALPN`) from the providers, the closure's producer among them, into a store host's blob
  store and from there, or, on any other host or when a store host's blob store holds a closure
  whole but fails to read a blob (a data file lost under it), straight into nix's store. Each appends a `Progress` as its
  stage changes and at coarse steps within one, best-effort through one task per process
  (`daemon`'s `tasks::progress`), so an append never delays or fails a deployment; `status` shows
  the furthest toward the newest `Declaration` until the host's `Status` names its system.
- **Build jobs.** `locket build` evaluates its targets (flake outputs, or a host's image) to
  derivations of one platform and submits a `Job`, serving each `.drv` file's closure as `deploy`
  serves a host's; a builder of that platform, `Platform::CURRENT` (no emulation), takes the
  oldest open job by appending its `Taken` run conditional on the `run` topic's newest, so one
  builder takes it, builds through the same installer as a host's system, and appends the
  `Finished` run: the build log and each output's closure as blobs, kept for its newest 16 jobs.
  A builder runs one job at a time; a job is refused after a minute untaken only while no job of
  its platform runs. An interrupt appends `Withdrawn`, which stops the build. With no builder of
  the platform among those the locket's file declares and the log's newest `Declaration` names,
  or a log that does not answer, the machine asking builds with its own nix; where only a
  membership names the locket, any builder of that `Declaration` counts. A host's system is not
  a job: `deploy`'s build is assigned by the `Declaration` to one named builder, rooted per host
  and released on reassignment, superseded by the next `Declaration` rather than withdrawn, and
  its result is the `Deploy` the hosts' processes of the previous release read; making it a job
  would change `Declaration` and `Deploy` over two releases for no capability gained.
- **Secrets.** A host reads only the secrets its configuration names, and only its listed modules'
  and users' own. `systemd.services.<unit>.secrets = { <name> = "sealed" | "derived" | "ed25519";
  }`: a sealed name is the own `<part>/secrets/<name>.secret` of exactly one listed module, unique
  across the module's parts, a derived one is `Seed<Host>::derived_secret(name)` (a BLAKE3 label, 64
  hex digits) and an `ed25519` one `Seed<Host>::ed25519_key(name)`, written as PKCS#8 v1 PEM (RFC
  8410), whose public key a `locket.dns` record with `dkim = "<name>"` publishes (RFC 8463); neither
  has a file; one kind per name per host. `locket.secrets.<name> = true | { path; }` gives each user
  the host lists their own `users/<user>/secrets/<name>.secret`, else a listed module's, and nothing
  without either. `declaration` rekeys every candidate for each host (`Readable`, with associated
  data `[source, placement]`); the class's secrets module keeps the named ones in
  `locket.process.secrets`, so no other reaches the closure, each service secret once by name as
  `process::Secret`, and the opener refuses one whose placement is not where it writes it. On NixOS
  the oneshot `locket-secrets.service` alone opens them, on a ramfs behind `/run/locket`: a
  service's at `/run/locket/<name>`, root's, loaded as a credential and restarting the unit when a
  sealed one changes; a user's at `/run/locket/<user>/<name>`, the user's alone, linked at `path` in
  the home. A Mac's process opens its primary user's at its start. `diff` notes
  missing and unread files.
- **The switch.** `locket switch`, a transient systemd unit started through systemd's manager
  over D-Bus (`daemon`'s `systemd::manager`, `zbus_systemd`'s proxies), records its trial, activates as
  `switch-to-configuration test`, and commits the profile and boot entry once the process has
  folded the log while running the target; otherwise it reactivates the previous system and the
  host appends a failed `Status`. systemd-boot's boot counting covers a system that fails at boot.
  A Mac switches through `darwin-rebuild`'s commands, with no trial, in a process group of its own
  holding the lock of its output.
- **SSH.** `locket ssh` is the one way into a host: russh's client in the binary
  (`ssh::Session`) speaking to one OpenSSH `sshd -i` per connection, with keys the host's seed
  derives. The client holds the host to its derived host key and authenticates with the derived
  user key, so no `known_hosts`, agent, key file or client configuration exists. From a Mac to
  its own guest over `hypervisor connect`; otherwise over iroh. A terminal session is a PTY with
  the local terminal raw until it ends, its size followed and SIGINT, SIGTERM, SIGHUP and SIGQUIT
  sent on; a command's streams are bytes as they are; the remote exit status is locket's, 128
  plus the number of a signal that ended it. Nothing runs OpenSSH's `ssh`, so nix's `ssh-ng://`
  store does not reach a host: a build on a host runs there over `locket ssh` (below).
- **Accounts.** `accounts/<provider>/<account>.toml`, one file per account beside the provider's
  sealed token; a directory there is refused, naming the file. A Google Cloud project is an empty
  `<project>.toml`; a cloud host names its own, and one the accounts do not declare is refused. An
  account matches its declaration: removing a declared thing removes it, and `archived = true`
  keeps a repository and freezes it; `diff` is where a removal is seen before it happens.
  `deploy` reads what each account holds and creates, updates, replaces and removes. Each kind
  states its rules once as a `kind::Info`; each provider implements `Provider`. The host of the
  owner's source is a forge (`provision::forge::Forge`: its owner's file, kinds, steps and
  client); GitHub is the one forge, and nothing outside `provision::github` names it. An app's
  `source` and every input are flake references, which name no forge.
- **Requirements.** A NixOS host's modules state what it needs of the accounts (`locket.names`,
  `locket.dns`, `locket.resend`, and the ports `networking.firewall` admits), which
  `crates/build/nix/modules/nixos/accounts.nix` reads into `locket.requirements.accounts`; the
  locket's own modules state the records that use no host's name in their `locket.dns`, which
  `lib.locket` evaluates. `Declared::with_requirements` derives the resources: the cloud host's
  firewall rule, each record in the zone that contains it, marked by its comment `locket <id>
  <host>` or, the locket's own, `locket <id>`, and each Resend domain as an account managed with
  the sealed key its `key` names. A zone's records are stated only by what uses each name, so a
  zone's file holds its settings and bot management, and `[[records]]` there is refused. A zone's
  client reads its unmarked records and the locket's own, so other lockets' records stay theirs;
  a record nothing states is removed, and an unmarked one that becomes stated is marked by an
  update. A record that waits on another resource (an address, a Resend
  domain) is `Change::Pending` on it and the pass makes it in a second round. Nothing is stored: the
  configuration of the system the log's newest `Declaration` names for each host holds its Resend
  domains with their keys rekeyed for it, and a domain no host states any longer is removed with
  that key. No zone or Resend account is read when a host or the locket's modules fail to
  evaluate.
- **The gateway.** `[roles] gateway` names the locket's public edge; `declaration::Role::Gateway`'s
  definition states what it does, requires of its host and of the locket, enables, and when it is
  needed, and a refusal prints it: a host running an app with a `domain` or stating
  `locket.listeners` needs it; its host is a cloud host, the one kind whose address locket knows;
  a second host is refused, since a name has one address and TLS-ALPN-01 validates at whichever it
  reaches; beside it, `deploy` refuses a name on another host and a public port on another cloud
  host but its endpoint's UDP port. The role lives in the locket's file alone:
  `build::configuration::process` renders the gateway's `process::Gateway` (each host's id by
  name, each app's domain with the app and its hosts) into its closure, and
  `crates/build/nix/modules/nixos/gateway.nix` adds every host's `locket.listeners`, read through
  lib.compose's `systems`, opens 80, 443 and each listener's port, which no other module opens,
  and adds each domain and listener name to `locket.names`, so the cloud firewall rule and the
  address records derive as any host's. Evaluation refuses a port two services claim unless each
  opens with TLS under a name of its own (80 is the gateway's, 443 its apps' too), a listener name
  that is an app's domain, and a listener in a locket with no gateway. No record or wire carries
  the role; once the relay or outbound traffic need it in the log, it enters the `Topology` over
  two releases, as "Stability" states. The daemon serves `gateway::Origin` on ALPN
  `locket/http/0` and `gateway::Listeners` on `locket/tcp/0` on every host, each to hosts of the
  locket alone, and, given `process.gateway`, `gateway::Gateway` on each port it serves. HTTPS:
  TLS per app domain by the ClientHello's name, each certificate by ACME (TLS-ALPN-01 on 443,
  Let's Encrypt), cached with the account key below the state directory's `gateway/` and issued
  again when lost; each request goes as HTTP/1.1 over one iroh stream to the first host of its
  app that answers, or in process on the gateway's own host, with `Forwarded: for="<client>"`,
  which an origin believes from a host of the locket alone (`app::Caller::Client`). TCP: a
  connection goes to the listener its ClientHello names where the port's listeners open with TLS,
  else to the port's one listener, behind a PROXY protocol v2 header naming the client, the
  gateway's port and, as `PP2_TYPE_AUTHORITY`, the listener, to its loopback port on its host;
  the service trusts the header from 127.0.0.1.
- **Journal.** `locket logs` reads a host's journal as a query, not as records: journald holds
  the entries, so nothing is stored twice. `protocol::journal::Protocol` is one irpc request on
  ALPN `locket/journal/0` (unit, since, until, follow) answered by a stream of `Diagnostic`s,
  the record a forwarded entry is; a NixOS host's `Platform::journal` serves it
  (`daemon::systemd::journal::Server`) to every endpoint admission admits, and a Mac's serves
  none. The forwarder and the query read the journal one way, `journal::Read` (matches, a start
  at the head, after a cursor or at a time, an end time, follow), on a thread of their own
  through libsystemd's sd-journal.
- **Commands.** `deploy`, `diff`, `status`, `ssh`, `new`, `seal`, `update`, `build` and `logs`, flat,
  with `-C <DIR>` the one option, take a locket as an argument where one is needed (`ssh` as
  `<locket>/<host>` when a host's name is not unique on the chain). The plumbing a unit or host
  runs (`log`, `daemon`, `switch`, `sshd`) is hidden and listed by `locket help --all`.

Not built: deploying every locket of a chain in one command; a locket key handed to someone who runs
one locket; recovering a log whose named host is gone for good, as promoting a replica without the
holder's hand-over; reads served by a replica; moving the log to a host the same `deploy` creates;
trial activation on macOS; tunables; compaction of the `progress` topic, whose superseded records
the log keeps; catching a record two lockets of a chain both derive; removing a Resend domain whose
host's previous system the machine running `deploy` does not hold or whose key no longer opens; a
mark on a Resend domain, so two lockets sharing one Resend team remove each other's domains;
hosts running apps: an origin has no apps and answers 404; `status`'s roles column, read from
the topology, which does not hold `gateway`; an app's outbound HTTP through the gateway, the
host's `wasi:http` outgoing hook dialling the gateway over iroh, built when hosts run apps;
authority over the apps' topics: any host writes `position` and `<app>/<name>` until the
`Declaration`'s next version lists each host's apps; running an app on a host, which needs the
process configuration to name each app's component and inputs; one host per app, which a
conditional commit on the app's position would hold. A third-party service's own outbound
connections are not routed by locket: they are its module's concern. The credential's second
release: this one reads a `Declaration` stating its relay (version 2) and writes version 1; the
next has `deploy` state the relay (`Declaration::with_relay`), publish a relay change through the
old relay and have `diff` wait on each host's `Status` on the new one, and deletes
`bin/locket/src/credentials.rs`, its `Remote`, and the `credential` change of `diff`; the release
after reads version 2 alone and drops version 1's `Fields`/`First`.
Stored on purpose: a host's journal cursor and a switch's trial, and the mode of a log's store.

## Invariants

| Invariant | Held by |
|---|---|
| Decisions are pure | `crates/protocol/clippy.toml` refuses `now()`; `protocol/tests/replay.rs` |
| Illegal states do not compile | `crates/*/tests/ui`, held by `trybuild` |
| A persisted value has one encoding | `protocol/tests/golden.rs` and each format's known-answer test |
| Nix reads what Rust writes, and Rust what Nix writes | `build/tests/configuration/`, `BLESS=1`; `build/tests/composed/`, the `configuration` check's `composed` |
| Failures are records | `deploy::locket::{failed_build, failed_switch}`; the log client's and the daemon's tests |
| Derived, not stored | `deploy::locket::wiped_state`; the builder's out-link test |

## Where the next thing goes

- A place a host runs: a variant of `declaration::Machine`, and its row in
  `bin/locket/src/create.rs`.
- A kind of host: a class in `crates/build/nix/compose.nix` with its `modules/<class>/`, and a
  `Platform` in `daemon`.
- A role: a variant of `declaration::Role`, its `Definition` (what it does, what it requires of
  a host and of the locket, what it enables, when it is needed) and the hosts it admits; a refused
  host prints that definition.
- A record: a `log::Payload` with its topic, its writers in `protocol`'s `Writers::of`, its
  decisions on `protocol::fold::Ref`, or, for a topic folded apart as `job` and `run` are, pure
  functions beside its fold.
- A provider: a module of `provision` implementing `Provider`, each kind with its `Info`; a
  forge: a variant of `provision::forge::Forge`, its module's owner file, kinds and client.
- A secret a NixOS unit reads: `modules/<module>/<part>/secrets/<name>.secret` and
  `systemd.services.<unit>.secrets.<name> = "sealed"`, or `"derived"` or `"ed25519"` with no file
  (`crates/build/nix/modules/nixos/secrets.nix`), read at `%d/<name>`.
- A device a guest's hypervisor gives it: an option of `crates/build/nix/modules/devices.nix`, its
  key in `crates/build/nix/modules/darwin/guests.nix`, and its words in
  `SystemConfiguration::changes`.
- A kind of value a host derives by name: a context label beside `DERIVED_SECRET` in
  `identity::seed`, through `Seed<Host>::derived`.
- A thing a host's configuration requires of the locket: a field of `build::Requirements`, read
  by `diff`.

## Working here

- Tools load through direnv. While writing, `cargo check -p <crate>` and `cargo test -p <crate>`;
  the workspace's log crate is `-p log@0.0.0`.
- The rapid gate, before every merge, built on a builder of the locket: `locket build
  .#checks.aarch64-linux.{treefmt,clippy,tests}`.
- The build gate, every check: `locket build $(nix eval --json .#checks.aarch64-linux --apply
  builtins.attrNames | jq -r '.[] | ".#checks.aarch64-linux.\(.)"')`.
- Tests are in-process Rust. Design them so the suite runs in seconds; test behaviour that will
  stay, not code likely to be replaced. No VM tests.
- A locket is tested in one process, on Linux and macOS and in the build sandbox:
  `bin/locket/src/deploy/locket.rs` runs `deploy`'s steps against hosts that each run
  `daemon::test_utils::serve` on a `Platform` of the test's, over a `nix::test_utils::Store` (nix's
  worker protocol, in memory) and iroh on loopback. The real machines alone show NixOS's switch,
  trial and boot counting, a Mac's launchd and switch, `locket ssh` sessions, relays and direct
  paths across networks, a booted image, and the journal's forwarding.
- macOS-only code compiles on the Mac, in a Mac-local clone: `locket ssh laptop -- sh -c 'cd
  <clone> && nix develop -c cargo check -p daemon -p locket --all-targets'`.
- Never run a locally built `locket deploy` in `~/code/infrastructure`; measure in a scratch clone.
- Never read or print a key, token or `*.secret` file.
- A credential a host, a service or a user on it needs is a part's or user's own
  `secrets/<name>.secret` that the host's configuration names (`systemd.services.<unit>.secrets`
  or `locket.secrets`), or a derived one: sealed in the repository, opened by that host's key,
  placed at its path, and found there by the tool that needs it. Nothing reads a secret out
  for a caller, and no token is passed by hand or per command.
- A provider account changes only through its files under `accounts/` and `deploy`; `diff` reads
  its state. No provider CLI, dashboard or one-off API call changes or inspects what the locket
  holds. An account's token under `accounts/` is never placed on a host; a module's own sealed
  secret may also be what `deploy` uses for a provider resource the module declares (Resend).
- A value one account requires of another, such as the DNS records a mail provider asks of a zone,
  is derived by the tool, not copied by a person; where that is not built, `diff` prints the value
  in full.
- A command or flag is added only when a declared file and `deploy` cannot do the thing.

## Conventions

- Writing follows Rust RFC and std rustdoc idioms. Comments state what the code does: concise,
  technical, affirmative; never history or alternatives.
- `README.md` holds what a user starts from: the terms, the file `locket new` writes, the roles,
  the components and the commands. How a component works is its crate's crate-level rustdoc; the
  locket's files are `declaration`'s; a command's behaviour is its help.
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
- Versions: the release version is one line in `nix/package.nix`; the crates are `0.0.0`. A
  persisted form that changes bumps its `identity::Format` version.
- Conventional commits; a breaking change carries `!`. No attribution trailers.

## Stability

Hosts upgrade through the log: a host on release N-1 reads release N's `Declaration` to switch to
N, its `Deploy` for the closure, and on a move a holder reads its successor's `Status`. So every
change to a record or to the log's wire reaches the hosts in two releases: release N reads
version K+1 and still writes K, and N+1 writes K+1. Release N serves and reads N-1's records and
wire, and N-1's daemon reads enough of N's records to switch to N. On the wire, `log::ALPNS` lists
this release's ALPN and the previous one's: a server accepts both and a client offers both, and
the previous one's requests (`locket/log/3`'s `Append`, one record at a time) go one release
later. `protocol/tests/golden.rs`'s `previous_release_reads_what_this_build_appends` holds the
records on that path to the last tagged release's bytes, and is updated at each release. A new
topic is off that path: a previous release's daemon never folds it, and its log host takes it from
a signed process alone, so the apps' `position` and `<app>/<name>` topics are written once the
log's host runs a release that admits hosts to them; likewise a builder's `run` records, so
`locket build` refuses a job no builder took until the log's host and a builder run a release
with jobs.

## Release

1. The rapid gate, then the build gate (above): the package, clippy, every test with the
   compile-fail tests and doctests, and the module evaluations, in the sandbox.
2. Bump `version` in `nix/package.nix`, add the release to `CHANGELOG.md`, commit `chore:
   release <version>`, tag `v<version>`, push both.
3. In `~/code/infrastructure`: install the release's `locket`, then `locket diff` and
   `locket deploy`, and commit the lock it wrote.
