# The contract of 3.0.0

What the parts of a locket say to each other, and what a person writes, before any of it is built.
Read `locket.nix` first, then `wit/`.

| File | What it holds |
|---|---|
| [`locket.nix`](locket.nix) | A whole locket: every word a person writes. `nix/options` checks it |
| [`wit/kernel.wit`](wit/kernel.wit) | The types every interface shares, and the host's programs |
| [`wit/deps/login.wit`](wit/deps/login.wit) | Getting into a machine: a shell, or a program run as a user |
| [`wit/deps/database.wit`](wit/deps/database.wit) | Reading and writing events |
| [`key.wit`](../crates/locket/wit/deps/key.wit) | Derived secrets, sealed secrets, and tokens |
| [`connection.rs`](../crates/schema/src/connection.rs) | Who may call what: the one rule |
| [`service.rs`](../crates/schema/src/service.rs) | A new event: a failed service |

The folder is temporary. Each part moves to its crate when it is built, and the folder goes with the
last of them.

## The rule

A caller calls an interface of a component only if the declaration connects the two, and only with
the names the connection lists. The caller is a component on a host or a user on a host.

A user of a host acts for the locket's owner, so each has the same connections, which the release
fixes: `login`, and reading the database. The file lists each host's users by name.

The kernel checks this before the call arrives, so the component that answers checks nothing. (`login`
knows one more rule, because it is what a login means: the host has the user who calls.) A call
takes the name it is limited by as its first argument: a topic, a secret, an audience, a program. A
call that takes no name needs the connection `*`, which is every call. A connection with no names
admits nothing. `http/client` is connected for whole authorities or for `*`: a prefix such as
`api.example.*` also begins `api.example.org.elsewhere.net`.

A person writes no connection. A component's world says which interfaces it calls, and its
`component.toml` the names its world cannot: another component's topics, a program, a web address.
The topics it defines, its own secrets, its own directory and itself on another host need no line.
The manifest makes the connections from those, and `locket diff` shows each one that is new, which
is where a person agrees.

This replaces the grants, the routes, the roles, the topic modes, the rule that an app may not have
some grants, and the operator's exemption from all of them.

## What each component is connected for

| Component | Connections |
|---|---|
| `edge` | the network; its own directory; `key/open` for certificates; writes `locket.certificate.*` |
| `builder` | any program; writes `locket.build.*` |
| `nixos`, `nix-darwin` | any program and file; writes `locket.switch.*` and `locket.failure.*` |
| `login` | the host's login program |
| `cloudflare`, `github`, `google-cloud` | `http/client` for that vendor's addresses |
| `hypervisor` | the program `hypervisor` |
| an app | its own topics, secrets and directory, and what its `component.toml` lists |

A component connected for any program can do anything its host's user can. The connection says so in
one place; it does not pretend to confine it.

## Where each component runs

| Component | Hosts |
|---|---|
| `kernel`, `edge`, and what switches the host's system | every host; the internet reaches the locket at the host `edge` names |
| `database`, `builder` | the host the file names; a host of another platform builds its own system |
| `cloudflare`, `github`, `google-cloud` | the builder's, each where its vendor has an account |
| `hypervisor` | the Mac that a machine names |
| an app | the host the file names |

## How a machine is made

A machine is an image, a credential, and joining, whoever makes it. The command has nix build the image
of the machine's platform and derives the host's credential from the key. The vendor's provider makes the
machine with both, through `locket:infrastructure/machine`, and the machine boots and joins. A cloud's
provider asks the cloud; `hypervisor` runs the Mac's own, on the Mac that the machine names.

## How a machine is reached

A shell is a call, `run` of `locket:login/login`, and so is one program run there.
There is no SSH, no key of a user's and no list of people.

A program asks its own host's `locketd`, over a Unix socket. The kernel of the operating system says
which user is asking, so `locketd` calls on as `alice@laptop`, exactly as it calls for a component. A
host can vouch only for the users that the declaration gives it.

A user is the same person on every host: `alice@laptop` logs in as `alice`, to a host that lists
them too, and as nobody else. The call names no user: the kernel of the host that answers tells
`login` who is calling.

`login` is on every host. It has no login code: it runs the host's own, on a terminal that the kernel
opens. What a user leaves running outlives the terminal, as after any login.

`locket run <host> [program]` is what a person types. Without a program it is a shell.

No user logs in as `root`: that is `sudo`, once there. The locket's own key does, with
`locket run --recover <host>`, as the way back in to a host whose declaration is old, broken or missing.
So `login` is native, as the database is: `locketd` answers it before it has read a declaration.

The locket's own key is a secret like any other. It signs declarations, and it recovers a host.

## Files and builds

A file in the database is kept as long as its event. A build is not one. The declaration already names
each build and the event says it is ready, so a host copies it from the builder: nix's own protocol,
read only, carried by a call to `builder`. The builder keeps what the newest declaration names. A host
that was away asks only for the newest.

So facts go through the database, and bytes move by a call.

The database runs on one host, which keeps its events and files on its own disk. It has no replica and no
bucket. Its host's backup, taken every hour, is the second copy, and restoring it on another host is how
the database moves.

A line that a program writes to its log is not a fact. It stays on its host: a component's goes to
`locketd`'s own output, and a NixOS service's to the journal, which `locket run` reads. A failure is a
fact, and is an event.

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
- `nix/checks.nix` evaluates `locket.nix`.
