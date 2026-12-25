# What locket does

One sentence for each rule. `tests/whole` checks them: it lives through days in which each kind of edit, of use and of failure
comes once, in an order drawn from a seed, and tries each mistake in the files. Stored formats, derived keys and hostile
bytes have unit tests beside them.

## The files (`core/manifest`)

What is wrong in the files is refused with its reason, and nothing changes.

**Hosts**

- A locket names the host of its `builder` and of its `database`, and the `storage` of what the database writes.
- The builder, the database, the proxy and each app are on hosts that the files declare.
- `root` is nobody's user.
- A machine stays where it was made, because moving it would delete its disk.
- A machine is made by a provider that locket has, for a platform with a published image; a guest, by a Mac that runs the
  hypervisor.
- The app Hypervisor is on each Mac that a host is a guest of. Nothing else brings it there.
- A machine is in an account that the files name.
- The storage is a folder of the database's host, or a bucket that exactly one account makes, which one key opens, a
  sealed file beside the account's token.
- The database and each host with a backup in the bucket have that key, and no other host. Whoever has it reads and
  writes all that is in the bucket: the log, and each host's backups, which only the password of that host opens.
- A bucket that the locket did not make is neither used nor changed. No bucket is ever deleted: one that `storage` no
  longer names stays with all that is in it, and is the locket's no more.

**What is served**

- A hostname is served by one thing alone, and port 80 is the proxy's redirect.
- Whatever is served needs a proxy, and the relay needs one that runs NixOS.
- Every host uses the relay that the files name, also one that was made before the relay, or before it had that hostname.
- A served hostname has the proxy's addresses, and none that a module gives it.
- Only the proxy's machine admits connections from the internet, on the ports that it serves.

**Apps**

- An app has a name that nothing of locket's has, and runs on each host that it lists: on one, if it has hostnames and a
  folder of state. A request goes to one host that answers, and is sent once.
- An app is in the system of each of its hosts, and a new version of it is a new system: one that goes back takes the
  version before with it. A switch in which only components change restarts no service.
- A host does not run a component that the declaration places on other hosts alone, though its system still has it.
- A component whose file does not load, or whose world is not what it imports and exports, fails the build of the system.
- Each interface that a component imports is exported by exactly one other, or is WASI's.
- An app is built against the interfaces of the release, whatever its `deps/` has of them.
- A topic belongs to the one component that declares it, with one retention. Those of `locket.*` have the retention that
  locket gives them, for whichever component declares them.
- An event of `locket.*` is written by the one component that it is of, on its own host: the kernel, a provider for what it
  makes, the proxy, and the one that switches the host. Any other component that has the topic reads it.
- The newest event of a key stays. An older one stays as long as the retention says after the one that replaced it.
- An app has the memory, the settings and the topics that its flake gives it, or the host's modules do, and none of them is
  a setting that the kernel gives.
- An app's flake says that, its world and its package, and changes nothing else of a host. What an app may do is what its
  world imports, and whatever is `root` beside it is a module that the files list.
- `accounts.<name>` is of locket's own provider of that name, or else of the flake input of that name. The options of its
  accounts are the provider's to say, and set nothing but what it makes there. A provider with an account runs on the builder's host
  alone, and one without an account runs nowhere.
- A provider whose accounts are zones makes the records of the locket's names, each in the longest zone that the name ends
  with, at each provider that has that zone. A name without a zone is refused, unless no account is a zone.
- A diff names each component that becomes `root` or opens sockets, each that has a secret and may now call any site, with the
  flake input that it is of, and the topics of each new one.

**Secrets**

- A sealed file is opened on each host that has its module, or its user, at the path that nix gives it.
- On NixOS a service that names one, or a served certificate, restarts when it changes. One that a module opens below
  `/run/secrets` and that no service names is a warning, with the line that names it. Whatever else a host's modules warn
  of is told with the diff too.
- One that nix knows and that is not among the files is refused. One that no locket of the directory reads is a warning.
- The folder of a provider's accounts has its token, which is a secret of the provider.
- A sealed file, the password of a host's backups, a certificate's key and a machine's credential open for the component
  that uses them, on the hosts that need them, and for nobody else.
- What a service or an activation wrote as it failed is in the log with the secrets of its host masked by `***`: each line
  of a file in `/run/secrets`, and the value of one that is `<name>=<value>`, of eight characters or more. A secret is not
  masked where the service made it itself, where another has replaced it since, or where it is written in part or in
  another encoding.
- An event that has a secret which its component opened is refused, and so is the answer of a controller that a diff asks.
  The refusal has the secret's name. A secret of sixteen bytes or more is known by the whole of it, and by each line of 32
  or more. One that is shorter, that is derived, or that is written in part or in another encoding is not known.

**The declaration**

- Each deploy has a serial one above the last.
- A host's first files name nothing that is made outside the hosts, and hold no key of a machine that a provider makes.
  Both come with the first deploy, whose diff shows them. The same files give every host the same first declaration.
- What cannot be made again, such as a machine's disk, a repository or the locket's bucket, goes only with a deploy that
  names it: at the prompt, or with `--losing`. So does the access of an organization's member. A controller refuses to lose
  anything else.
- What lies outside the hosts and has a name of its own is the locket's if it has the locket's mark. Nothing else is
  changed, but for a repository that the files name, which gets the mark. What has the mark and is no longer in the files is
  deleted.
- What a provider refuses for want of a right is asked for again every five minutes, without another deploy.
- A diff says which hosts restart, for their new system or another machine type, and why, or that one may where its `nixos`
  does not answer. The host that a person deploys from restarts only if they name it in the same way.
- A host commits to a system once the system's own `nixos` runs. Where that does not start, the host goes back.
- A host waits with its switch until an activation that a person began by hand has ended.
- A host whose boot entry cannot be written runs the new system, says that a restart starts the old one, and tries again
  until it is.
- A host that restarts while it switches runs what it ran before until the next deploy, since the new system may have brought
  it down. The log says so.
- A trial that ended, by a restart, by its time or by a failed activation, is refused for the deploy that began it. The next
  one with the same system tries it afresh. One that has not ended goes on for the next deploy.
- What the builder's nix refuses of what the command gives it, or cannot store, ends the deploy with nix's reason. A copy
  that is cut short is made again, and the command says why.
- Files that have not changed since the last command are not evaluated again: nix remembers what they evaluate to.
- A diff asks each controller what a deploy would do, and that asks its provider: nothing is answered from what was found
  before. One that does not answer in 20 seconds, or cannot say all, is a warning. A deploy goes on without its answer, and
  its controller still refuses to lose what nobody named.
- The builder builds no system that its store has, such as that of a host that a person installed with it.
- The builder signs each system that it builds, and each derivation that it keeps for a host of another platform. A host
  takes from it whatever has that signature.
- Files that are deployed already are deployed again where something was refused or failed before, or where a controller
  finds otherwise what it had settled.
- A diff of files that are deployed already names each host that does not run them, and what it waits for or what failed.
  Where that is its system, also in a deploy that was refused, the line begins with the one that the host runs.
- The builder's own machine keeps its machine type, because nothing would start it again once it is stopped.
- Any host with a user can deploy everything but a new host, a new builder and a guest on another Mac, which take the
  locket's key. Without it the deploy says why, and changes nothing.
- A host runs the declaration of any later release, and installs the system that it names. What it does not
  know of it allows nothing. But what it needs to get to that system, its own entry and the builder, it must
  be able to read, or it refuses the declaration and says so: no host stays behind and says that it is
  settled. A command of an older release says which fields it does not know, and leaves them out of what it
  deploys.
- What a controller is told, and what it answers of a deploy that is not made yet, may grow in the same way. So a provider
  that was built with an earlier release goes on. A field that is missing lets it do less, never more.
- An event that a release cannot read counts as none.
- The names `builder`, `proxy`, `nixos`, `nix-darwin`, `kernel` and `unsafe` never change: secrets are derived
  by them, sealed files name them, and they decide who writes an event.
- A provider makes only what is written for its own version. The one before leaves everything as it is until its host has
  switched.
- A deploy that removes a host ends every call that the host has open on another, such as a shell, and one that no longer
  lists a user on a host ends that user's logins to it, as soon as the host they are on runs the declaration.
- A client whose TLS the proxy ends sees that a connection was cut where the service resets it, whichever host the service
  is on.
- `locket run` hangs up a program whose user has gone, or whose input is cut short, before the program can read an end of it.
  Where the input was cut short, the command says so and fails.
- What an account no longer has is deleted there. An account that the files no longer have is left as it is, with all that
  was made in it: `diff` names each resource that stays, with a warning for a machine, which goes on to cost.
- Each component runs on the hosts in whose systems it is (`locket.components`). A provider asks nothing where the files have
  no account of.

## The log (`core/database`, whose `guarantees` check what no day can)

- An event whose append was answered stays through a power cut and through any failure of the storage.
- An append is stored once, also where its answer is lost and its writer sends it again. After a week such an append is
  refused.
- The hosts write of a deploy each on its own, so `locket log` says of each change which deploy it results from.
- While the storage does not answer, no event is taken, and the command says so with the storage's address.
- While a deploy hears nothing of the database, it asks the controllers themselves, and says what each refuses or fails to
  make, such as the storage: as soon as it answers, within two minutes of a change, and as the deploy gives up, with why
  the database does not answer then. It goes on once that is made.
- The log is in the storage alone. `locketd` opens the log that is there, and begins one where there is none. So a storage
  with another address, or a folder on another host, begins empty, and a diff says so.
- Another key of the bucket is deployed as any other secret, also while the one before opens nothing: the database opens
  the log again with it.
- Whatever fails, the log is closed and opened again. Within a minute every caller is told why the database does not
  answer, and it answers within a minute once the storage does.
- An event names a file only if that is stored. A file that no event names is deleted a week after it was stored.
- A host's own events are in its memory until they are stored. What is still true is told again after a restart. The history of
  an outage is lost with it.
- Each host keeps the newest events that its components read. Where the database does not answer, a component gets those,
  also after a restart, and each component only what is its own to read. `locket log` reads the database alone.
- The proxy orders a certificate only once the database itself has answered that it has none which lasts.
- A host that restarts before the database has taken its events tells only the end of that switch, and the builder on it
  nothing of the build.
- A command that reads the log reads it from the beginning where another log takes its place.
- Each locket of a storage has a log and files of its own there.
- Of two processes that both believe they have the log, the one that opened it last has it, for ten minutes at least.
- A `locketd` that starts takes the log at once, however the one before it ended.
- A host's clock is right, as NTP keeps it.
- An event has the time of the clock of the host that stored it.
- What a host says of a unit's failure is deleted after thirty days, except the host's newest.

## What a host keeps (`nix/modules/kept.nix`)

- A folder outlives a restart if a module names it in `locket.state`, or if it is a service's `StateDirectory`.
- What a module leaves out of the backup is in none, and a folder that is both for it and left out of it is refused.
- The folder of the locket's key, the host's credential and an opened sealed file are in no backup, also where a folder
  above one is kept.
- A NixOS host with a new disk has what the last backup of its name has before a service that keeps a state starts. If the
  backup is there and cannot be restored, none of them starts.
- On a disk that is not new, nothing is restored but by a person's command. So a kept folder on a disk of its own, by
  `fileSystems`, stays as it is when the host's own disk is new. It has no part in `/persist`.
- Each backup of a host is in the log with its size, and so is each that fails. A diff names a host whose newest backup is
  more than a day old, or that has none, unless the storage is a folder of another host.

## Keys (`core/identity`, `core/seal`)

A locket has one key. Every other is derived from it, by name:

```text
Seed<Root>                      the key: 24 words on paper
└─ Seed<Locket>        home
   ├─ Seed<Host>       vm       stored on vm
   │  ├─ Seed<Component>  nixos
   │  └─ Seed<Component>  proxy
   └─ Seed<Host>       cloud    stored on cloud
```

A seed gives the seeds below it, and none above or beside it. So the key stays with the person, a host stores its own seed
alone, and no host generates a key. A machine that is made again under its name has the keys that it had.

A host's seed has two public halves, and the declaration tells them to every host:

- The *endpoint id* says who a host is. Each connection proves it, so whoever connects with it is that host, and hosts have
  no password, token or certificate for each other.
- The *recipient* says for whom a value is sealed. Anybody can seal to a host, and only that host opens it, or the locket's
  key.

A place in the tree has a *path*, `vm` or `vm/nixos`. A caller opens what is sealed to its own path or to one below it. A
user of a host has the host's path.

The tree says who somebody is. The declaration says whether they are admitted, and whom they may call.

**What is derived**

- A secret that nobody has to choose is derived from the seed of the component that uses it: the key of a certificate, the
  key that signs builds, the password of a host's backups.
- `locket key` derives the same from the locket's key, so a backup can be read when its host is gone.

**What is sealed**

- A secret that somebody else issued is a file `*.secret` beside what uses it. It is an age file, whose header names its
  readers by path, and any age tool opens it with a reader's identity.
- Any component has secrets, each a sealed file by a name of the component's: the token of an account is its provider's, a
  file of a module is that of what switches the host, and an app has those that the locket's files give it. What an app's
  flake says of one is refused.
- Its readers are each component that uses it, on each host where it does, and each host with a user. It opens for them and
  for the locket's key, and for nobody else.
- A deploy seals a file again whose readers are others than it names, without the locket's key. The diff names the file and
  the readers.
- A reader that goes has read the value. The diff says to replace it where it was issued.
- A certificate's key is sealed to each host that serves the hostname itself, and a new machine's credential to the
  component that makes the machine.

**What a taken host can do**

| The host | It can | It cannot |
|---|---|---|
| has no user | open what is sealed to it, read `locket.*` and the events of its own apps, write as itself | open another secret, write as another host, deploy |
| has a user, or is the builder | everything, as it deploys, or builds what every host runs | stay, once its host is out of the files and every secret is replaced |

- A host's keys follow from its name, so a host that was taken comes back under another one.

## Not kept yet

- **A reset arrives as a reset.** On a port whose TLS the proxy does not end, a client sees a connection that the service
  resets as one that it closed, because WASI has no way to reset one.
- **A certificate's key is only on the hosts that need it.** A host that no longer serves a hostname keeps its key and chain.
  They may go only once the host has switched, because the service of the system before restarts when they change.
