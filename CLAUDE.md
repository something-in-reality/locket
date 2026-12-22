# locket

Locket runs a set of machines as one computer. A person describes all of it once, in nix, and
signs the *declaration* computed from it with one key. Every machine runs one small program, the
*kernel*, which runs the components the declaration places on it and connects each component's
imports to the right exports, on this machine or another. Everything else is a component with one
job, reached through typed interfaces. State is a fold over one database, and the world is reached
through one door.

This file is the design. The interfaces are the WIT under `crates/locket/wit`; the types that are
signed, logged or sent are in the crate `schema`; components are written against the crate
`locket`. The rustdoc of those crates, and `nix build .#options`, are the reference.

| Area | Its job | Stands in for | Why locket does it |
|---|---|---|---|
| kernel (`locketd`) | Runs the components the declaration places on its host; links each import to an export, here or on another host | systemd units and a service mesh | One runtime that gives a component only its world, and admits each call by one rule: the caller's world imports the interface and the target's exports it |
| key (`identity`) | Derives every identity, credential, certificate key and sealed secret from one secret, by name | a CA, a secrets manager's master key | Nothing is generated on a host, so any host is recreated from the key alone |
| files (`manifest`) | Computes the declaration from `locket.nix`: nix checks its shape, a pure function its meaning | Terraform's configuration, Kubernetes manifests | One description of the whole locket, refused before anything changes |
| unsafe | Runs any program: as `root` for a component that imports it, and in a user's own session for a user, on any host that lists them | sshd, `authorized_keys`, sudo rules | Native code has one door, so what can do anything to a host says so; a user is known by their host as a component is, so a login needs no key |
| database | Topics of keyed events, each with a file of any size or none, on one host | etcd, Postgres, S3, NATS JetStream | All state is a fold of one log whose events say who wrote them, and each component reaches its own topics |
| edge | The door: TLS and ACME in, HTTP out, and a CONNECT and SOCKS5 proxy for each unit of host software the declaration lists | nginx or Caddy, certbot, an egress proxy | The only component with sockets, so every byte to the internet passes one place; certificate keys derive from the key |
| system | `builder` builds; `nixos` and `nix-darwin` copy its builds and switch, `nixos` with rollback, and place the host's sealed files | Colmena, deploy-rs, a build server, sops-nix, agenix | Building and switching follow the signed declaration and are recorded as events; secrets are sealed under the key and delivered with the declaration |
| infrastructure | `plan` and `apply` for one vendor's accounts: machines, records, buckets, and the accounts themselves | Terraform's providers | One plan for the whole locket, consented before it applies, changing only what it created and what the locket configures of each account |
| apps | Yours: `wasi:http/handler`, or any interface | containers | A component written against WASI 0.3 runs unchanged, by the same rule as locket's own |
| command (`locket`) | Evaluates, plans, asks, hands the declaration to its own host, which signs it, and follows it | kubectl, `terraform apply`, `nixos-rebuild` | One deploy of everything, by whoever has a login, with one exit code |

## Principles

The rest of the design follows from these principles. A change that breaks one is a change of
design.

1. **One key.** Every identity, host credential, certificate key and sealed secret is derived
   from one secret, by name. Nothing is generated on a host.
2. **One description.** `locket.nix` is a nix module. Nix's option types check its shape. A pure
   Rust function (`manifest`) computes the declaration and checks its meaning: rules that span
   files, and the world as observed. Nothing runs unless the declaration lists it.
3. **One runtime.** The kernel links components and admits each call by the two worlds it is
   between. It knows nothing of TLS, vendors, or what a topic means; of HTTP, only how to carry a
   `wasi:http` request; of nix, only which hosts build a platform. A *request* is
   a call to one function of an interface; a caller cannot tell a native component from a
   WebAssembly one, or this host from another.
4. **One store.** The database stores topics of keyed *events*; an event may have a *file* of any
   size. All state is a fold of it. Nothing else persists.
5. **One door.** Only `edge` has sockets. Every byte between the locket's components and the
   internet passes through it, in both directions, and it can lead to any machine of the locket.
   The kernels' own iroh endpoints, which carry requests between hosts, are the one other way out.
6. **Delegate.** Nix builds and switches. The hypervisor runs guests.
   Standard protocols carry everything: ACME, PROXY v2, HTTP CONNECT, SOCKS5. Locket owns only
   what no existing tool does.
7. **Observe, decide, act.** A decision is a pure function of what was observed, with typed
   refusals, unit tested. A controller is a fold of its topic plus a pure `next`. Anything that
   must survive a restart is appended before it is acted on; memory is only a cache of the fold.

One rule of method also applies: **one way to do each thing.** When two mechanisms do the same
job, delete one. When a case needs a special branch, the model is wrong; find a model without the
special case. Derive state instead of storing it. Use the established names of the field; do not
invent new ones.

The design's nouns are ten: *key, declaration, host, component, event, file, edge, module,
provider, app*. A component runs under the kernel; an app is a component a person
writes; a provider is a component that manages a vendor's accounts. A module is plain NixOS or
nix-darwin configuration of a host's own software (Stalwart, the nix daemon, systemd units), which
locket serves through narrow interfaces (secrets, `locket.serve`, `locket.egress`) and never runs
inside. Everything else is ordinary English (Voice, below).

## A deploy, end to end

The system has one loop. Each later section describes one stage of it.

```
files ──nix──▶ evaluation ──manifest──▶ declaration ──host's key──▶ signed
                                                               │ handed from host to host
                                                               ▼
   status ◀── kernel runs components ◀── nixos switches ◀── nix builds
      │                                                        ▲
      └──────────── events in the database ────────────────────┘
```

1. Nix evaluates the files once.
2. `manifest`, a pure function, computes the declaration from nix's output, or returns an error.
3. The command shows what will change and each provider's plan. Nothing outside the locket
   changes until a person approves.
4. Providers apply their plans: machines, buckets, DNS records, then accounts.
5. The command gives the declaration to the kernel of its own host, which signs it with the host's
   key, runs it, and hands it to every other host. No host needs the database for it.
6. The builder builds what each host of its platform needs, and a host of another platform its own
   system. Each host copies what it lacks from the builder and switches to its system. Each kernel loads the components assigned to its host.
7. Every step is recorded as an event. The command follows the events until every host runs the
   declaration.

## The locket's files

A locket is a directory that is also a standard flake.

| Path | Contents |
|---|---|
| `locket.nix` | The locket's name; the hosts of its builder, database and edge; its apps |
| `hosts/<host>.nix` | A host: its platform, its machine, its modules and its users |
| `accounts/<vendor>.nix` | A vendor's accounts, by name, with their options |
| `flake.nix`, `flake.lock` | Standard nix files; the outputs are computed by locket from the directory, and each app is an input |
| `modules/<module>/<part>/` | A NixOS or nix-darwin module: `default.nix` (`{ nixos?; darwin?; }`), `secrets/`, `home/` |
| `users/<user>/` | A user: `default.nix`, `secrets/`, `home/` |
| `accounts/<vendor>/` | A vendor's sealed `token.secret` |

```nix
{
  name = "example";
  relay = "relay.example.org";                     # optional
  builder = "vm";                                  # builds what is declared
  database = "cloud";                              # keeps every event
  edge = "cloud";                                  # faces the internet
  apps.site = { host = "cloud"; hostnames = [ "example.org" ]; };               # the flake input `site`
  hosts.cloud = {                                  # or `hosts/cloud.nix`
    platform = "aarch64-linux";
    machine.google-cloud = { account = "…"; zone = "…"; machine-type = "…"; };   # omit for a machine you install
    # or a guest of a Mac: machine.hypervisor = { host = "laptop"; memory = "12GiB"; disk = "100GiB"; };
    modules = [ "base" "mail/server" ];
    users = [ "alice" ];
  };
  accounts.cloudflare."example.org" = { };         # or `accounts/cloudflare.nix`
}
```

- `locket.nix` is a nix module, evaluated with locket's options (`nix/options/`). A file of `hosts/`
  or `accounts/` is the value of the option of its name, which `locket.nix` may state instead. Each
  vendor declares its own options beside its component
  (`components/infrastructure/<vendor>/machine.nix`, `account.nix`). An unknown key or vendor, or a
  value of the wrong type, fails `nix eval`, which names the option's path.
- The file says only what a person chooses. The builder, the database and the edge are components as
  an app is, and the rest of the release runs where it must: each component's `component.toml` says
  where (`runs`), and the file lists none of it.
- The builder builds each app, and each system of its platform. A host of another platform, as a Mac
  is, builds its own system.
- A machine that a vendor makes is `machine.<vendor>`, one vendor's alone; a host without one is a
  machine that a person installs. An account that a machine names needs no line in `accounts`.
- `nix build .#options` renders the reference of `locket.nix`,
  of `services.locket`, and of the `locket.<attr>` options through which a module tells locket
  everything: its hostnames, what it serves (`serve`), what its units reach (`egress`), its sealed
  files and derived secrets, and its buckets. `lib.outputs` sets the others, such as `locket.users`, from the
  locket's file.
- A secret is sealed or derived. A sealed secret is a file encrypted under the key by
  `locket seal PATH` and stored next to its owner (`modules/<module>/<part>/secrets/`,
  `users/<user>/secrets/`, `accounts/<vendor>/`); a `.secret` file anywhere else is refused. A
  derived secret is one that no person chooses, such as a backup's password: a module names it in
  `locket.derivedSecrets`, and the command derives it from the key, the host's name and its own
  (`Seed::password`), so `locket key secret HOST NAME` prints it from the key alone. A host reads a
  name of one kind only. Each deploy encrypts each secret again for each host that reads it.
  Two other keys reach a host's software, through `edge`'s state directory rather than
  `/run/secrets`: a certificate's key, for the host whose modules serve its name, and each
  unit's token at the egress proxy (The edge).
- State that must survive a reboot is declared with impermanence's own option,
  `environment.persistence."/persist"`, in the module that owns the state. Locket does not
  classify or back up state; a module backs up to its bucket with its own tool.
- A hostname is served by exactly one thing: an app, or the ports of one module. Each setting is
  configured in the file of the thing it belongs to.
- The flake output `locket` contains the locket's files as nix evaluates them; for each host, its
  system, platform, hostnames, what its modules serve, its egress, secrets, derived secrets,
  buckets, its guests' credentials and firewall, each file of the secrets directory with its path
  there, which the command uses as given; and each app's source and package. The command reads this
  output, and builds the image of a machine it creates. The other outputs are nix's standard
  `nixosConfigurations` and `darwinConfigurations`, and each Linux platform's image as
  `packages.<platform>.image`, which nix's own tools can build without locket.
- Locket's flake exports three modules. `nixosModules.locket` is the kernel as a NixOS service,
  which changes nothing until `services.locket.enable` is set. `nixosModules.host` is the profile
  of a NixOS host: a tmpfs root, its disk, systemd-boot with boot counting, and impermanence; it
  imports the service without enabling it. `darwinModules.locket` is the kernel on a Mac, which
  has no profile, because macOS owns its disk and boot. `lib.outputs` builds each NixOS host, and
  the image, from `host`, and each Mac from `darwinModules.locket`, with the service enabled.
- A host's system installs its host file at `/etc/locket/host.toml`: the locket's name, the
  host's, and the relay if the locket configures one. The command reads it on a machine that has
  none of the locket's files.
- An *app* is a WebAssembly component in its own repository: a flake over `lib.app`, as a locket's
  flake is over `lib.outputs`, with a `world.wit`, a `src/lib.rs` and an optional `component.toml`
  (settings, memory, topics). Its world resolves against the WIT of its locket input,
  which `lib.app` provides as `deps/`, and `lib.app` builds it against that input's crate `locket`,
  whatever revision its Cargo.lock names, so the two are of one revision. A component written only
  against WASI 0.3 runs without changes.
- `locket new` and `locket new app` instantiate locket's flake templates `locket` and `app`
  (`nix flake init`). A locket adds an app as the flake input of the app's name and
  `apps.<name>`, its host and hostnames. `locket diff` has a line for an app that becomes `root`, or no
  longer is. `flake.lock` pins the app's
  revision, and only `nix flake update` moves it. Evaluation fails for an app with no input of its
  name.

## The declaration

`schema::Declaration` contains a serial number; each host with its key, platform, system (a store
path and its derivation), machine, what its modules serve and what its units reach (egress); the
database's host, the builder with the public key of what it builds, and the
edges; each component with its instance (what each of its instances is created from: its source,
world, settings and memory), its hosts, whether it runs at the operator's site, its hostnames, its
items, and its topics with their retention. The components at the operator's site
are those the command runs, listed by the rule that chooses them, and the native components; the
vendor tokens the command gives its own kernel are in no declaration.

- It is a function of the files and of the resources that exist. A declaration equal to the one
  running is not signed again, unless a maker refused something of it, or the database's records of it
  do not say what the hosts run: its host lost its disk and the records with it, or a host was created
  again. Then it is signed again as the next serial, at which each maker attempts it again. A locket's
  first declaration has serial 1.
- A declaration is signed as its *envelope*: the serial, the digest of the declaration it was made
  from, each host's system, the format of the body (the declaration's encoding), the body's BLAKE3
  hash, who deployed it, and the signature of these. The envelope's layout never changes, and a test
  pins its bytes, so a kernel of any version verifies any envelope and learns each host's system from
  it.
- The host a person deploys from signs for them, with its own key (`locket:kernel/deploy`). The
  locket's key signs a first declaration, and one that makes a host. A kernel accepts a declaration
  that the locket's key signed, or a host that has the user in the declaration before it. That is one
  check, `Envelope::verify`.
- Declarations have one order, by serial and then by digest, and a kernel moves only to a newer one.
  A deploy made from any but the newest that its host stores is refused there. Of two made at the same
  moment on two hosts that cannot reach each other, every host ends on the same one, and the other's
  deploy says so.
- Each kernel stores what it runs on disk, with the declarations that say its signer may sign it, and
  hands them to every other host's kernel (`locket:kernel/host`). A host that was away, or was made
  again, asks for them, so it needs neither the database nor the host that signed. The kernel of the
  database's host publishes each envelope, as the record of who deployed what and when.
- A kernel that verifies an envelope whose format it cannot read stores it beside the declaration
  it runs and reports itself failed (`unsupported declaration format N`); its `nixos` or
  `nix-darwin` installs the system the envelope names, which the builder of the declaration it runs
  builds. That is how version N installs N+1.
- A component learns the declarations from its own kernel, through `locket:kernel/host`.
- The declaration determines which component answers each import, and every placement. The kernel,
  the command and `database` each read these from the declaration, through `schema`: the command
  sends to a host's one exporter of an interface, and a component that imports an interface it
  exports names the host in its request's first value. An export answers an import of the same
  interface at its version or an earlier compatible one, by Cargo's caret rule, so a component built
  against an earlier minor version of an interface runs on.
- A setting is a plain value; an item is sealed to each host of its component that reads it, and
  the component opens it through `locket:key`.

## Components and worlds

A world is WIT, written the way WASI writes it. WASI's interfaces are version 0.3.2, except
`wasi:config` at 0.2.0-rc.1, and are used unchanged. Where WASI has no interface (`locket:database`), locket defines its own package in the
same style.

| A world imports | Answered by | What it reaches |
|---|---|---|
| `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:config/store` | The kernel | The host's clock and randomness, its own output, its own settings |
| `wasi:filesystem` | The kernel | Its own directory, `/state`; for a component that is `root`, the host's `/` too |
| `wasi:http/client` | `edge` | Any site, over `https`; `edge` refuses every local address |
| `wasi:sockets` | The kernel | Nothing, but for `edge` and a component that is `root`, which have the host's network |
| `locket:kernel/apps` | The kernel, to the components of its own host | Each app's `wasi:http/handler` there |
| `locket:kernel/host` | The kernel of its own host | The declarations that kernel stores, and once another host has answered it |
| `locket:key/derive`, `open`, `token` | The kernel | Its own derived secrets and sealed items, and tokens that name it |
| `locket:database/read`, `write` | `database` | Its own topics, and the files of their events |
| `locket:programs/unsafe` | `unsafe`, to the components of its own host | Any program, as `root` |
| `locket:programs/login` | `unsafe`, to users and the locket's key alone | A session of the user who calls |
| Any other interface | The component that exports it | What it answers |

- A component can call what its world imports, and the one component that exports the interface
  answers. This is the one permission there is (`Declaration::admits`), and nothing else is written
  down. The caller's kernel asks it before it sends a call, and the target's before it delivers one,
  so the component that answers checks nothing.
- An import is answered by locket's own component if one exports the interface, and otherwise by the
  one app that does. An import that no component answers, or that two apps do, is refused before
  anything changes, but for one of WASI's, which a language's own library may import and never call.
- A component's topics are those its `component.toml` declares under `topics`, and it reads and
  writes no other. Topics named `locket.*` are locket's own, known in code, for locket's own
  components alone. Apps share by exporting an interface, never through a topic. `database` asks
  this of each call (`Declaration::owns`).
- An app's network is `wasi:http`, through `edge`. `wasi:sockets` links, and opens nothing.

| A world exports | Effect |
|---|---|
| `wasi:cli/run` | Runs once the component is loaded |
| `wasi:http/handler` | Handles requests for the component's hostnames |
| Any other interface | Handles requests to that interface |

- An import that is not in the component's world is rejected at link time, per interface,
  except an interface of types only and `wasi:cli`, `wasi:clocks` and `wasi:random`, which a
  language's runtime imports and which reach nothing outside the component. There is no separate
  authorization step.
- An interface between two components passes values and byte streams (`stream<u8>`, alone or
  with a `future<result<_, error>>` that reports how it ended), never a `resource`;
  `locket:kernel/apps`, which passes `wasi:http`'s, is the kernel's own, served on the caller's
  host. Each function returns `result<_, error>`, where `error` is `retry(string)` or `reject(string)`:
  `schema::Error`, which every binding of the WIT takes as the type itself. A component that imports
  or exports any other interface but WASI's does not load, and its host's status says why.
- A component keeps no memory between decisions, but for the wait before `edge` orders a
  certificate again (The edge). A component that acts on events follows a topic
  from `wasi:cli/run`, or reads it by key, folds what it reads, waits until it has read every event
  it appended before it decides again, and records each action as an event. After a restart it folds
  again from each key's newest event.
- A component is WebAssembly unless the ecosystem's standard solution is native, or it must answer
  before a host has a declaration, as `unsafe` must. `database`, `unsafe` and the kernel itself are the
  native components. Callers cannot tell the difference.
- `unsafe` is the one door to native code. A component that imports `locket:programs/unsafe` runs any program
  of its own host as `root`, so it can do anything the host can. The kernel gives it the host's whole
  filesystem at `/` for that reason, beside its own directory, and gives it to no other component. It
  lists no program: no name would confine it. In the release those are the system components. The plan
  has a line for each component that becomes `root`.

## The kernel

`locketd` is locket's one program on a host. It does one thing: deliver a request from a
*caller* to the component that answers it.

It guarantees that a component reaches nothing outside its world, that no caller can be forged, that
a component that fails is restarted, and that the host runs exactly what the newest signed
declaration specifies.

- A caller is a component on a host or at the operator's site, a user on a host, or the *operator*:
  the command itself. The kernel identifies the caller of every request, and `database` records the
  caller as the writer of every event. A request from the locket's key is the operator's if
  its sender is `kernel`, and otherwise its sender's at the operator's site, written
  `component:<component>@operator`; no host is named `operator`.
- A host's kernel vouches for its components and for its users. A program of the host calls through
  the Unix socket of its `locketd`, `/var/run/locket.sock`, which every user may open: the operating
  system says which user runs the program, so a user has no key. A user that the file lists for a host
  acts for the locket's owner, and may call any interface that a component exports, such as reading the
  database or logging in.
- `unsafe`, on every host, is the way into a machine. `login` of `locket:programs/login` runs a program, or
  a shell, on a terminal or without one, as the user who calls: `alice@laptop` is `alice` on each host
  that lists `alice`, and is refused by any other. It has no login code. It runs the system's own:
  `systemd-run` with PAM's service `login` on NixOS, `login` and `su` on macOS. So what a user leaves
  running lives on as after any login, and closing the terminal hangs up what is on it alone. The
  locket's own key is `root`, on a host with any declaration or none, which is the way back in to one
  whose declaration is broken.
- The kernel is the WASI host. It has no HTTP client and no TLS: it carries a `wasi:http` request
  between components as a message, a component's `wasi:http/client` to `edge`, and the request
  `edge` sends through `locket:kernel/apps` to the `wasi:http/handler` of the app it names, as the
  kernel's own component. `wasi:sockets` is served by wasmtime-wasi, over the host's network for `edge` and a
  component that is `root`, and over none for any other; a simulation defines the functions that the
  former call in their linkers instead, over a network in memory. `identity` derives every key from a seed with BLAKE3's `derive_key`,
  signs with ed25519 (each endpoint, the envelope, each build) and RustCrypto's `p256` (tokens,
  certificate keys), and encrypts with `aes-siv`. The host has one clock, and
  `wasi:clocks`, the database's timestamps and token times all read it.
- `locket:key` answers `token(audience)` with a token signed by the key derived for the
  caller, issued by the locket's relay. A component has a private key
  only where a format it writes needs one: `derive(purpose)` returns the key derived for the caller
  and a typed purpose, the key that signs each build, or a unit's token at the edge's
  proxy. It answers `open(name)` with the item the declaration seals to the caller at its site,
  opened with the site's seed. Each key derives from the caller's seed, which its
  site's seed derives for its name (`Seed::component`), where a host's seed is the locket's child by
  the host's name and the operator's site's the child `operator`.
- A component's source is native, the release (installed with the package), or a store path its
  host fetches. A component whose file has not arrived yet is waiting, not failed.
- Each component runs as one long-lived instance per host with bounded memory. An instance is
  replaced when what it is created from changes: its source, world, settings or memory.
  It is replaced only once its replacement is running. An instance that traps is restarted with
  backoff, and its in-flight requests are answered `retry`. On a host, an instance that does not
  yield is preempted every ten milliseconds; a simulation's ordered kernel lets it continue.
- What a component writes to its standard output and error, and why an instance of it ended, go to
  the kernel's own standard error, each line as `<component>: <line>`: on NixOS the journal keeps
  them, on a Mac `/Library/Logs/locket.log`. A line is not an event. Why a component is not running
  is in its host's status, which `locket status` shows.
- The set of running instances is a diff: the instances the declaration lists against the
  instances running, as changes to start, replace, cancel or stop.
- Each kernel has one iroh endpoint, keyed by its host. It keeps one connection to another, and sends
  a request on it only if the other has just answered, or does when asked, so a host that lost its
  power is reached again as soon as it is back. A request is one QUIC stream carrying the
  serial of the sender's declaration, the sender, target, interface, function and values, encoded
  with postcard; each `stream` among the values is a separate QUIC stream. A component that imports an interface that it also exports reaches its own
  instance on the host that its request's first value names. The kernel links no component's import
  of `wasi:http/handler`, so the files refuse a component that imports it, as WASI's `middleware`
  world does.
- An endpoint is a member if the declaration lists its key or its key is the locket's key.
  Connections are accepted only from members, and each member may hold a bounded number of
  connections. A host with no declaration accepts any endpoint, which may only hand it one. A
  component's request, a native component's included, is admitted by its world. The operator's
  request is always admitted, and a declaration by its signature.
- The kernel is itself a component: it serves `locket:kernel/host` (a declaration handed over, and the
  declarations it stores) and, to its own host's users, `locket:kernel/deploy`; and, on a host,
  publishes `locket.status.v1`, and on the database's host `locket.declaration.v1`, to `database`,
  admitted like any component's requests. It knows the other native
  components only as `schema::native` lists them, which places `database` and `unsafe` and gives each
  its world; `locketd`, the command and the tests register them by name.
- The kernel knows nothing of vendors or of what a topic contains, and of nix only which hosts
  build a platform: a request to a component on another host goes to a host that builds the
  sender's platform where one runs it (`Declaration::host`). WIT is the boundary
  between a component and its kernel; iroh is the boundary between two kernels. The component
  model's ABI does not appear between kernels, and iroh does not appear between a component and
  its kernel.

## State

**The database** guarantees one total order, that every acknowledged event and its file are on its
host's disk, and that a copy of its directory taken while it runs opens with every event acknowledged
before the copy began.

- It is one component on the host that `locket.nix` names, and keeps its events and files on that
  host's disk. A component of another host reaches it as it reaches any component on another
  host. The host's backup is the second copy, and is restored on the machine that takes a lost host's
  name. A deploy that names another host for the database is refused, because the events are on the
  first one's disk.
- An event belongs to a *topic*, at a position after that of every event before it in any topic (0 is
  before every event), with an optional key, an optional file, who wrote it, the database's time, and
  the event that caused it where its writer names one. The newest event for a key is the key's value;
  a removal is also an event.
- The database has three operations. `append` writes a batch of puts to a topic, all of them or none.
  `next` returns one page of a topic, or of one key of it: from the first event, from each key's
  newest value, or after a position, where it waits up to a minute for an event. A page says where the
  next one begins, so a reader that asks for page after page misses no event and sees none twice, and
  a page includes every append acknowledged before it was asked for. `file` streams the file of the
  event at a position, verified against its BLAKE3 hash as it is read. A table and a key's value are
  folds over the pages, computed by the same `Table` type in a kernel and in a component.
- A put can be conditional: it specifies the value its key must have, absent or its newest event
  at a position. Otherwise the append returns a conflict with the key's newest position, if it has
  a value.
- An append returns once, with its failure classified, and takes as long as its files do while their
  bytes keep flowing. A refusal names the serial of the declaration that judged it; a host that has a
  newer declaration returns `retry` for a refusal for good. A read waits for the database however long
  it does not answer. A caller that needs a deadline sets one.
- A database opened from an older copy goes on without the events after it. Each time the database
  opens, its positions go on from the time in milliseconds, so a position is never given twice, and
  `next` refuses one that this database never gave: the reader folds the topic again from its start.
- A topic of locket's that is keyed by host takes only a key that is the writer's host, or begins
  with it and `/`: a host writes its own status and things. A put's value must be its topic's event
  type and its key the event's own key; a removal is admitted by its key. The database refuses any
  other put.
- Each topic has a *retention*: forever, a period, or *compaction* (the newest event per key), which
  the database applies every minute. When an event that is its key's newest value expires, a removal
  is appended for the key. A file is kept while an event names it, and a day after.
- The events are one file, which only grows at its end or is replaced whole. That is what makes a copy
  of a running database open: the copy ends in whole events, but for one that was never acknowledged.
- An event's value is the postcard encoding of one type from `schema`. A topic is named
  `<namespace>.<name>.v<major>`, and a changed shape requires a new major version. A test pins the
  structural hash of each type, along with those of the database's records and of the messages between
  kernels.

| Topic | Key | Contents | Retention | Producer |
|---|---|---|---|---|
| `locket.declaration.v1` | none | The envelope: its serial, who deployed it, and the declaration it was made from | Forever | `kernel` of the database's host |
| `locket.thing.v1` | A maker, and a thing it makes at a place | How the thing was last found, and what the maker does about it: a build, an app, a host's system, each of its files | Forever | Each maker |
| `locket.status.v1` | A host | What its kernel runs, and its addresses | Compacted | `kernel` |
| `locket.failure.v1` | A host and its unit | Why a unit failed, how many times since its last event, the last lines it wrote, and the place of its record in the host's journal | A period | `nixos` |
| `locket.certificate.v1` | A hostname | Its certificate chain | A certificate's lifetime | `edge` on the first edge |

## Convergence

Everything that a declaration names is a *thing* that a *maker* makes, by one loop (`crates/maker`).
A maker finds what there is, plans the changes with a pure function, and gives the steps of each. The
loop publishes each change on `locket.thing.v1`, makes it, and looks again. A step that fails for now is
made again after a wait. One that is refused waits for a newer declaration, or until the thing is found
otherwise, as on a machine that lost its disk. The maker's own event says
that a declaration is `settled` or that something was `refused`, which is what a deploy follows.

`builder`, `nixos` and `nix-darwin` do not wait for the database (`Maker::WAITS`), because what they
make may be what repairs its host. They publish what they did once it answers.

**Building.** `builder` runs on one host. Its things are the builds that its store keeps, each a link
that roots the path against nix's garbage collector: `system <host>`, `app <name>`, and
`derivation <host>` for a system that it does not build. It makes one build at a time: nix realises
the derivation, `builder` signs the closure with an ed25519 key that it derives through `locket:key`
and whose public half the declaration names, and makes the link. A failed build is refused with nix's
last lines. The builder keeps what the newest declaration names and no more. Its nix fetches
dependencies from nix's own substituters.

A host copies what it lacks from the builder, once the event says that the builder keeps it. As the
database may be away, it also asks the builder every minute. The bytes are not in the database: they move by a call, `store.serve` of `locket:builder`, which carries what two nix
programs say to each other. The builder runs `nix-store --serve`, which reads its store and refuses
every write. The host runs `nix copy` from `ssh://localhost`, a store whose program nix runs itself,
without SSH: a shell that joins nix to the call. nix adds each store object once it is whole, and only
if the declaration's key signed it, so a copy that is cut short continues where it ended, several
hosts copy at once, and a host that was away copies only the newest.

A host of another platform than the builder's builds its own system, in `nixos` or `nix-darwin`.
Whoever deploys gives the builder every derivation through `derivations.add`, the same copy with the sides exchanged: the builder's nix asks, and the deploying machine's store
answers. A derivation needs no signature, as its contents determine its path. The builder keeps the
derivation of a system that it does not build, and that host copies it from there.

**Failures.** systemd records each failure of a unit in the host's journal. Once a minute `nixos` reads the
records after the last it published, and publishes the newest of each unit with their count, so a unit
that fails over and over takes one event a minute. `locket status` shows those of the last day.

**Switching.** The things of `nixos` are its host's: `system`, `app <name>`, `file <path>` and `boot`.
It finds from the host itself what the host runs and boots. It fetches the declared system, and
switches under a rollback timer, so that a switch that is not confirmed reverts by itself. A system
that changes the Linux kernel or a filesystem is booted into using systemd's boot counting.
`nix-darwin` does the same without rollback.

A switch and a counted boot are confirmed once another host of the locket has answered this one
(`answered` of `locket:kernel/host`), or at once in a locket of one host. So a system that cuts its
host off is not kept, and nothing waits for the database. Then `nixos` stops the timer and sets the profile, or writes
`/run/locket/confirmed`. `locket-boot-check.service` waits for that file before systemd marks the
boot good, and it alone decides whether a counted boot is kept.

The host keeps in the component's directory which system it tries, and which it gave up and why. A
component that starts again goes on from there, and tries a system that it gave up only for a newer
declaration. The unit that activates a system writes its output to `/var/log/locket`, from which a
failed activation's last lines are read.

**The edge.** `edge` is the only component with sockets, on every host and in the operator's kernel.
On an edge it listens on port 80, which redirects to HTTPS, and on each port of the declaration's
table (`schema::edge::Table`): 443 for each app's hostname, and each public port a module serves
through `locket.serve`, as `terminate` (TLS ends at the edge), `passthrough` (routed by SNI) or
`raw` (bytes untouched, for STARTTLS). It ends TLS for an app's hostname and sends each request
through `locket:kernel/apps` to the app's `wasi:http/handler`; it carries every module's connection,
behind a PROXY v2 header where the module's `serve` asks for one (with the SSL TLV where it ended
TLS), to the edge of the module's host
through `locket:edge`, which connects to the port on its loopback address. The first edge is the one
ACME client: it orders each hostname's certificate over TLS-ALPN-01, any edge carrying the CA's
connection to it, and publishes the chain. It orders a name only once the name resolves, and
looks again a minute later while it does not, so a name whose records a deploy writes late fails
no order. A name whose order failed is ordered again after a wait that doubles with each failure
in a row, which the instance keeps in memory. Each
certificate's key is derived from the locket's key by the command and sealed to every edge and to
the host whose modules serve the name,
whose edge writes the key and chain to files and whose `certificate.restartUnits` restart on
renewal. Out, `edge` exports `wasi:http/client`: it resolves, refuses every local address, and
sends over TLS. On every host it runs a `CONNECT` and SOCKS5 proxy for host software on the
loopback address, which reaches the internet from its own host if that host is an edge, and otherwise from the first
edge, and answers the relay's
access check. The relay, where the locket configures one, is iroh's, served by the locket's first
edge that runs NixOS, by name, which nix chooses and the files read from what that host serves.
Every edge forwards the relay's name, but its DNS records point at that host alone, which alone
answers QUIC address discovery.

**Secrets.** Each sealed file and derived secret of a host is an item of its own, sealed to the
component that switches the host: `nixos` on NixOS and `nix-darwin` on a Mac. Each is a thing,
`file <path>`. Before it switches, the component opens each item through `locket:key`, writes the file
below `/run/secrets` (a memory filesystem on NixOS, and a directory a Mac clears at boot), and removes
every other file there. What is published says whether a file is as declared, and never what it holds.
A bucket's plain files and its token's audience are in the declaration as they are, and the component
writes the token again every half hour. A change of items replaces no instance.

**Guests.** A guest of a Mac, `machine.hypervisor = { host, memory, disk }`, is no provider's
machine but the Mac's configuration: lib.nix sets it as the Mac's
`services.hypervisor.guests.<guest>`, with its platform's image, and the hypervisor's own module
applies it at each activation. Its home and sound are the hypervisor's defaults. The command
seals the guest's credential, its encoding, among the Mac's sealed files, and the Mac's
`nix-darwin` places it at `/run/secrets/<guest>.cred`. Only while the guest has no disk, the Mac's
activation reads it as root and hands a copy to the hypervisor's user, in a directory under `/tmp`
that only that user reads and that the activation removes after; the hypervisor writes it on the
ESP of the disk it creates as the systemd credential `locket`. The credential is opened on the
Mac alone, is in no plan and no store path, and the hypervisor knows nothing of locket.

**Providers.** A *provider* is a component for one vendor; each request names one of the vendor's
*accounts*. Every resource interface of `locket:infrastructure` (`machine`, `dns`, `bucket`,
`account`) has the same shape: `plan` returns the changes, computed by one diff of the configured
resources against the existing ones; `apply` plans again and makes one change that a person
approved, or leaves it if the account changed since the plan, and a change the account refuses is an
error. A request the vendor refused before acting on it, for its rate or as unavailable, is sent
again after the vendor's `Retry-After` or a backoff, for up to a minute; no other request is sent
again, since the vendor may have acted on it. A change that creates a machine is applied by
`machine`'s `create`, which receives its *provision*: the platform's image, as a stream, and the
host's credential, which no plan carries. A provider has only what it needs to reach its vendor: `wasi:http`
and its token. A `machine`, `dns` or `bucket` provider records itself
as the *owner* of each resource it creates and changes nothing it does not own; an `account`
provider changes what the account's settings configure. A bucket's access is federated where the
vendor supports it: the vendor exchanges the token of the component that writes the bucket, issued
by the locket's relay, and admits that component's key only for its own subject, so no vendor key is
stored and no writer reaches another's bucket.

## The command

The operator runs `locket` on any machine. It runs a kernel in its own process, keyed with the
locket's key, which every host accepts; that kernel runs each provider and `edge`. The components
its kernel runs act as themselves at the operator's site, bound by their worlds; only the command itself, through its kernel's own component
`kernel`, is the operator. Only the command reads the key and decrypts account tokens. Each
subcommand decrypts only what it uses.

The subcommands are `deploy`, `diff`, `status`, `run`, `new`, `seal` and `key`.
The exit code is 0 when converged, 1 on failure, 2 for a usage error, 75 when unfinished and 130
when interrupted. `run` ends with the code of the program it ran.

- `locket run <host> [program]` runs a program, or a shell, on a host as the user who types it. It asks
  the `locketd` of its own machine, so it needs no key, and that kernel keeps the connection to the
  host for the next. On a terminal, the program has one of its own. `--recover` calls the host itself
  with the locket's key, as `root`.
- The declaration is computed before the operator's kernel starts, so an error at that stage
  changes nothing; the buckets' access and the serial are added once the providers and the
  hosts answer.
- A deploy applies its plan in a fixed sequence: machines, buckets, records and accounts; then the
  declaration is signed, published where the database answers, which reserves its serial, and sent
  to each host. A zone with a name whose edge's addresses are not yet known is *late*: the person
  consents to what it names, and once the hosts have the declaration it plans once and applies only
  creating or updating what was consented, refusing the rest. Then the declaration is published if it
  was not. A guest that did not accept it is created when its Mac switches to the published
  declaration, so it is sent the declaration again, for as long as creating a machine takes. Then the
  derivations are copied to the builder, which may be such a guest, and the hosts are followed. A
  failed action stops only the actions that need it: a host whose machine was not created is not sent
  the declaration. A failed copy to the builder fails the deploy, and the hosts that accepted the
  declaration are still followed.
- `diff` runs a deploy of the files in the simulation, inside the command's own process, and prints
  what it does; with `--expect FILE` the same run is a test, which fails where a line of the file is
  not met. It starts from an *observation*: the running declaration, the hosts' serials, statuses,
  systems and certificates, and each response a provider read from its vendor to plan, which the
  operator's kernel passes on (`Builder::reads`). The stand-ins answer from those responses, each host
  starts on the system it was observed to run, and the person's own key opens what is sealed. The run
  is a function of the files, the observation and one seed; the observation is one value, kept in the
  locket's state on the machine, from which `--offline` runs again. It reaches nothing outside the
  process, and its hosts' files are in a temporary directory that is removed when it ends.
- A diff says what it assumed: a switch happens *if it builds and activates*, a certificate comes *if
  the CA issues it*, a host that did not respond is warned about, and an app that is not built on the
  machine does not run its code. A diff evaluates only the files, since the running declaration needs
  no nix; what the old and the new systems boot, which decides whether a host restarts, comes from
  their derivations, read by one `nix derivation show`. A stand-in that is kinder than its vendor
  makes a diff lie, so a rule the vendor documents is one the stand-in has.
- The plan a person consents to is the providers' own, asked again by `deploy`: a provider applies
  only the exact change it plans again from the vendor's answers. A diff computes that plan too, and
  warns where the run's differs, which only a mistake of a stand-in causes.
- A Mac creates a guest only when it switches, and a deploy follows its hosts through the database. So a locket's first deploy is
  refused before anything changes while a guest that is the database's host does not respond. A person
  creates such a guest first, as any machine no provider creates: its credential goes at
  `/run/secrets/<guest>.cred` on its Mac, and the Mac's next switch creates it.
- Where the database does not answer, a declaration is sent to each host before it is published: on
  a first deploy, no host has a database until it has a declaration. Each host responds with its
  addresses, which is how the command learns the address of an edge that a person installed.
- A failed build fails the deploy, and no host switches to a system that did not build. A deploy ends converged, or unfinished
  when no host has changed for twenty minutes, which is twice the time a switch waits for
  confirmation.
- A machine's image is built by nix when a plan creates the machine, and is sent with the change
  that creates it, together with the host's credential. The image is generic. A host's
  credential is a systemd credential stored in one place, `/loader/credentials/locket.cred` on
  its ESP. The provider, or a guest's hypervisor, writes it into the disk it creates.
- A machine no provider creates, a Mac among them, is one a person installs:
  `locket key credential <host> <directory>` writes its first files. `locket.cred`, its
  credential, goes on its ESP or, on a Mac, at `/Library/Application Support/locket/locket`.
  `declarations`, the files' declaration signed with the locket's key, goes in its state directory
  as `kernel/declarations`, so the host starts with nobody to ask. Then its first `nixos-rebuild`
  or `darwin-rebuild switch --flake .#<host>` installs its system.

## The tree

```
bin/locket  bin/locketd  bin/launcher
crates/{identity, schema, locket, net, kernel, database, unsafe, manifest, simulation, maker, infrastructure, system}
components/edge
components/system/{builder, nixos, nix-darwin}
components/infrastructure/{cloudflare, github, google-cloud}
tests  tests/guests/*  fuzz/  nix/
```

Binaries are in `bin/`; the libraries they link, and the libraries the components share
(`locket`, `infrastructure`, `system`), are in `crates/`; components are in `components/`, by area where an area has several. Each package
is named after its directory, except the command's, `cli`, beside the SDK `locket`, and each test
guest's, `guest-<directory>`.
`bin/launcher` is not a cargo package: it is the program launchd runs on a Mac, which runs
`locketd` or the activation as its child, one file that rustc builds alone. An edit of the file, even
of a comment, costs each Mac's owner a grant of Full Disk Access, so it changes only with what it does.
`nix/tree.toml` lists every dependency a crate may have within the tree, and `nix/gate`'s step
`tree` checks cargo's dependency graph against it. `fuzz/` is cargo-fuzz's crate, outside the
workspace: a target for each hand-written decoder of bytes that a host reads from a file or a
peer. A type that postcard decodes needs none.

| Crate | Contents | May depend on |
|---|---|---|
| `crates/identity` | The key and everything derived from it: seeds, keys, tokens, encryption, signatures | |
| `crates/schema` | Everything signed, logged or sent; each request type, generated from the WIT by its build script | `identity` |
| `crates/locket` | The API components are written against: the WIT, its bindings, typed topics, settings, the declarations, `Process`, the filesystem and `retry` | `schema` |
| `crates/net` | An iroh endpoint from a key; messages and their streams; an in-memory network | `identity`, `schema` |
| `crates/kernel` | The kernel: wasmtime, linking, admission by the declaration, and native components registered by name | `identity`, `schema`, `net` |
| `crates/database` | The database, a native component: the events, their files, and what a topic takes | `schema`, `kernel` |
| `crates/unsafe` | The one door to native code, a native component, whose library is `unsafe_`: any program run as `root`, and the system's own login | `schema`, `kernel` |
| `crates/manifest` | Nix's output as types, and the declaration computed from it | `identity`, `schema` |
| `crates/simulation` | A locket in one process: its kernels, with a typed stand-in for each system outside it | `identity`, `schema`, `net`, `kernel`, `database`, `unsafe`, `manifest` |
| `crates/maker` | The loop that makes what is declared: finds, plans, publishes and makes | `locket` |
| `crates/infrastructure`, `crates/system` | Code shared by the infrastructure components; code shared by the system components | `locket`, `maker` |
| `components/edge` | One WebAssembly component: `world.wit`, `component.toml`, `src/lib.rs` | `locket` |
| `components/infrastructure/*`, `components/system/*` | The components of an area | `locket`, and the area's crate |
| `bin/locket` | The command, package `cli` | `identity`, `schema`, `net`, `kernel`, `unsafe`, `manifest`, `simulation` |
| `bin/locketd` | `locketd`, a `main` over `kernel` that registers `database` and `unsafe` | `identity`, `schema`, `net`, `kernel`, `database`, `unsafe` |
| `tests` | The tests that involve more than one component, over `simulation` and the command | Any |
| `tests/guests/*` | The components the tests run, built by `tests/guests/build` | `locket` |

- A crate's interface is what its `lib.rs` exports. If a caller needs more, the interface is wrong.
  An item that is public only for a test is a defect. The kernel's builder's `clock`, `seed`,
  `network` and `ordered`, and `Unsafe::with`, are not: they are how the simulation gives a kernel its
  clock, randomness, network and scheduling, and a host its programs and operating system. Nor is a
  crate's `fuzz` module, which exists only under `cfg(fuzzing)`, as cargo-fuzz builds it, and
  exposes a private decoder to its fuzz target. The simulation reads the file in which a kernel
  stores its declarations, and assembles the operator's kernel from public items as the command
  does.
- When a crate needs something from the rest of the system, it defines a trait of its own, and
  `kernel` implements it. `kernel` contains no component logic. The one exception: a native
  component implements `kernel::Native`, and its program registers it by name, as a tower
  `Service` depends on tower.
- The WIT is one root, `crates/locket/wit`: `locket:kernel` in `kernel.wit`, and locket's other
  packages and WASI's in `deps/`. Every generator reads it through its path list, a component's
  as `[<root>, "world.wit"]`; the command resolves a component's `world.wit` against the root it
  embeds. No source is a symbolic link. `schema`'s build script generates from it each
  interface's name (`schema::interface`), and each native component's world from its crate's
  `world.wit`. Rust code names a locket interface through `schema::interface`; a version is
  written by hand only in WIT and in wit-bindgen's `with`, whose keys must carry one and which the
  compiler checks against the WIT. wasmtime's `bindgen!` takes its keys without one.
- No interface type is written by hand: use `wit-bindgen` in a component, wasmtime's `bindgen!` in a
  native crate, and `schema`'s build script for request types. Where a native crate's types must
  derive `postcard_schema::Schema` (a request's), it uses `wit-bindgen` instead, with
  `additional_derives_ignore` for the types `Schema` cannot cover (`wasi:sockets`' IPv6 address), as
  `tests` does.
- A type belongs in `schema` only if it is signed, logged, or sent between two crates or hosts, or
  if it is part of the database's API used by both kernels and components: the operations, the typed
  topic and pages built on them, and their fold. It may also hold a pure function of those
  types that two crates must agree on, such as `edge::Table`.
- No code refers to a specific other component by name, except a vendor's provider, which is the
  component of the vendor's name and must export the interface of the request; the command finds
  any other component by the interface it exports. A `match` on a caller decides nothing
  beyond what the declaration and the kernel's admission already decide.

## Changing it

**Code.**
- Design first: settle a crate's public items and module layout before writing function bodies.
  When a module is replaced, delete it and have it rewritten by someone who has not read the old
  version.
- Follow Rust's standard idioms and the API Guidelines. Give values real types, not strings. Use
  a foundational crate's types directly; do not wrap them. Parse through the standard traits.
- Use the ecosystem's current crate the way its maintainers intend. Do not reimplement what
  exists.
- When the design does not cover a case, stop and report it. Do not add a branch for it.
- A decision taken before anything changes is a pure function of what was observed, returns a
  typed error variant when it refuses, and is unit tested.
- A library returns its crate's `thiserror` enum, with a separate variant only where some caller
  handles it differently, and the cause as `#[source]`. A failure is classified as transient once,
  where its cause is detected, and read through `is_transient()`; retries use backon. Two retries
  read more: `database` retries an operation while no instance answers it (`is_unavailable`), and
  `system` counts every failure of the host's own store in a fetch, `nix copy` included, as
  transient, so a fetch is attempted until it succeeds. An outcome
  the database records is a typed value. Only the command uses `anyhow`.
- The locket's file is nix; other configuration is TOML; the wire format and the store use
  postcard. JSON is used only for what nix or a vendor speaks: a vendor's options reach its
  provider as the JSON nix emitted, opaque bytes on the wire that only the provider reads, and
  JSON is otherwise never on a wire or in a store; an in-memory `serde_json::Value` that diffs
  values generically is allowed.
- No `unsafe` except in generated bindings and the launcher's declarations of libc's `signal` and
  `kill`. No `unwrap` outside tests; use `expect` with the invariant it relies on.

**Voice.** Everything a person reads (command output, error messages, rustdoc, and this file) is
written in the plain technical register of the Rust toolchain: cargo's output, rustc's
diagnostics, and the standard library's documentation.
- Command output follows cargo. Progress is a bold verb right-aligned to twelve columns,
  followed by its subject (`   Switching laptop`, `    Finished deploy in 4m 12s`). Diagnostics
  start with `error:`, `warning:`, `note:` or `help:`. A plan line starts with `+`, `-`, `~` or
  `±`, or `=` for what is unchanged.
- A message is lowercase, has no trailing period, and states the thing and what went wrong:
  `failed to read credential at {path}`, `unknown key {key}`, `expected X, found Y`. A
  suggestion goes in a separate `help:` line.
- Rustdoc describes what an item does, in the standard library's style: "Returns …", "Creates
  …", with `# Errors` and `# Panics` sections. A comment describes what the code does, never its
  history or an alternative.
- Use the ordinary word: "configured", "exists", "created", "added", "running", not "stated",
  "held", "made", "brought in", "standing". Do not personify code or chain possessives ("its
  kernel's status's host"). Do not write definitional sentences that restate a name, slogans in
  place of explanations, or lists of three for rhythm.

  | Before | After |
  |---|---|
  | ``error: this machine is no host of a locket; name the locket's files with `-C` `` | `error: this machine is not a host of any locket`, then ``help: pass `-C <DIR>` with the locket's directory`` |
  | `✗ laptop: its switch failed: not confirmed within the confirm timeout; reverted` | `error: failed to switch laptop: switch not confirmed before the timeout; reverted` |
  | `` `{0}` has no build `` | `` the build of `{0}` failed `` |

**Tests.**
- Tests run in-process only. `tests::Sim` is a locket in one process, the hosts and stand-ins of
  `crates/simulation` with the command beside them: a test gives it the locket
  as nix evaluates `locket.nix`, a typed value (the canonical one is `manifest::test::locket`),
  as it gives a host's evaluation, and the `Sim` starts with the command's own deploy. Nix, each
  machine, the internet, each vendor and ACME are typed stand-ins that are always present; a test
  changes their state and inspects what they did. A vendor's stand-in fails as the vendor does
  where a test sets it to (`tests::vendors::Failing`): it refuses requests for their rate (429,
  with `Retry-After` where the vendor sends one) or as unavailable (503), pages its listings,
  leaves Compute Engine's operations running for some polls, and loses the answer to a write it
  acted on (502).
- Time is the kernel's clock over tokio's paused clock, and every key, address, fault and delay
  is derived from one seed. A test sleeps to let time pass and never advances the clock
  directly. Each test runs with several seeds, and a failure reports the seed that reproduces it.
  The exceptions run iroh on loopback in real time, once: `net`'s tests of its iroh endpoint, and
  `kernel::a_message_and_its_streams_cross_iroh_whole` (`tests::in_real_time`).
- A skewed simulation (`Builder::skewed`, or any while `LOCKET_SKEW` is set) offsets each host's
  wall clock by up to five minutes either way; the operator and the vendors keep the simulation's.
- A test that runs the schedule of faults (`tests::Faults`) partitions sites, the operator's
  among them, stops hosts, and delays and drops messages, then heals everything and checks what
  its name states. It counts the rare states its faults reached (`tests::Reached`). The
  workload's test (`tests::Workload`) deploys changes drawn from the seed under the schedule, each
  one a person makes to the files, then heals everything, and the locket must converge.
- A test changes things the way a person does: by changing that value or a file, then
  deploying. A test signs a declaration that no files produce only when its name explains what
  the files cannot express. A stand-in rejects what the real system would reject: a call it does
  not model, or a token or signature that does not verify.
- Pure logic is unit tested against the canonical locket's values in `schema::test` and
  `manifest::test`; the manifest's own tests use its fixture, `crate::fixture`.
- Each test checks one rule of the design, and its name states that rule. Tests assert typed
  values and variants. Text is asserted only where a person reads it, or where the text itself is
  the rule.

**Building.**
- `nix/check run` type-checks the tree whenever a source changes. `nix/check <paths>` waits for its
  round of the sources as they are, then prints its diagnostics for the given paths, such as
  `crates/kernel` or `components/system/builder`. Nothing else runs cargo while code is being written.
- Commit each change, and run the gate once per batch of related commits; a branch runs the gate
  on its head before it is reported, and keeps working while it runs. Branches that are ready
  merge without a gate of their own. A checkpoint (a push, a release, the re-bootstrap) runs
  `--full` once; a checkpoint that fails is bisected by the branches merged since the last one.
- `nix run .#gate` proves a batch, one gate at a time per machine: `fmt`, `tree`, `wasm`, `clippy`,
  `test`, `doc`, with the tests of `tests` for one seed. A step other than `fmt` whose inputs (the files it reads,
  the dev shell, the seeds) are those of its last pass in the worktree prints `cached`.
  `--from <step>` resumes, `--only <step>` runs one; logs are in `target/gate/`.
- `nix run .#gate -- --full` runs every test for every seed; `fuzz`, each fuzz target over its
  corpus; and `nix flake check`, the full proof and CI's: the package, the launcher's lint, the
  image on Linux, the app template and the nix checks.
- `nix/soak [<rounds>] [<seconds>]` runs what the gate cannot afford: each round, the tests of
  `tests` over three random seeds, the schedule's tests over 1,000 and the workload's over 100,
  both with skewed clocks, failing where they never reached a state they count; it prints the
  seeds of a run that fails. Then each fuzz target runs beyond its corpus.
- `nix build .#default` builds the package (`locket`, `locketd`, the release).
- `nix build .#switching` boots the image as a real machine, switches it, and reverts a switch whose
  activation fails. Run it before a release and after a change to switching; the gate does not.
- The journal is under `~/notes/transcripts/003-locket/claude/`: the newest numbered file is the
  checkpoint, and briefs and reports are under `agents/`.
