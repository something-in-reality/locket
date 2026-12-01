# Architecture

belmont composes each host's system from one declaration. `belmont apply` publishes the systems to
a log, builders build what it names for the NixOS hosts, a Mac builds its own, and each host
switches itself.
`belmont ssh` is OpenSSH's `ssh` to any host, over iroh. How each part behaves is its crate's rustdoc
(`cargo doc --no-deps --workspace`); a fact a test pins is stated by that test.

## Intent

One seed owns one person's infrastructure: the machines, what they run, and the accounts at
outside services. Three measures decide a design, in this order:

1. **It fits in one head.** A change that adds a concept removes one where it can.
2. **A part can be changed alone.** Each crate has a deep interface and its own tests.
3. **It reads like what it stands on.** nix's, NixOS's, iroh's, systemd's, OpenSSH's and Rust's
   names and shapes, used as their maintainers intend.

State is derived: a system is a function of the declaration, a host of the log, and a decision of
the log's folds.

## The model

**The declaration.** `clusters/<name>.toml` names the inputs, the roles (`log` one host,
`object` a set, `builder` a list), the `[defaults]` every host takes, and the hosts, each with its
`system`, `modules`, `users`, `state-version` and `ports`: a host's `system` is its platform, or
the table of the hypervisor or the project it runs in. A host is what the file says: the modules and users of
`[defaults]`, then its own, from `modules/` and `users/`, which the clusters of a declaration
share; no directory applies by position or by name. Each `.nix` file is
`{ inputs?; nixos?; darwin?; }`, and a `home/` directory holds files placed in each user's home, a
`.secret` file sealed. Every id derives from the root seed and the file: the cluster's, each
host's, the log's. `clusters/<name>.lock` is nix's lock of the cluster's flake, which `build`
derives, in a scratch directory, from the file and the inputs the modules state. `declaration` is
the one reader; `build` evaluates each host through the flake's outputs, each `lib.compose` of the
host's configuration, which nix's evaluation cache answers once evaluated. `belmont` is an input of the
flake like `nixpkgs`: the lock locks it, `belmont update belmont` moves it, and `plan` and
`apply` leave the lock alone. The flake's outputs refuse a locked belmont whose `lib.schema`
(`nix/schema.nix`) differs from the applying belmont's; the number changes with any change to the
configurations, the log's records or the hosts' processes that an older belmont cannot read. Each
system installs the cluster's membership at `/etc/belmont/cluster.toml`, which `ssh`, `status` and
`log` use outside the declaration.

**Hosts.** The topology names every host, and each runs `belmont daemon`, which follows the
log, switches the host and reports the system it runs. A NixOS host has a credential and holds
roles. A darwin host is a Mac, with neither: its seed derives from the root seed the Mac holds,
and its launchd daemon, run as the primary user, serves ssh, writes the user's secrets, and
builds and activates the Mac's nix-darwin system. `belmont apply` on a Mac switches it only to
bring it up: while the log holds no `Status` of it, and when it creates a guest. A guest is a NixOS virtual machine on a Mac, whose `system` table
states the Mac as `hypervisor`, with `memory`, `disk` and `shares`, run by the hypervisor, an input of belmont's flake: one process per guest, a launchd
agent in the primary user's login session, reading the guest's `<name>.toml`, which the Mac's
system writes; the guest imports the hypervisor's module. A cloud host is a NixOS host on a Compute Engine instance, whose
`system` table states `project`, `zone`, `machine-type` and `disk`, its platform the machine
type's, which the services section creates from its own image. A new host boots the base image of its platform, or its own, carrying its credential, and
converges. A NixOS host's `ports` are what it serves to the internet, opened in its firewall.

**Identity.** `Seed<Root>` → `Seed<Cluster>` → `Seed<Host>`, each a BLAKE3 derivation by name; a
seed's id is the public half of its endpoint key, and a host's seed derives its sealing and SSH
keys. A host admits the hosts the newest `Declaration` names and any `belmont` the cluster's key
signed. `belmont seal` seals a file under the root seed, and `declaration` rekeys it for each
host that reads it.

**The log.** One totally ordered store of records on the log's host, each under a topic. One way
to write, `Writer::append`, conditional on the topic's newest record when asked; one way to read,
`Log::fold`. Appends are at least once, so every fold is idempotent.

| Record | Written by | Holds |
|---|---|---|
| `Declaration` | a `belmont` the cluster's key signed | the topology, and each host's derivation, closure and builder |
| `Deploy` | the builders | one build's result: the system's closure, or the error |
| `Status` | every host | the system it runs or failed to switch to, and the belmont it runs |
| `Diagnostic` | every NixOS host | one journal entry of belmont's units |

Every decision over the log is a method of `protocol::Folds` and reads time only from records, so
a recorded log replays to the same decisions. Every persisted value is an `identity::Format`: a
version, then postcard.

**Deploy by pull.** `apply` plans (evaluates each host and prints one line against the newest
`Declaration`), asks every question once, then publishes: it appends the `Declaration` and
serves each derivation's closure until an object host holds it. A builder installs the
derivation closure, builds, and appends a `Deploy`. A host installs the system's closure,
switches, and appends a `Status`. A Mac is assigned no builder: it installs the derivation's
closure, builds its own system, switches, and appends a `Status`, a failed build or switch a
failed one, which stands until the next `Declaration`. A closure is one iroh-blobs hash sequence,
pulled and verified by BLAKE3.

**The switch.** It tries, then commits: a transient systemd unit activates the target as
`switch-to-configuration test` does; once the process has folded the log while running the
target, the unit commits the profile and the boot entry, and otherwise activates the system that
ran before and the host appends a failed `Status`. systemd-boot's boot counting covers a system
that fails at boot.

A Mac's switch is `darwin-rebuild switch`'s, through a sudoers rule for its two commands, with
no trial. An activation reloads the Mac's own daemon when its definition changed, so the
switch's commands run in a process group of their own, which launchd leaves, and hold the lock
of the output they write (`~/Library/Caches/belmont/<cluster>/switch.log`); a process reads the
system the Mac runs only under that lock, so the one launchd starts next waits for the
activation and reports what it left. nix-darwin's activation needs Full Disk Access outside a
graphical session, which macOS grants to the program launchd starts, named by its path and the
hash of its code. launchd therefore starts `belmont-launcher`, which runs the process as its
child and is built by a nixpkgs pinned for it alone (`launcher-nixpkgs`): its store path and
bytes change with neither belmont nor the cluster's inputs, so the permission is granted once.

**SSH.** OpenSSH's `ssh` with `belmont proxy` as its `ProxyCommand`; each stream on a host is
one `sshd -i`, from the OpenSSH in belmont's closure. A host's SSH keys derive from its seed, so
a client holding the root seed knows each host's key by its name. Each `belmont ssh` opens its
own connection. On a Mac, a guest of the Mac is reached through `hypervisor connect` first, the
same sshd over the hypervisor's own channel.

**Services.** `services/<provider>/<account>/` declares the owner's accounts at Cloudflare,
GitHub, Resend and Google Workspace, one file per resource, beside the provider's sealed token;
a Google Cloud project's resources derive from the cluster's cloud hosts: the network `belmont`,
and per host `belmont-<host>`, an address, a firewall rule and the instance, created through the
staged image of the host's disk, which is then deleted.
belmont keeps no record of them: `apply` reads what each account holds, compares it with what is
declared, and creates, updates or lists as undeclared. A removal, a replacement and a change
that destroys, discloses or grants is asked by name. The pass plans again before it changes
anything and makes only a change still as shown. Each kind states its rules once, as a
`kind::Info`, and every provider is one trait, `Provider`.

## Code map

In dependency order.

```
crates/identity/     seeds, ids, names, sealing, the credential, the persisted Format, the version
crates/ssh/          OpenSSH over iroh: the keys a seed derives, sshd per stream, ssh's configuration
crates/nix/          the nix daemon's protocol, evaluation, flakes, profiles, a Mac's switch
crates/log/          the log's client (writer and fold) and its server on fjall
crates/object/       the blob store over iroh-blobs: fetch, per-consumer tags, pull only
crates/protocol/     the records, the topology, admission, the relay preset, the folds and decisions
crates/provision/    services/: the accounts, the plan and its questions, the pass, each provider, cloud hosts
crates/closure/      a nix closure as a hash sequence: added from nix's store, installed into it
crates/declaration/  the cluster file, the tree walk, secrets, services/
crates/build/        the cluster's flake, evaluation, each host's configuration, images and disks
crates/daemon/       `belmont daemon`, a host's process on NixOS and on a Mac, and each one's switch
bin/belmont/         the verbs, the settings, the questions, the layout and live lines, the Mac
nix/                 lib.compose, options.belmont, the NixOS and darwin modules, the cluster test
```

## Invariants

Each is held by a gate, so the change that breaks it fails.

| Invariant | Held by |
|---|---|
| Decisions are pure | `crates/protocol/clippy.toml` refuses `now()`; `protocol/tests/replay.rs` |
| Illegal states do not compile | `crates/*/tests/ui`, held by `trybuild` |
| A persisted value has one encoding | `protocol/tests/golden.rs` and each format's known-answer test |
| Failures are records | the log client's and the daemon's tests; the cluster test's `quiet` |
| Derived, not stored | the builder's out-link test; the cluster test's `wipe` |

## Tests

`nix flake check` is the gate: formatting, clippy with warnings denied, the tests, the doc tests,
the package and the composed system of the platform. `cargo nextest run --workspace
--run-ignored only`, on Linux, runs the tests the build sandbox cannot. The cluster test, `nix
build .#belmont.tests.cluster`, boots guests from belmont's own images on a network with a relay
and a binary cache, and drives them through `belmont`; it runs on x86_64-linux and aarch64-linux, and without KVM under QEMU's emulation, slowly.

## Deliberately absent

- **Not built:** moving the log or the relay to another host, replication of the log, trial
  activation on macOS, tunables.
- **Stored on purpose:** a host's journal cursor and a switch's trial, facts about the machine no
  record states.
- **Trusted as read:** a credential, as an SSH host key is.

## Conventions

- **Types.** Parse, don't validate; standard traits (`FromStr`, `Display`, `From`, `TryFrom`)
  over bespoke methods.
- **Formats.** TOML for configuration, postcard on the wire and at rest, JSON where nix speaks it.
- **Errors.** One `thiserror` enum per library crate; messages lowercase, one line, the thing
  named in backticks.
- **Versions.** The release version is one line in `nix/workspace.nix`; the crates are `0.0.0`.
