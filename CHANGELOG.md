# Changelog

## 1.0.0

belmont is now locket, at github:something-in-reality/locket. This release changes what belmont
1.1.1 read and wrote; nothing reads belmont's paths, units or lock files, so a running host is
installed again or moved by hand.

### Breaking

- The command is `locket`, and everything named `belmont` is named `locket`: the flake, the Nix
  options (`locket.*`), the unit and launchd job, `/var/lib/locket`, the credential
  `/boot/locket`, the ssh configuration under `~/.ssh/locket/`. A host's membership is
  `/etc/locket/membership.toml`.
- The commands are `deploy` (was `apply`), `diff` (was `plan`), `status`, `ssh`, `new`, `seal`,
  `update` and `image` (was `build`). `new` replaces `seed`. `log` and the commands hosts run are
  listed by `locket help --all`.
- The one option is `-C <DIR>`. `--cluster` is gone: `deploy`, `diff` and `status` take the
  locket's name as an argument, and `ssh` takes `<locket>/<host>` when a host's name is not unique.
  `--seed` is gone.
- The key is `~/.config/locket/key`, or the file `LOCKET_KEY` names; it was
  `~/.config/belmont/seed` and `BELMONT_SEED`. Its contents are unchanged: move the file.
- A locket is `locket.toml`, which states its `name` in `[locket]`, or `chain/<name>.toml` in a
  chain of several; it was `clusters/<name>.toml`. The table `[cluster]` is `[locket]`, and the
  lock sits beside the file, `locket.lock` or `chain/<name>.lock`.
- A host's membership, `/etc/locket/membership.toml`, holds its identity as `[locket]`; it was
  `[cluster]`. A host reads the new table once it runs a system of this release.
- The project of every cloud host that states none is `[defaults] project`, beside the other
  defaults; `[locket]` holds no `project`.
- `services/` is `accounts/`. A secret's path is part of its seal, so each provider's token is
  sealed again at its new path:
  `locket seal accounts/<provider>/token.secret --from services/<provider>/token.secret`.
- `[locket]` names no locket input. The hosts run the locket built from the same source as the
  `locket` that deploys them, and the schema number and `update belmont` are gone: upgrading is
  installing a new `locket` and deploying.

### Added

- `locket new` starts a locket here and creates the key when there is none, never replacing one.
  `locket new chain` makes a locket a chain by moving `locket.toml` to `chain/<name>.toml`, and in
  a chain `locket new <NAME>` adds a locket. `chain` is a reserved name.
- `locket seal` at a terminal asks for the secret without echoing it; otherwise it reads standard
  input to its end, as before. `seal --from OLD` takes any path in the locket, so a file sealed at
  a path that is no longer a secret's is sealed again at one.
- Outside a locket a command says so: `not in a locket: no locket.toml or chain/ here or above;
  run locket new`.

### Unchanged

- Every host's keys and ids, the log's id, and every secret sealed under `modules/` or `users/`:
  they derive from the key and the locket's name as before.

## 1.1.1

### Fixed

- `apply` watches an object host again after its connection is lost, so a host that restarts
  during `apply` no longer ends it with a false delivery failure.
- A cloud host this machine cannot build is refused before its project changes, in `plan` as well
  as `apply`, and the refusal names the remedy.
- `apply` no longer checks the credential of a cloud host it is about to create.
- A `[roles]` table that names no `object` host is now reported as such.
- A cloud host's disk and archive are staged in `$TMPDIR` or `/var/tmp`, no longer in `/tmp`.

The schema is unchanged (5).

## 1.1.0

### Breaking

- Schema 5. A cluster's lock and the applying belmont must both be 1.1.0: run `belmont update
  belmont` in the declaration, then `plan` and `apply`.
- The log has an id of its own, derived from the cluster's seed, and no longer the id of the host
  that holds it. Every credential names it.

### Added

- A Mac may hold the `log` and `object` roles; only `builder` is refused on a Mac.
- The log's host serves the log at the log's id, on a second endpoint, and every other host dials
  that id.
- `apply` holds each NixOS host's credential to the declaration's, and `plan` shows a host whose
  credential differs as `~ credential`. A host that does not answer is checked again by the next
  `apply`.

### Changed

- `plan` and `apply` refuse to move a log that answers.
- A closure that is not there yet, because an object host has not pulled it, is retried and no
  longer recorded as a failure. A blob that fails verification stays a failure.
- belmont's unit starts before home files are placed, so their links to secrets find their source
  at boot, and no longer waits for `network-online.target`.
- The cluster test runs in one process; the VM cluster test is removed.

## 1.0.0

The first release whose command line, declaration and persisted forms are stable.

### Breaking

- A host states where it runs as one value, `system`: a platform for a machine of its own, or the
  table of the hypervisor or the project it runs in. `hypervisor`, `memory`, `disk`, `shares`,
  `project`, `zone` and `machine-type` are keys of that table, no longer of the host. A cloud host
  follows its machine type's platform. Schema 4.
- `belmont ssh` replaces `belmont exec`. Each `ssh` opens its own connection; on a Mac a guest of
  that Mac is reached through the hypervisor's channel.
- `apply` creates what is absent, one way per place a host runs: a guest's disk on its Mac, a cloud
  host's instance; `build` writes the image of a machine of its own and refuses the other kinds.
- One host process for NixOS and the Mac. On a Mac, secrets are placed as on NixOS and state moves
  out of `~/Library/Application Support/belmont/<cluster>/`.
- A host binds the hosts' UDP port or fails naming it.

### Added

- Per guest: `nested-virtualization` (`/dev/kvm`; the guest is shut down at a stop, otherwise its
  memory is saved) and `sound` (the Mac's speakers and microphone).
- `belmont seal <PATH> --from <OLD>` re-seals a moved secret from the seed.
- `plan`, `apply` and `status` describe a host with one line from one mapping.
- An R2 bucket whose jurisdiction or location changes is planned as a replacement; a proxied
  Cloudflare record with a TTL is refused when the declaration is read.

### Stable in 1.x

The commands, `-C`/`--cluster`/`--seed`, exit codes and the marks `+ ~ - = ?`; the declaration's
layout; every persisted record, credential and sealed file; `/etc/belmont/cluster.toml`,
`~/.ssh/belmont/` and `/var/lib/belmont/guests/`. Not stable: the crates' Rust interfaces, the Nix
modules' internal options and the wording of `plan`.

### Upgrading from 0.68.0

Run `belmont update belmont` in the declaration, move each host's `hypervisor`, `memory`, `disk`,
`shares` (and cloud keys) into its `system` table, giving each guest `nested-virtualization = true`
to keep 0.68.0's behaviour, then `plan` and `apply` with 1.0.0.
