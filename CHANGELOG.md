# Changelog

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
