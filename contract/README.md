# The contract of 3.0.0

What the parts of a locket say to each other, and what a person writes, before any of it is built.
Read `locket.nix` first, then `wit/`.

| File | What it holds |
|---|---|
| [`locket.nix`](locket.nix) | A whole locket: every word a locket's file has |
| [`options.nix`](options.nix) | The options that file is checked against |
| [`wit/kernel.wit`](wit/kernel.wit) | The types every interface shares, and the host's programs |
| [`wit/deps/terminal.wit`](wit/deps/terminal.wit) | Running a program as a user, on a terminal or not |
| [`wit/deps/database.wit`](wit/deps/database.wit) | Reading and writing events |
| [`builder.wit`](../crates/locket/wit/deps/builder.wit) | Copying a build from the builder, and derivations to it |
| [`key.wit`](../crates/locket/wit/deps/key.wit) | Derived secrets, sealed secrets, and tokens |
| [`connection.rs`](../crates/schema/src/connection.rs) | Who may call what: the one rule |
| [`service.rs`](../crates/schema/src/service.rs) | A new event: a failed service |
| [`thing.rs`](../crates/schema/src/thing.rs) | A new event: what was found of a thing, and what is done about it |
| [`maker`](../crates/maker/src/lib.rs) | How everything that is declared is made |

The folder is temporary. Each part moves to its crate when it is built, and the folder goes with the
last of them.

## The rule

A caller calls an interface of a component only if the declaration connects the two, and only with
the names the connection lists. The caller is a component on a host or a
user on a host; the host's own system is its user `root`.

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
| `builder` | any program; its signing key; writes `locket.build.*` |
| `nixos`, `nix-darwin` | any program and file; `builder/store`; writes `locket.build.*`, `locket.switch.*` and `locket.failure.*` |
| `terminal` | the host's login program |
| `cloudflare`, `github`, `google-cloud` | `http/client` for that vendor's addresses; `key/open` for its token |
| any maker | reads and writes `locket.thing.v1` |
| an app | what its owner lists, and nothing else |

A component connected for any program can do anything its host's user can. The connection says so in
one place; it does not pretend to confine it.

## How a machine is reached

A shell is a call, `run` of `locket:terminal/terminal`, and so is one program run for git or rsync.
There is no SSH, no key of a user's and no list of people.

A program asks its own host's `locketd`, over a Unix socket. The kernel of the operating system says
which user is asking, so `locketd` calls on as `alice@laptop`, exactly as it calls for a component. A
host can vouch only for the users that the declaration gives it.

`terminal` is a component of the release, on every host. It has no login code: it runs the host's own,
through `locket:kernel/programs`, on a terminal that the kernel opens. Who may log in as whom is a
connection: `"terminal" = [ "alice@vm" ]`. What a user leaves running outlives the terminal, as after any
login.

`locket run <host> [program]` is what a person types. Without a program it is a shell. Git and rsync
take it as their remote command.

The locket's own key is a secret like any other. It signs declarations.

## Files and builds

A file in the database is kept as long as its event. A build is not one. The declaration already names
each build and the event says it is ready, so a host copies it from the builder: nix's own protocol,
read only, carried by a call to `builder`. The builder keeps what the newest declaration names. A host
that was away asks only for the newest.

The builder builds each app and the system of each host of its own platform. A host of another
platform, as a Mac is, builds its own system and publishes the same event. Whoever deploys copies the
derivations to the builder, over the same protocol with the sides exchanged, and such a host copies
its own from there.

Each path that a host copies is signed by the builder's key, whose public half the declaration names.
nix checks it, and nothing of ours signs or parses a path.

So facts go through the database, and bytes move by a call.

The database runs on one host, which keeps its events and files on its own disk. It has no replica and no
bucket. Its host's backup, taken every hour, is the second copy, and restoring it on another host is how
the database moves.

A line that a program writes to its log is not a fact. It stays on its host: a component's goes to
`locketd`'s own output, and a NixOS service's to the journal, which `locket run` reads. A failure is a
fact, and is an event.

## Everything is made one way

A build, a host's system, a machine, a DNS record and a repository are each a *thing* that a *maker*
makes. A maker is an ordinary component with a `run`. It finds what there is, plans the changes with a
pure function, and gives the steps of each. One loop, `maker::run`, does the rest for all of them:
it follows the declaration, publishes each change before it is made and again when it ends, tries again
after a failure, and looks every fifteen minutes for what drifted. Nobody calls a maker, and nothing
is written but the steps of a plan.

What was last found of each thing is its newest event on `locket.thing.v1`. The key is the maker's
host and name, then the place, such as a zone, then the thing. The maker's own event, `<host>/<maker>`,
says that everything for a declaration is `settled`, or that something is `refused`: a deploy follows
those.

A thing that someone else made is never changed. One of a kind that carries no mark, as a repository,
is the locket's from when a declaration first names it.

The same loop runs on the log alone. Where the kernel sets the setting `rehearsal`, a maker finds what
the log says was last found, makes nothing, and publishes what it would make. The log says nothing of a
place that no maker has looked at yet.

## A diff is a test

`locket diff` runs the change in the simulation, from the locket's own files and what was last
observed of the real one, and prints what it does. With the lines a person expects, the same run is a
test. The three run the same command, kernels and components, with the same connections. They differ
in what lies beyond a kernel: live, the host's clock, programs, network and disk; in a diff or a test,
stand-ins for them, which `crates/simulation` gives each kernel, and which refuse what the real ones
refuse.

What was last observed is one value, kept on the machine: the running declaration, what each host
reports, and each answer that a vendor gave a provider. `locket diff --offline` runs from it again and
contacts nothing. A diff says what it assumed because it was not observed.

## What must not change

A person's sealed files, the passwords derived for their backups, and the credential of each machine
already installed. Known answers in `identity` pin all three.

## What proves it

- `the_release_calls_what_it_lists_and_nothing_else` holds the answers that the model of 2.0.0 gave
  for every call its components could make, and expects them of the connections.
- `each_call_of_the_contract_takes_the_name_its_connection_limits_first` reads `wit/`.
- `nix/checks.nix` evaluates `locket.nix` with `options.nix`.
