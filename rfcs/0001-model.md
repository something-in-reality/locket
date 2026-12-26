- Feature Name: `model`
- Start Date: 2026-12-26
- Status: Accepted, 2026-12-26
- Supersedes: `DESIGN.md`, `SPECIFICATION.md`

# RFC 0001: The Locket model

## Summary

Locket manages a set of NixOS and nix-darwin hosts, and their resources at external providers, from one Nix configuration. `locket deploy` evaluates the configuration and appends the result to an event log as a signed *deployment*. Each host switches to the system that the newest deployment names for it. Resources outside the hosts, such as VM instances, DNS records and repositories, are listed in the system of the host that manages them, and one reconciliation loop applies that list.

This RFC defines the terms, the stored and transmitted types, the interfaces and the guarantees of version 0.6.0. It replaces the present architecture.

## Motivation

The present implementation has 30,923 lines of program code and 23,888 lines of tests. A review on 2026-12-26 counted 56 rules that a reader has to know, and judged 39 of them to be avoidable, wholly or in part. Seven of the 39 were traced to a failure on a real host.

Three cases show the pattern. Each problem was answered by an additional mechanism, and each mechanism required more:

1. **A release could not install its successor,** because hosts had to parse a declaration that a newer release had written. The answer was field-by-field compatibility, provider versions and an "unknown" case in each enumeration.
2. **A server lost its network after a kernel update.** The answer was a rollback program with four state files: 1,757 lines with tests. That state later caused a fault of its own.
3. **Hosts obtained bucket credentials from an external identity service.** The answer was an issuer, a token exchange and a test double: about 2,000 lines with tests, for three hosts.

**Goals**

- A person can state the model in a few sentences and derive the behavior from them.
- There is one mechanism for each purpose.
- NixOS, systemd, Nix, iroh, wasmtime, rustic and SlateDB do what they already do. Locket connects them.

**Non-goals**

- Compatibility with releases before 0.6.0. Hosts are migrated once, by hand.
- High availability of the log.
- Mitigation of faults that have not occurred on a host, such as skewed clocks or hostile members.

## Guide-level explanation

### Concepts

- A *locket* is a named set of hosts with one root key and one configuration.
- The *configuration* is a flake that describes the desired state of a locket.
- The *root key* is a secret that the user keeps as a 24-word mnemonic. The *locket's key* is derived from it, and every host key from the locket's key.
- A *host* is a machine that runs `locketd`. Its public key is its iroh endpoint ID, which addresses and authenticates it.
- A *system* is the store path of one host's NixOS or nix-darwin configuration.
- A *deployment* is a signed event that names one system for each host and references the configuration. The newest deployment is the desired state.
- A *resource* is a declared object outside every host. A *remote object* is an object that exists at a provider.
- A *provider* maps resources to the API of one external service. A *namespace* is the unit that a provider lists as a whole, such as a DNS zone. It belongs entirely to one locket.
- The *log* is a totally ordered sequence of signed events. The *log host* stores it in an object store or a directory.
- An *app* is a WebAssembly component that consumes events and requests, and returns events and responses.

### A configuration

```nix
{
  name = "home";
  users = [ "alice" ];

  log = { host = "server"; storage = "gs://example-log"; };
  builder = "workstation";
  proxy = "server";

  accounts.cloudflare = ./accounts/cloudflare;      # "example.org" = { ssl = "strict"; };
  accounts.google-cloud = ./accounts/google-cloud;  # example-project = { };

  hosts.laptop = { platform = "aarch64-darwin"; deploy = true; modules = [ ./modules/base ]; };
  hosts.workstation = {
    deploy = true;
    hypervisor = { host = "laptop"; memory = "12GiB"; disk = "250GiB"; };
    modules = [ ./modules/base ./modules/dev ];
  };
  hosts.server = {
    google-cloud = { project = "example-project"; zone = "us-central1-a"; machine-type = "c4a-standard-1"; disk = "50GiB"; };
    modules = [ ./modules/base ./modules/mail.nix ./modules/notes.nix ];
  };
}
```

```nix
# modules/notes.nix: an app and its public address
{ inputs, ... }: { locket.apps.notes = { package = inputs.notes; address = "notes.example.org"; }; }
```

The address appears once. The NixOS modules derive the DNS record, the certificate and the proxy's route from it.

### Deploying a change

After `address` is changed to `memo.example.org`:

```text
$ locket deploy
~ server       switches in place: locket-proxy, acme-memo.example.org
~ workstation  switches in place: locketd
+ cloudflare/example.org/A/memo.example.org     → google-cloud/example-project/address/server
- cloudflare/example.org/A/notes.example.org
Deploy, and delete 1 remote object? [y/N] y
deployment 9 by alice@laptop
  workstation  confirmed  12 s
  server       confirmed  21 s
  cloudflare   +1 -1      23 s
```

A deletion that destroys data, such as a disk or a repository, has to be confirmed by typing its name. If the user declines to replace a resource, nothing is deployed. If the user declines to delete an undeclared object, it stays, and the next plan lists it again.

A host that is offline applies the newest deployment when it next connects. The command reports it as pending and can be interrupted.

| Command | Effect |
|---|---|
| `locket diff` | prints the plan |
| `locket deploy` | prints the plan, asks, and deploys |
| `locket log [prefix]` | prints events; `--follow` waits for more |
| `locket run <host> [command]` | opens a shell or runs a command on a host |
| `locket encrypt <file>`, `decrypt <file>` | edits or prints a secret |
| `locket key` | creates or prints the root key; writes a host's credential |

### Events and streams

Data that hosts exchange is an *event* if it has to outlast the exchange: a deployment, the outcome of a switch, an order in an app, a backup. Large contents are a *blob* that an event references. Data that only a waiting peer needs is a *stream*: a shell, a web request, a store path that is being copied. Streams do not require the log.

State that never leaves a host, such as mail or a home directory, lies in a directory that a module declares persistent. It is backed up to the log.

### An app

An app is a function from events to events. The runtime passes the events that the app subscribes to, and appends the returned events and the app's new position atomically.

```rust
impl Consumer for Billing {
    /// Returns one invoice for each order.
    async fn handle(events: Vec<Event>) -> Result<Vec<Put>, Error> {
        events.iter().map(|event| {
            let order: Order = event.json()?;
            Put::json(format!("billing/invoice/{}", order.id), 1, &Invoice::for_order(&order))
        }).collect()
    }
}
```

With `subscribe = [ "shop/order/" ]`, the app `billing` runs on any host, does not call `shop`, and needs no database.

### Operation by example

| Situation | Behavior |
|---|---|
| The builder is offline during a deployment | The deployment references the configuration. The builder evaluates and builds it when it returns; other hosts wait for their systems. |
| The log host is offline | The user's host accepts the deployment, and the other hosts obtain it from there. Apps cannot append; services continue. |
| An update disconnects a host | The system is not confirmed. The host reboots into the previous one after 600 s. |
| A new kernel panics on its first boot | The next boot starts the previous system. |
| A new cloud server is declared | The user supplies the root key once. The provider creates address, disk and instance. The instance boots, applies the deployment and switches. |
| Locket itself is updated | Each host switches to its new system, which contains the new `locketd`. |
| Cloudflare is unavailable | The controller appends the error and retries. Reconciliation of other namespaces continues. |

## Reference-level explanation

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD", "SHOULD NOT", "RECOMMENDED", "NOT RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be interpreted as described in [BCP 14](https://www.rfc-editor.org/info/bcp14) when, and only when, they appear in all capitals, as shown here. Each rule has an identifier that at least one test names.

### Keys and secrets

The locket's key is derived from the root key and the locket's name, and a host's Ed25519 key and age identity from the locket's key and the host's name, with BLAKE3 [`derive_key`](https://docs.rs/blake3/latest/blake3/fn.derive_key.html). One flake can contain several lockets whose keys derive from one root key. Other secrets that Locket needs, such as a backup password, are derived in the same way.

A secret that a third party issues is an age file in the configuration. It is part of the system of each host that uses it, and an activation script decrypts it to `/run/secrets`. To add a recipient, a user needs the locket's key or a host that is already a recipient.

> `r[key.derived]` A host key MUST be derived from its locket's key and the host's name.
>
> `r[secret.recipients]` `locket deploy` MUST reject a configuration in which a secret's recipients are not exactly the locket's key and the hosts whose systems contain the secret.
>
> `r[secret.system]` An encrypted secret MUST be part of the system's closure and of the `restartTriggers` of each service that reads it.

### Event

```rust
/// A signed, immutable record in the log.
///
/// An event sets the value of its key and supersedes the key's previous event. An event with neither a
/// value nor a blob is a *tombstone*, which removes the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// The key that this event sets, at most 512 bytes.
    pub key: Key,
    /// The version of the key: 1 for its first event, then one more than the event that it supersedes.
    pub version: u64,
    /// The value, at most 1 MiB.
    pub value: Option<Json>,
    /// The BLAKE3 digest of a blob, which was stored before the event.
    pub blob: Option<Digest>,
    /// The time at which the signer created the event.
    pub time: Timestamp,
}

/// An encoded value and its signature.
///
/// The signature covers a domain separator and the encoded bytes. Hosts store and forward these bytes
/// unchanged, so the encoding does not have to be canonical.
pub struct Signed<T> {
    bytes: Bytes,
    signer: PublicKey,
    signature: Signature,
    _type: PhantomData<T>,
}
```

A key is `deployment`, or starts with `host/<name>/` or with the name of an app.

### Deployment

```rust
/// The desired state of a locket: the value of the event `deployment`.
///
/// The event's blob is the configuration, a `tar.zst` archive of the flake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    /// The hosts of the locket, signed by the locket's key.
    pub members: Signed<Members>,
    /// The host that stores the log.
    pub log: HostName,
    /// The host that builds the NixOS systems.
    pub builder: HostName,
    /// The system of each host.
    pub systems: BTreeMap<HostName, StorePath>,
    /// The remote objects whose deletion the user confirmed, by the provider's id.
    ///
    /// An object that is created later has another id and is not covered.
    pub deletions: BTreeSet<(Namespace, RemoteId)>,
}

/// The hosts of a locket.
pub struct Members {
    /// Incremented by each change.
    pub version: u64,
    pub hosts: BTreeMap<HostName, Member>,
}

/// The public keys and the authority of one host.
pub struct Member {
    pub endpoint_id: PublicKey,
    pub recipient: age::pq::Recipient,
    /// Whether the host can sign deployments and open shells on other hosts.
    pub deploy: bool,
}
```

`locket deploy` performs these steps:

1. Evaluate the configuration to one store path for each host.
2. Compute the plan from the resource manifests of the new systems and the last reported current state, print it, and request confirmation.
3. Store the configuration as a blob, and append the signed deployment with the successor of the current version. If the log host is unavailable, the user's own host accepts the deployment, and every other host obtains it from there.

A change to `members` requires the locket's key.

The signature, not the transport, authenticates a deployment. A host obtains it from the log host, from any other host, or from the credential with which it first boots.

> `r[deployment.authorized]` A host MUST reject a deployment that is not signed by the locket's key or by a member whose `deploy` is true, or whose `members` is not signed by the locket's key. The members are those of the deployment itself. It MUST reject one without a blob.
>
> `r[deployment.monotonic]` A host MUST reject a deployment whose version is not greater than that of the newest one it has accepted, or whose `members` has a lower version.
>
> `r[deployment.peers]` A host MUST store the newest accepted deployment and its blob, MUST return both to any member, and MUST wait at every other host for a newer one.
>
> `r[deployment.build]` The builder MUST evaluate the configuration and MUST NOT serve a system whose store path differs from the one in `systems`. A nix-darwin host builds its own system by the same rule.
>
> `r[deployment.stable]` The layouts of `Signed`, `Event`, `Deployment` and `Members`, the functions of the log, and the store-copy stream MUST NOT change incompatibly after 0.6.0.

### System

A NixOS host applies a system as a *confirmed commit* ([RFC 6241 §8.4](https://www.rfc-editor.org/rfc/rfc6241#section-8.4)). The system profile names the last confirmed system.

1. The host copies the closure from the builder and records the system in a second profile, `system-profiles/trial`, as the generation whose number is the version of the deployment.
2. If the kernel, initrd, kernel modules, kernel parameters, switch inhibitors and `fstab` equal those of the booted system, the host runs `switch-to-configuration test`. Otherwise it installs a boot entry with one attempt, using systemd-boot's boot counting, and reboots.
3. When `locketd` of the new system has connected to a relay or to another host, the host confirms the system: it writes the boot entries, removes the boot counter, sets the system profile, and writes the boot entries again. This order leaves a bootable default after an interruption at any step.
4. Otherwise the host reboots after the confirm timeout.

The two profiles and the boot entries are the only state.

> `r[system.confirm]` A host MUST NOT make a system its boot default before `locketd` of that system has connected to a relay or host other than itself.
>
> `r[system.rollback]` A host that has run a system other than the confirmed one for the confirm timeout, 600 s, MUST reboot.
>
> `r[system.once]` A host MUST NOT attempt a system again for a deployment for which it rolled the system back.
>
> `r[system.panic]` A NixOS host MUST set `panic=10` and `boot.panic_on_fail`, so that a failed boot ends in a reboot.
>
> `r[system.reported]` A host MUST append the outcome of each switch once the log is available: confirmed, with the names of failed units, or rolled back. A failed unit MUST NOT cause a rollback. The builder reports a failed build.

A nix-darwin host activates the system and sets the profile without confirmation. The user has physical access and can run `darwin-rebuild --rollback`.

### Resources and reconciliation

The modules of a host's system contribute resources to one manifest, `/etc/locket/resources.json`. The manifest of the builder contains the resources of all accounts, and that of a Mac contains its guests.

```rust
/// The resources that one host manages. An empty namespace is still listed.
pub type Manifest = BTreeMap<Namespace, BTreeMap<ResourceName, Attributes>>;
```

A `Namespace` is `<provider>/<name>`, such as `cloudflare/example.org`, and a `ResourceName` is `<kind>/<name>`. `Attributes` is a JSON object in which a value can refer to an attribute of another resource, such as a server's address. The controller resolves the reference from the current state that the same host has read.

```wit
/// Maps resources to the API of one external service.
@since(version = 0.6.0)
interface provider {
    use log.{json, error};

    /// A kind of resource. Kinds are listed in creation order and deleted in reverse.
    record kind {
        name: string,
        /// Attributes that cannot be updated: a change requires replacement.
        immutable: list<string>,
        /// Attributes that are set at creation and excluded from comparison.
        initial: list<string>,
        /// The data that a deletion destroys, such as "the contents of the disk".
        data: option<string>,
        /// Whether its objects can be deleted. A zone setting cannot.
        deletable: bool,
    }
    record remote-object { kind: string, name: string, id: string, attributes: json }

    kinds: func() -> list<kind>;
    /// Returns every object of these kinds in `namespace`.
    %list: async func(namespace: string) -> result<list<remote-object>, error>;
    create: async func(namespace: string, desired: remote-object) -> result<_, error>;
    update: async func(namespace: string, desired: remote-object) -> result<_, error>;
    delete: async func(namespace: string, id: string) -> result<_, error>;
}
```

One controller serves all providers. For each namespace it lists the current state, computes the plan, applies it and reports the result. It repeats this every 15 min, or after 1 min following an error or an unresolved reference.

```rust
/// Computes the changes that turn `current` into `desired`.
///
/// Only attributes that `desired` contains are compared. An object is deleted only if `deletions`
/// contains its id. `locket diff` calls this function with the last reported state.
fn plan(kinds: &[Kind], desired: &Resolved, current: &[RemoteObject], deletions: &BTreeSet<RemoteId>) -> Plan;
```

> `r[reconcile.current]` A controller MUST NOT modify a remote object unless its `locketd` was started from the system that the newest deployment names, and that system is confirmed.
>
> `r[reconcile.confirmed]` A controller MUST NOT delete a remote object, including for replacement, unless the newest deployment lists its id in `deletions`.
>
> `r[reconcile.unresolved]` A controller MUST NOT modify a resource that has an unresolved reference, and MUST reconcile the other resources of its namespace.
>
> `r[reconcile.reported]` A controller MUST report the kind, name and id of every object in a namespace, and the attributes that the manifest contains. It MUST NOT report other attributes.

`r[reconcile.current]` ensures that a manifest and the provider that applies it come from one configuration, and that a host that rolled back does not restore old resources.

### Log

```wit
@since(version = 0.6.0)
interface log {
    use wasi:clocks/system-clock@0.3.2.{instant};

    type json = string;
    type position = u64;
    type digest = list<u8>;

    variant error {
        /// A version is not the successor of its key's current version.
        conflict,
        /// The operation can succeed later.
        unavailable(string),
        /// The operation cannot succeed unchanged.
        rejected(string),
    }

    record put { key: string, version: u64, value: option<json>, blob: option<digest> }
    record event {
        position: position, key: string, version: u64, value: option<json>, blob: option<digest>,
        /// The host that signed the event.
        signer: string,
        time: instant,
    }

    /// Appends `events` atomically and returns once they are durable in the backing store.
    ///
    /// # Errors
    ///
    /// - `conflict`: no event is stored.
    /// - `unavailable`: the events may have been stored. Retrying with the same versions stores them once.
    append: async func(events: list<put>) -> result<position, error>;

    /// Returns at most 256 events whose key starts with `prefix`, in order, tombstones included.
    ///
    /// Without `after`, returns the current event of each key. With `after`, returns the events
    /// that follow it, and waits up to 60 s for the first one.
    read: async func(prefix: string, after: option<position>) -> result<list<event>, error>;

    /// Stores a blob and returns its BLAKE3 digest.
    put-blob: async func(contents: stream<u8>) -> result<digest, error>;
    /// Returns the contents of a blob from `offset`.
    get-blob: async func(digest: digest, offset: u64) -> result<stream<u8>, error>;
}
```

The version provides optimistic concurrency control, idempotent retries and replay protection. For the key `deployment` it is the number that the command prints.

> `r[log.version]` The log MUST reject an event whose version is not the successor of its key's current version. For `deployment` it MUST accept any greater version, because hosts can accept deployments while the log is unavailable. A tombstone does not reset the version.
>
> `r[log.signed]` The log MUST reject an event whose signer is neither a member nor the locket's key, and an event under `host/<name>/` that this host did not sign. A reader MUST verify the signature.
>
> `r[log.single]` A host MUST NOT open the log's storage unless the newest deployment names it in `log`.
>
> `r[log.retention]` The log MUST retain the current event of each key and every deployment. It MAY delete a superseded event, and a blob that no retained event references, after 30 days.

### Apps

```wit
@since(version = 0.6.0)
interface consumer {
    use log.{event, put, error};
    /// Handles the next events of the app's subscription, in order.
    ///
    /// After an error the runtime restarts the app, which receives the same events again.
    handle: async func(events: list<event>) -> result<list<put>, error>;
}

world app {
    import log;
    import secret;                      // get: func(name: string) -> option<list<u8>>
    import wasi:http/client@0.3.2;
    export consumer;
    export wasi:http/handler@0.3.2;
}
```

Each app declares its own world with the subset of these imports and exports that it uses. The runtime links no other interface. The app reads its state from its own keys at start. Each app is a systemd service that executes the component runtime, so systemd supervises it and applies its resource limits. Providers are components of a second world, which imports `secret` and `wasi:http/client` and exports `provider`.

> `r[app.atomic]` The runtime MUST append the events returned by `handle` and the app's new position in one `append`, and MUST restart the app if that append fails.
>
> `r[app.prefix]` The runtime MUST NOT let an app write a key outside its own prefix, or read one that its `subscribe` option does not list.

### Streams

| Stream | Accepted from |
|---|---|
| `log`: the functions above | members and the locket's key. The log host serves all keys; other hosts serve `deployment` and its blob |
| `nix`: copies store paths, by Nix's own protocol | members |
| `connect`: a connection to a declared public hostname, never to a port | the proxy |
| `shell`: a login session with PAM | members whose `deploy` is true, and the locket's key |

> `r[stream.member]` A host MUST reject every other stream. A host without a deployment MUST reject every stream except an `append` of a deployment that satisfies `r[deployment.authorized]`. It obtains the blob from the members that the deployment names.

### Persistence and backup

Directories that a module lists in `locket.state` persist; the root file system is otherwise empty at boot. An hourly timer runs rustic over them. rustic starts an adapter that maps restic's REST protocol to the functions of the log, under `host/<name>/backup/`.

> `r[backup.restore]` A host whose disk has no mark of a completed restore MUST restore its persistent directories and set the mark before it starts a service that uses them.

## Security considerations

**Two authorization models.** Within a host, an app is limited by *capabilities*: it reaches only the interfaces that its world imports. Between hosts, access is decided by *identity*: the endpoint ID of the peer or the signer of the event. The runtime of the writing host enforces `r[app.prefix]`; the log does not.

**A compromised deploying host** controls the locket. A host that has not yet seen the `members` that remove it still accepts its deployments. If it also manages accounts, it holds their tokens and the keys of the servers that it creates. Recovery requires the root key: remove the host from `members`, replace the tokens, and give the affected servers new names, because a host key follows from its name.

**A compromised log host** can read all events, withhold them, and delete the storage, whose provider retains deleted objects for a limited time. It cannot sign a deployment or an event of another host, provided that its `deploy` is false and that it is not the builder.

**The builder** is trusted by every host, because hosts do not verify that a store path is the result of its derivation.

**The storage credential** is a secret of the log host. If it is the account's own key, a compromised log host also controls the other resources of that account.

## Drawbacks

- If the log's storage is lost, the state of all apps and all backups are lost.
- An in-place switch does not test the next boot. A system that runs but cannot boot is confirmed and fails at the next reboot. The user then selects an older generation in the boot menu, stops the confirmation service within 600 s, and deploys a repair.
- The host that manages accounts is a single point of failure for them. If it is offline or rolled back, no DNS record changes. If it is a guest of a laptop, this includes the time that the laptop sleeps.
- Every backup passes through the log host. rustic uploads about 1 MiB for each changed page of a database file.
- `locket diff` compares with the last reported state, which can be 15 min old.
- A host reboots out of a system that the user activated by hand with `nixos-rebuild test`.
- Two users who deploy while the log is unavailable can both create version 9. Each host keeps the one that it received first until version 10.
- Apps cannot call each other. An app that is offline for more than 30 days can miss superseded events.
- Events are processed exactly once. An external effect, such as an email, can occur twice.
- A host that hangs during boot without a kernel panic requires manual intervention.

## Rationale and alternatives

Each decision removes a mechanism instead of simplifying it.

| Decision | Mechanism that becomes unnecessary |
|---|---|
| Deployments are signed and versioned | a trusted distribution path; a procedure for a lost log host |
| A deployment references the configuration | uploading 57 MB of derivations; redeploying when the builder was offline |
| The resource manifest is part of a system | reading manifests of other releases; provider versions; ordering of systems and resources |
| Deletions are listed in the deployment | ownership labels, a state file, adoption rules, a separate deletion protection |
| Rollback is a reboot into the boot default | a rollback program and its state |
| Apps consume events | routing of calls between hosts, a codec for WIT values, per-interface access lists |
| Secrets are part of the system | a component that distributes secrets |
| systemd runs apps | a supervisor |

**Why is a system not a resource?** It is never created or deleted, and its update can span a reboot. The reconciliation loop would need an exception for each of these properties.

**Why not ownership labels?** GitHub repositories, zone settings and organization settings have no field for one. A confirmed list of deletions works for every kind and needs no state. It requires that a namespace belongs entirely to one locket: `locket diff` lists every undeclared object until it is declared or deleted.

**Why not OpenTofu?** Its providers are native programs that hold the credentials and have unrestricted network access, which excludes capabilities. They also require a state file.

**Why confirm by a relay and not by another host?** In a locket of a laptop, its guest and one server, the server has no peer while the laptop sleeps, and would roll back a working system. A relay connection shows that `locketd` runs and has outbound connectivity, which `locket run` needs. A locket of one host needs no exception. In a test, an ICMP reply confirmed a system in emergency mode, so `locketd` itself has to establish the connection.

**Why not plain NixOS switching?** `nixos-rebuild switch` leaves a disconnected server unreachable until someone uses its console. This occurred on 2026-12-10.

**Why switch in place?** A reboot for every deployment would also test the next boot, at the cost of every session and of a minute of downtime. This RFC accepts the second drawback instead.

**Why does a failed service not cause a rollback?** The host remains reachable, so the user can deploy a repair. The failure is reported.

**Why one log host?** Three replicated designs were tried in December 2026 and removed. A laptop, its guest and one server do not form a majority that is always online. With a bucket, the durability is that of the object store.

**Measurements** of 2026-12-26, in prototypes:

| Claim | Result |
|---|---|
| Confirmed commit | 66 lines of Nix. In QEMU, the previous system returned without a network, after a kernel panic and after a failing initrd. After 25 power cuts the host ran the system that the profile named. The confirmation was a stand-in, not `locketd`; the confirm timeout was 180 s. |
| rustic adapter | 99 lines of Rust, against a stand-in for the log. Backup, check, restore and prune succeeded. |
| Evaluation of the archived configuration | The same store path for two hosts, in 3 s to 5 s each. The archive has 79 KB. An empty store takes 21 s after downloading up to 623 MB of flake inputs. |
| `append` | 55 ms median, 81 ms at the 99th percentile, with an in-memory object store and 30 ms to 80 ms of added latency |
| `handle` with an atomic position | 300,000 events and 126,800 terminations, in native code and in memory: none lost, none processed twice |

## Prior art

- **[Terraform](https://developer.hashicorp.com/terraform/docs/glossary)**: resources, providers and plans. Locket has no state file and lists deletions explicitly.
- **[Kubernetes](https://kubernetes.io/docs/concepts/architecture/controller/)**: desired and current state, reconciliation.
- **[deploy-rs](https://github.com/serokell/deploy-rs)**: rollback of an unconfirmed switch. It requires the deploying machine to remain connected.
- **[comin](https://github.com/nlewo/comin)**: hosts pull their configuration, from Git instead of a log.
- **[NATS JetStream](https://docs.nats.io/nats-concepts/jetstream) and [etcd](https://etcd.io/docs/v3.6/learning/data_model/)**: conditional appends, current values by key, objects beside a log.
- **[sops-nix](https://github.com/Mic92/sops-nix)**: encrypted secrets in a NixOS configuration.

## Unresolved questions

To be resolved during implementation:

1. How a first host and a new instance obtain the image and the *credential*: the host key, the locket's public key and the newest deployment. Instance metadata needs no custom image, but every local process can read it unless a firewall rule restricts it to root.
2. Whether a locket's own relay remains part of Locket or becomes an ordinary NixOS module.
3. Whether event values have a published schema that `locket deploy` checks.

## Future possibilities

A read replica of the log, and apps and providers that third parties distribute as flakes.
