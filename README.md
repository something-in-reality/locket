# belmont

Run your NixOS machines, your Mac and your service accounts from one declared directory.

You keep four things: a seed (one secret file every key is computed from), a directory of text
files in git, its lock files, and your data. Keys, systems, builds and running state are derived
from those four, so each can be erased and rebuilt.

```sh
belmont plan        # show what would change
belmont apply       # make the machines and accounts match the directory
belmont status      # what each host runs
belmont exec dev    # a shell on a host, reached by name
```

`belmont --help` lists the rest, and [ARCHITECTURE.md](ARCHITECTURE.md) holds the design. Try it
with `nix run github:something-in-reality/belmont -- --help`.

## Inspired by

- **NixOS**: a machine is a function of its configuration.
- **OpenTofu**: show the plan, then apply it, through each account's own API.
- **git**: one directory, found from wherever you stand, with content named by hash.
- **wasmCloud**: programs as stateless WebAssembly components.

## Where it is going

One loop (declare, plan, apply, converge, observe) covers one more kind of thing at each stage.

1. **Machines**, today: hosts, modules, users, secrets, `exec` and provider accounts.
2. **Data**: your records and files live in the cluster's log and object store, and follow you
   across machines as configuration does.
3. **Apps**: a program is a pure function from records to records, run by wasmtime, with
   adapters carrying the outside world in and out.

The end state: restore the four kept things onto empty hardware, and everything you run comes
back.

Pre-1.0. Licensed under [Apache-2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
