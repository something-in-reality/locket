# The contract of 3.0.0

What the parts of a locket say to each other, and what a person writes, before any of it is built.
Read `locket.nix` first, then `wit/`.

| File | What it holds |
|---|---|
| [`locket.nix`](locket.nix) | A whole locket: every word a locket's file has |
| [`options.nix`](options.nix) | The options that file is checked against |
| [`wit/kernel.wit`](wit/kernel.wit) | The types every interface shares |
| [`wit/deps/database.wit`](wit/deps/database.wit) | Reading and writing events |
| [`key.wit`](../crates/locket/wit/deps/key.wit) | Derived secrets, sealed secrets, and tokens |
| [`connection.rs`](../crates/schema/src/connection.rs) | Who may call what: the one rule |
| [`proposal.rs`](../crates/schema/src/proposal.rs), [`service.rs`](../crates/schema/src/service.rs) | Two new events: a proposed deploy, and a failed service |

The folder is temporary. Each part moves to its crate when it is built, and the folder goes with the
last of them.

## The rule

A caller calls an interface of a component only if the declaration connects the two, and only with
the names the connection lists. The caller is a person, a host's system or a component.

The kernel checks this before the call arrives, so the component that answers checks nothing. A call
takes the name it is limited by as its first argument: a topic, a secret, an audience, a program. A
call that takes no name needs the connection `*`, which is every call. A connection with no names
admits nothing. `http/client` is connected for whole authorities or for `*`: a prefix such as
`api.example.*` also begins `api.example.org.elsewhere.net`.

This replaces the grants, the routes, the roles, the topic modes, the rule that an app may not have
some grants, and the operator's exemption from all of them.

## What each component is connected for

| Component | Connections |
|---|---|
| `edge` | the network; its own directory; `key/open` for certificates; writes `locket.certificate.*` |
| `builder` | any program; writes `locket.build.*` |
| `nixos`, `nix-darwin` | any program and file; writes `locket.switch.*` and `locket.failure.*` |
| `cloudflare`, `github`, `google-cloud` | `http/client` for that vendor's addresses |
| an app | what its owner lists, and nothing else |

A component connected for any program can do anything its host's user can. The connection says so in
one place; it does not pretend to confine it.

## How machines are reached

Components call each other. Programs and people use SSH, which is OpenSSH's own at both ends:
`ssh vm.locket`, and git, rsync, an editor or nix over it.

`locketd` holds one Unix socket for each host, and carries what is written there to that host's
`sshd`, which listens on no port. It admits a person to the hosts that `people.<person>.hosts` lists,
and a host only to fetch builds from the builder.

A host's SSH key is derived from the host's key, and signed by the key its id is the public half of.
An id is thus the one line of `known_hosts` a host needs, and it stays true when the host is made
again. No SSH key is ever the locket's key, which signs declarations.

## Files and builds

A file in the database is kept as long as its event. A build is not one. The declaration already names
each build and the event says it is ready, so a host copies it from the builder with nix, over SSH. The
builder keeps what the newest declaration names. A host that was away asks only for the newest.

## A diff is a test

`locket diff` runs the change in the simulation, from the locket's own files and what was last
observed of the real one, and prints what it does. With the lines a person expects, the same run is a
test. The three differ only in their connections: live, an import leads to the real component; in a
diff or a test, to a stand-in that is held to the same names.

A connection can lead to a stand-in only if everything outside a component is an import. Today the
clock, the programs, the network and the database's disk are set in Rust, a kernel at a time.

## What must not change

A person's sealed files, the passwords derived for their backups, and the credential of each machine
already installed. Known answers in `identity` pin all three.

## What proves it

- `the_release_calls_what_it_lists_and_nothing_else` holds the answers that the model of 2.0.0 gave
  for every call its components could make, and expects them of the connections.
- `each_call_of_the_contract_takes_the_name_its_connection_limits_first` reads `wit/`.
- `nix/checks.nix` evaluates `locket.nix` with `options.nix`.
