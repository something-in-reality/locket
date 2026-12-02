# Changelog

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
