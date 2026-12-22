# The contract of 3.0.0

What the parts of a locket say to each other, and what a person writes, before any of it is built.
Read `locket.nix` first, then `wit/`.

| File | What it holds |
|---|---|
| [`locket.nix`](locket.nix) | A whole locket: every word a person writes. `nix/options` checks it |
| [`wit/kernel.wit`](wit/kernel.wit) | The types every interface shares |
| [`wit/deps/programs.wit`](wit/deps/programs.wit) | The one door to native code: any program as `root`, and getting into a machine as a user |
| [`database.wit`](../crates/locket/wit/deps/database.wit) | Reading and writing events |
| [`builder.wit`](../crates/locket/wit/deps/builder.wit) | Copying a build from the builder, and derivations to it |
| [`key.wit`](../crates/locket/wit/deps/key.wit) | Derived secrets, sealed secrets, and tokens |
| [`declaration.rs`](../crates/schema/src/declaration.rs) | Who may call what: the one rule, `Declaration::admits` |
| [`service.rs`](../crates/schema/src/service.rs) | A new event: a failed service |
| [`thing.rs`](../crates/schema/src/thing.rs) | A new event: what was found of a thing, and what is done about it |
| [`maker`](../crates/maker/src/lib.rs) | How everything that is declared is made |

The folder is temporary. Each part moves to its crate when it is built, and the folder goes with the
last of them.

## The rule

A component can call what its world imports. The component that answers is the one that exports the
interface. Nothing else is written down, checked or printed.

A user of a host acts for the locket's owner, and calls anything that a component exports. The file
lists each host's users by name.

The kernel checks this before the call arrives, so the component that answers checks nothing. (Three
calls have one more rule, which is what they mean: a user who logs in is one of the host's, a
component that runs programs as `root` is on that host, and a user deploys from the host they are on.)

What a component reaches is its own by construction: its directory, its derived and sealed secrets,
tokens that name it, itself on another host, and its topics, which its `component.toml` declares and
`database` holds it to. Apps share by exporting an interface, never through a topic. Topics named
`locket.*` are for locket's own components. `wasi:http` reaches any site through `edge`, and no local
address. Locket's own components may open sockets, an app may not: for it `wasi:sockets` links, and opens
nothing.

A component that imports `programs/unsafe` runs any program of its host as `root`, so it can do anything the
host can. It has the host's whole disk at `/` for that reason, and no other component has. Nothing
pretends to confine it, and `locket diff` shows each component that becomes `root` or no longer is.

This replaces the grants, the routes, the roles, the topic modes, the rule that an app may not have
some grants, and the operator's exemption from all of them.

## Where each component runs

| Component | Hosts |
|---|---|
| `kernel`, `unsafe`, `edge`, and what switches the host's system | every host; the internet reaches the locket at the host `edge` names |
| `database`, `builder` | the host the file names; a host of another platform builds its own system |
| `cloudflare`, `github`, `google-cloud` | the builder's, each where its vendor has an account |
| `hypervisor` | the Mac that a machine names |
| an app | the host the file names |

## How a machine is made

A machine is an image, a credential, and joining, whoever makes it. A release publishes one image of each
platform, and a declaration names it by its address and digest. The host's credential derives from the key,
and is an item sealed to the maker of the vendor's machines. That maker reads the image, writes the
credential on it as it passes, and gives the vendor the disk. The machine boots, reads its credential, and
joins; its own system comes after, as any change of it does.

Google's machines are made on the builder's host. A guest is made by `hypervisor`, on the Mac that the
machine names, which runs the program of that name and never a guest's own host. Neither waits for the
database, which may be on the machine they make.

A machine that exists is adopted, not made: a cloud's by the locket's label, and a guest by its name.
One that no file configures any more is deleted, and one that moves to another place is made again.
`locket diff` then says that everything on its disk is deleted.

## How a machine is reached

A shell is a call, `login` of `locket:programs/login`, and so is one program run there.
There is no SSH, no key of a user's and no list of people.

A program asks its own host's `locketd`, over a Unix socket. The kernel of the operating system says
which user is asking, so `locketd` calls on as `alice@laptop`, exactly as it calls for a component. A
host can vouch only for the users that the declaration gives it.

A user is the same person on every host: `alice@laptop` logs in as `alice`, to a host that lists
them too, and as nobody else. The call names no user: the kernel of the host that answers tells
`unsafe` who is calling.

`unsafe` is on every host. It has no login code: it runs the host's own, on a terminal that it opens.
What a user leaves running outlives the terminal, as after any login.

`locket run <host> [program]` is what a person types. Without a program it is a shell.

No user logs in as `root`: that is `sudo`, once there. The locket's own key does, with
`locket run --recover <host>`, as the way back in to a host whose declaration is old, broken or missing.
So `unsafe` is native, as the database is: `locketd` answers it before it has read a declaration.

## Who signs a declaration

Whoever has a login deploys. `locket deploy` gives the declaration to the `locketd` of its own host,
which signs it with the host's key and hands it to every other host. A host accepts it if the
declaration before lists that user on that host. So every kernel checks one thing, and a deploy needs
neither the locket's key nor the database, whose host it may be about to repair.

Declarations have one order: by serial, then by digest. A host moves only to a newer one, and a
declaration names the one it was made from. A deploy made from an older one is refused at once, on the
host it was made on. Two made at the same moment, on hosts that cannot reach each other, end on the
same one everywhere, and the other's deploy says so.

A host starts from a first declaration, with nobody to ask, and that is number 1 of the locket. No
account and no guest changes from a host's first files: that waits for a deploy, which shows it first.
So the first deploy signs number 2, even if the files are the same.

The locket's own key is a secret like any other. It signs a host's first declaration, makes the id of a
new host and what is sealed to it, and recovers a host. A deploy copies what is sealed to the hosts that
exist, and a sealed file stays as it is in the files: every host has the key of the files, so
`locket seal` asks the `locketd` of its own host ([`locket:key/seal`](../crates/locket/wit/deps/key.wit)).

## Files and builds

A file in the database is kept as long as its event. A build is not one. The declaration already names
each build and the event says that the builder keeps it, so a host copies it from the builder: nix's own protocol,
read only, carried by a call to `builder`. The builder keeps what the newest declaration names. A host
that was away asks only for the newest.

The builder builds each app and the system of each host of its own platform. A host of another
platform, as a Mac is, builds its own system. Whoever deploys copies the
derivations to the builder, over the same protocol with the sides exchanged, and such a host copies
its own from there.

Each path that a host copies is signed by the builder's key, whose public half the declaration names.
nix checks it, and nothing of ours signs or parses a path.

So facts go through the database, and bytes move by a call.

The database runs on one host, which keeps its events and files on its own disk. It has no replica and no
bucket. Its host's backup, taken every hour, is the second copy, and is restored on the machine that
takes a lost host's name. A deploy that names another host for the database is refused.

The backup copies the directory while the database writes to it: the events are one file that only
grows, or is replaced whole, so a copy of it opens with every event it had when the copy began.

A line that a program writes to its log is not a fact. It stays on its host: a component's goes to
`locketd`'s own output, and a NixOS service's to the journal, which `locket run` reads. A failure is a
fact, and is an event.

## Everything is made one way

A build, a host's system, a machine, a DNS record and a repository are each a *thing* that a *maker*
makes. A maker is an ordinary component with a `run`. It finds what there is, plans the changes with a
pure function, and gives the steps of each. One loop, `maker::run`, does the rest for all of them:
it follows the declaration, publishes each change before it is made and again when it ends, tries again
after a failure, and looks every fifteen minutes for what drifted. Nothing is written but the steps of
a plan, and nobody tells a maker what to make. The one call that it answers,
[`locket:maker/look`](wit/deps/maker.wit), returns what it finds now for a declaration that is not
deployed.

What was last found of each thing is its newest event on `locket.thing.v1`. The key is the maker's
host and name, then the place, such as a zone, then the thing. The maker's own event, `<host>/<maker>`,
says that everything for a declaration is `settled`, or that something is `refused`: a deploy follows
those.

The event also has the thing's *outputs*: the few facts that only the vendor knows and that others need,
such as a machine's address. A host that needs one, as to reach its bucket, waits for the event and
says so. None is a secret.

A host's bucket is a thing of its vendor's maker. The declaration names it, as
`<account>-<locket>-<host>-<bucket>`, and its *writer*: the component of the host whose tokens the vendor
exchanges for access. The declaration has the public key by which the host signs them. The maker makes the bucket and admits that
writer to it alone. Its outputs are the `url` of the bucket and the `audience` of the tokens, from which
the host writes the files that its programs read. Of a bucket that exists, the maker changes the storage
class of new objects and the members of the locket's own pool, and nothing else: not how long it keeps an
object, nor whom a person let in. A bucket that still has objects is never deleted.

A thing that someone else made is never changed. One of a kind that carries no mark, as a repository,
is the locket's from when a declaration first names it.

The makers of a vendor's accounts, `cloudflare`, `github` and `google-cloud`, run on the builder's host
if the file configures an account of theirs, with the vendor's token sealed to them there. DNS follows
from what the hosts serve: `cloudflare` points each served name at the public addresses that the edge's
kernel reports, so a deploy waits for no address. A name in no zone of `accounts/cloudflare` is refused.
The types of record are `A`, `AAAA`, `CNAME`, `MX` and `TXT`.

The same loop runs on the log alone. Where the kernel sets the setting `rehearsal`, a maker finds what
the log says was last found, makes nothing, and publishes what it would make. The log says nothing of a
place that no maker has looked at yet.

## A switch is kept once another host answers

A host that switched, or that booted a new system, keeps it once any other host of the locket has
answered it, or at once in a locket of one host. `answered` of `locket:kernel/host` says so. Where none
answers in time, a switch reverts, and a counted boot falls back. The database decides nothing here: a
host switches while the database's host is away, and publishes what happened once it is back. So a deploy
can repair the database's host.

The builder and what switches a host publish what they do without waiting for it to be stored. What a
host gave up is kept on the host too, so it does not try the same system again after a restart.

## A diff is a test

`locket diff` runs the change in the simulation: the locket's hosts, in the command's own process, move
from the declaration that they run to the one that the files make. A test runs the same command,
kernels and components, by the same rule. They differ in what lies beyond a kernel: live, the
host's clock, programs, network and disk; in a diff or a test, stand-ins for them, which
`crates/simulation` gives each kernel, and which refuse what the real ones refuse.

What the change starts from is asked of the real makers, on their hosts
([`locket:maker/look`](wit/deps/maker.wit)). One that does not answer is taken from its last event, and
the diff says so. A maker in the simulation makes nothing. It logs what it would make, and the diff is
those events. `locket deploy` prints the same lines from the same code, and then asks.

## What must not change

A person's sealed files, the passwords derived for their backups, and the credential of each machine
already installed. Known answers in `identity` pin all three.

## What proves it

- `each_component_of_locket_links_with_its_world` and
  `an_app_calls_what_its_world_imports_and_nothing_else` hold the one rule.
- `nix/checks.nix` evaluates `locket.nix`.
