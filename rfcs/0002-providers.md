- Feature Name: `providers`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0002: Providers

## Summary

A provider makes the resources of a vendor the declared ones: zones at Cloudflare, organizations and repositories at GitHub, machines and buckets at Google Cloud. It is a component with the interface of an app, and a function from the declared state and the answers of the vendor to the next request. `locket deploy` runs it in its own process and sends its requests. `locket diff` runs it in the same way and prints the requests that change something. The present resources are read each time, and nothing about them is stored. Every provider is optional: a host can be any machine, the storage any URL, and the records can be entered by hand.

## Motivation

A locket needs a machine that is always online, a storage, and DNS records. Its owner also has settings at vendors that belong to no host, such as those of a zone or of a repository. Locket 5 made both with 3,339 lines of program for two vendors, as components with a state of their own. A setting that is changed by hand should be found by comparison with the configuration, and not by memory.

## Guide-level explanation

What is declared at a vendor is an attribute set in `accounts/<vendor>/default.nix`, or in `accounts/<vendor>.nix`:

```nix
# accounts/google-cloud/default.nix
{
  project = "example";
  zone = "australia-southeast1-b";
  image = "projects/example/global/images/locket-0-7-0";
  machines.server = {
    type = "c4a-standard-1";
    disk = 20;
    snapshots = 7;
  };
}
```

```nix
# accounts/cloudflare/default.nix
{ zones."example.org".settings.min_tls_version = "1.2"; }
# accounts/github/default.nix
{ repositories."alice/notes".description = "Notes"; }
```

```text
$ locket diff
+ schedule/server  snapshotSchedulePolicy {"retentionPolicy":{"maxRetentionDays":7}, …}
+ address/server
+ machine/server  machineType "zones/australia-southeast1-b/machineTypes/c4a-standard-1", …
~ zone/example.org  min_tls_version "1.0" -> "1.2"
~ record/example.org A 203.0.113.1  content "203.0.113.1" -> "203.0.113.7"
~ repository/alice/notes  description "Note" -> "Notes"
! repository/alice/old  is not declared
```

A line names the kind and the name of a resource. `+` makes it with the fields that follow, `-` deletes it, and `~` changes the settings that follow, each with its present and its declared value. `!` names what exists and is not declared, and remains. To delete it:

```console
$ locket deploy --delete repository/alice/old
```

What exists at a vendor is declared in the same way: the user declares the zone, the organization or the project, and adds to the configuration what `locket diff` prints until it prints `no changes`.

The names and values of settings are those of the API of the vendor. One that is not declared is neither compared nor changed. A wrong name or type in the rest of the configuration is an error with its path:

```text
error: the provider `google-cloud`: machines.server.snapshot: unknown field `snapshot`, expected one of `name`, `type`, `disk`, `snapshots`, `allowed`
```

The token of a vendor is `accounts/<vendor>/token.secret`, which `locket secret seal` writes. The tokens have these rights:

- That of Cloudflare can read zones and edit their DNS, and edit what else is declared: settings, bot management, and each phase of rules. It can read each phase that a zone has.
- That of GitHub can administer the organizations and repositories, and delete a repository if `--delete` names one.
- That of Google Cloud is the key of a service account with the role Owner of the project, in which the APIs of Compute Engine and IAM are enabled.

> `r[provider.token]` A token of a vendor for which nothing is declared MUST be an error, and so MUST a vendor for which Locket has no provider.

Without `accounts/google-cloud`, a host is any installed NixOS that has received its credential, and `log.storage` is any URL. Without a provider that makes records, `locket deploy` and `locket diff` print the records with the addresses that are known, and the user enters them where the domain is managed.

### Sources without GitHub

The source of an app is any flake, and a host can serve it. `locket` gives Git and Nix the connection of `locket run`, so a directory of repositories on a host is a Git server without an open port:

```nix
inputs.blog.url = "git+ssh://alice@server/srv/git/blog.git";
```

`git` itself uses the same connection if `GIT_SSH_COMMAND` is `locket run`, which has the form of the program that Git calls to reach a server:

```sh
export GIT_SSH_COMMAND="locket run"
locket run alice@server git init --bare /srv/git/blog.git
git push alice@server:/srv/git/blog.git main
```

### Hosts of another platform

`locket deploy` builds a system on a machine of its platform: on the machine of the user, or else on a host. From a Mac, `server` builds its own system and that of every other host with its platform, and `locket deploy` stores them in the log as it stores what it has built itself. Nothing is configured for this. If no host with the platform is connected, `locket deploy` publishes nothing:

```text
error: `workstation` has the platform `x86_64-linux`, and no host with this platform is connected: deploy from a machine that has it
```

## Reference-level explanation

### Connections

`locket deploy`, `diff`, `log`, `update` and `key` start Nix with `NIX_SSHOPTS` and `GIT_SSH_COMMAND`, which name a configuration of `ssh` in a temporary directory. `locket run` starts `ssh` with the same one:

- A destination whose name contains no dot is a host of the locket. `ssh` reaches it by `locket run`, whose connection has authenticated the host. The key of the session is that of the locket, which `ssh` uses by an agent in the process of `locket`.
- For every other destination, `ssh` reads the configuration of the user and that of the machine, as it does without `locket`.

> `r[ssh.scope]` `locket` MUST NOT offer the key of the locket to a destination that is not a host.

### Builds

A host whose system is deployed is not built. Of the others, those with the platform of the user's machine are built there. For every other platform, `locket deploy` chooses one host that has it and is connected, or that is new, since the log does not say whether a new host is connected. A new host is chosen only if there is no other, then the log host only if there is no other, and then the first one by name.

`locket` evaluates the systems, and builds each with `nix build` in the store of its host, `ssh-ng://root@<host>`. This copies the derivations to the host, which builds them. The results remain in the store of the host. An `ssh` session keeps links to them in its `/nix/var/nix/gcroots`, so that the garbage collector of the host does not delete them, until the log has everything or `locket` ends. `locket deploy` reads their closures and archives from it, and streams each archive that the log does not have into the log. They are not in the store of the user's machine, so its Nix need not trust the user. `locket diff` also asks the host for the kernel and the other parts that only a boot replaces.

> `r[deploy.platform]` `locket deploy` MUST build a system on a machine of its platform.

### The interface

A provider exports the world `provider` of [`wit/provider.wit`](../wit/provider.wit), and imports an `account` ([RFC 0001](0001-core.md)) for each origin of its vendor. It handles two events:

- `declared/<provider>` contains the declared resources as JSON, the names in `--delete`, the hosts that the log knows, and the DNS records of the apps and modules. Each of the last two is absent until it is known.
- `answer/<provider>/<account>/<number>` is the answer to a request.

It publishes `provided/<provider>`: the lines so far, whether no request is without an answer, and an error.

The crate `locket-provider` implements this once. A vendor is a function:

```rust
fn provide(declared: &Declared, vendor: &mut Vendor) -> Result<(), Stop>
```

`Vendor` contains all answers, in the order of the requests. After each answer, the function runs again from the beginning, and the first request without an answer ends it and is sent. The function therefore reads like a program that waits for each answer, and has no state. It is deterministic, so it makes the same requests in each run. If it needs the hosts or the records before they are known, it waits, and continues when `declared/<provider>` is published again. `Vendor` also has what all vendors share: the pages of a list, the comparison of the declared fields with the present ones, and the deletion of what is not declared.

The type `Declared` is the schema of `resources`. The options in Nix are JSON without a type, and `locket diff` prints the error for a wrong field. The fields that Locket names, such as `machines`, are those of the type, and the settings of the vendor are JSON in it.

> `r[provider.schema]` In `resources`, a field that the type does not have, and a value of another type, MUST be an error with the path of the field.

> `r[provider.repeat]` A provider MUST make no change if the resources are the declared ones. It MUST NOT compare or change a field that is not declared.
>
> `r[provider.complete]` A provider MUST NOT change anything after a list that is not complete, or an answer that is no list.

A default is only in the request that makes a resource: a new repository is private, and a new machine has every port open and no snapshots. One field is an exception. Google Cloud can delete the disk of a machine with it, and the user deletes a machine to change its type. Locket therefore always sets `autoDelete` of the disk with the name of a declared machine to false.

A list is not complete if Google Cloud names an unreachable place or warns of missing results. Two answers of Google Cloud look like this and are complete: the warning `NO_RESULTS_ON_PAGE` for a place without resources, and a list without the field `items`, which has none.

### Another vendor

`flake.nix` names the origins of another vendor, which Locket knows for its three:

```nix
providers.example.accounts.api = "https://api.example.com";
```

`accounts/example/default.nix` is its `resources`. Its component is `packages.<platform>.default` of the flake input with its name. `makes` says when it runs: `machines`, `records`, or `others`, which is the default.

### Execution

`locket deploy` and `locket diff` run each provider with the runtime of the apps, on a log in memory. The token is decrypted by the key of the locket, and the runtime adds it to a request after the component has returned it. Neither a component nor a host has a token.

The text `locket:credential/<host>` in the body of a request is replaced by the credential of the host when the request is sent. This applies only to a provider that makes machines. An error in the answer to such a request is printed without its text, since a vendor can quote the request. The provider for Google Cloud writes the text to the metadata of a machine, and it asks for the machines without their metadata.

> `r[provider.secret]` A token and the credential of a host MUST NOT be in the memory of a component, in an event, or in a message of `locket`.

`locket diff` sends the requests with the method `GET`. It answers every other request itself, with the status 200 and the body of the request, so the provider continues as if the change had been made. The lines are therefore those that `locket deploy` prints. A request that depends on a value that only the vendor chooses, such as an address, contains null in `locket diff`. Since nothing changes, it runs the providers of records while the systems are built, and the others while the configuration is evaluated, and prints the lines of each when it has ended. `locket deploy` runs each provider twice: first like `locket diff`, which prints the lines, and then with all requests.

> `r[provider.diff]` `locket diff` MUST NOT change a resource, and MUST print each field that `locket deploy` then changes, also one that Locket sets by itself.

A provider makes one request at a time, in the order in which the resources depend on each other, as GitHub [advises](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api). It asks for a single resource only if the list lacks something that is declared or needed. A change at Compute Engine returns an operation, for whose end the provider waits.

The runtime repeats a request after an error of the network, a status 5xx, 408, 425 or 429, and a status 403 with `Retry-After`, which GitHub returns for its [secondary limit](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api). It waits for 1 second, and then for twice as long each time, up to 100 seconds. `locket` prints each repetition, and ends after 5 minutes without progress. Every other status is an error. It ends the provider, and what has been changed remains. The next deployment reads the present resources and makes the rest. If the answer to a change was lost, the repeated request can fail since the resource exists, and the next deployment succeeds.

> `r[provider.unreachable]` A provider whose vendor has not answered any request MUST end with an error after 90 seconds. A limit of the rate is no answer.

### Order

`locket deploy` first checks the configuration: the commit, the evaluation, the links of the apps and the secrets. Then it runs the providers of machines, builds the systems, which a new machine can do, and stores them. If the log does not answer, its host can lack its machine, without which there is no deployed commit to compare. In this case the providers first make only this machine and what it needs, and `locket deploy` says so.

> `r[provider.first]` `locket deploy` MUST NOT change a resource before the checks that can refuse the deployment, except that it makes the missing machine of the log host. Before the first change of a provider it MUST run it as `locket diff` does, so an error that the provider finds itself leaves the resources as they are.

It runs the providers of records before it publishes the configuration: a public host orders the certificate of a new name as soon as it has the configuration, and a certificate authority limits the orders that fail because the name does not resolve. The others run after the hosts have switched, so an outage of GitHub does not prevent a deployment.

The records contain the addresses of all public hosts, `address/<host>` in the log. A host that has only an IPv6 address can't be public if a provider makes the records.

- **The first deployment.** A host publishes its address also while there is no configuration. The log host is connected before `locket deploy` can use the log, so its address is known.
- **A new public host later.** The log accepts it only when the configuration contains it, so its address is not known. The records remain as they are, the configuration is published, and `locket deploy` makes the records after the hosts have switched. If the IPv4 address is still missing, for example since the host is offline, `locket deploy` names the host and fails, and the next deployment makes the records. `locket diff` prints the records that are known, runs the other providers, and then fails with the name of the host. In this case a name that is new in the same deployment has no record yet when its certificate is ordered. To avoid the limit of the authority, the user deploys the host first and the name second.

> `r[provider.address]` The records MUST NOT be changed while the IPv4 address of a public host is unknown.
>
> `r[provider.failed]` `locket deploy` MUST NOT publish a configuration if the machines could not be made, and MUST fail if another provider could not make its resources.

### Deleting

A provider reads everything that it can manage in a declared zone, organization or project, and of each user who owns a declared repository. What is not declared there is deleted, except what holds data or can be in use by something that Locket does not know:

| Vendor | Remains | Is deleted |
|---|---|---|
| Cloudflare | `zone`; each `record` and the `rules` of a zone without the mark of Locket | `record`, `rules` |
| GitHub | `repository` | `member` |
| Google Cloud | everything | the `firewall` of a machine with `allowed = [ ]`, and the `schedule` of one with `snapshots = 0` |

> `r[provider.deleted]` A resource that remains MUST NOT be deleted unless `--delete` contains its name. `locket diff` and `locket deploy` MUST name it.

`--delete` takes the text after `! `, and can be repeated. If a name in it was not deleted, `locket deploy` fails. A machine is deleted without its disk.

> `r[provider.data]` Locket MUST NOT replace or restart a machine, and MUST NOT replace a disk or make it smaller.

### Cloudflare

A zone has `settings`, `bots`, which are the fields of [Bot Management](https://developers.cloudflare.com/api/resources/bot_management/), `records` and `rules`. Locket does not create a zone, since the nameservers that Cloudflare chooses have to be entered at the registrar. The error names the domain.

> `r[provider.names]` A declared zone MUST contain the records of the apps, the modules and `records`, and no other once it has the mark. A zone that is not declared MUST NOT be changed.

The mark is a record, as [external-dns](https://kubernetes-sigs.github.io/external-dns/latest/docs/registry/txt/) uses one: `_locket.<zone>`, of the type TXT, says that Locket deletes what is not declared. Locket adds it when the zone has only declared records and rules. Until then, those that are not declared remain. If the user deletes the mark, the zone is as it was before. Records that another product of Cloudflare manages always remain, and are not printed. One of them can be declared.

A record is declared with its whole name in ASCII, and one that is not in its zone is an error. Records are compared by their names, their types and their values, without the case of a name and its final dot. The value of a TXT record is the text of all its parts. Some types [exclude](https://developers.cloudflare.com/api/resources/dns/subresources/records/methods/create/) others with the same name: a CNAME excludes an A, an AAAA and another CNAME, and an NS below the name of the zone excludes every other type except DS. The records with one name and type are declared as a whole, so one that remains, such as a TXT record that verifies the domain, also excludes a new one.

> `r[provider.conflict]` If a record that remains excludes a declared one, the provider MUST change nothing in the zone, and MUST return an error with both names.
>
> `r[provider.atomic]` The records of a zone MUST change in one transaction.

The transaction is a [batch](https://developers.cloudflare.com/dns/manage-dns-records/how-to/batch-record-changes/): if Cloudflare refuses one change, it makes none. The rules of a phase are declared as a whole, and a rule that has the expression of a present one keeps its fields that are not declared, such as `enabled`, at every depth. A new value changes the present record with the name and type, which keeps the fields that are not declared, such as `proxied`. A batch has at most 200 changes in a zone with the plan Free, and 3,500 in others. Cloudflare refuses a larger one.

The records of modules are those in `services.locket.records`, with the fields of Cloudflare's API. A record without a type has the addresses of the public hosts:

```nix
services.locket.records = [
  { name = "mail.example.org"; }
  { name = "example.org"; type = "MX"; content = "mail.example.org"; priority = 10; }
];
```

A record belongs to the declared zone with the longest name that contains it. A record in no declared zone is an error.

### GitHub

An organization has `settings` and `members`. A user who is invited counts as a member. An organization cannot be created by the API, so the error for a missing one names it. A repository belongs to a declared organization or to the user of the token. An archived repository is read-only, so a change of another setting is an error, unless `archived = false` is declared. GitHub does not distinguish the case of names, and neither does Locket. The old name of a renamed repository leads to the new one until another repository takes it.

> `r[provider.renamed]` If a declared name leads to a repository with another name, the provider MUST return an error with this name, and MUST NOT make a repository.

When the last repository of a user is no longer declared, the repositories of this user are no longer read.

### Google Cloud

The provider makes the bucket of `log.storage`, those in `buckets` with the fields of the API, and for each of `machines` an address, a firewall rule, a machine, and a schedule of snapshots if `snapshots` is not 0. If there is a machine, it also makes the service account `locket` and the access of this account to the bucket, which remain without a machine. The access is added to the policy of the bucket, whose other members remain. The machines use the bucket without a key, and their access is limited to Cloud Storage. By default, the firewall rule permits every port, since the firewall of the host decides, as on every other machine. A rule in `allowed` that contains UDP port 3341 lets the first connection reach the host directly (RFC 0003), and without it a relay is used. A rule for all machines, such as those that a new project has, is not declared, so `locket diff` names it. `allowed = [ ]` declares that there is no rule with the name of the machine, so one that exists is deleted. The same is true of `snapshots = 0` and the schedule.

The resources of a machine have its `name`, which is by default that of the host. A machine that has been made with another name is declared with it. Another disk that is attached to a machine is not declared, so it remains as it is.

The disk of a machine remains when the machine is deleted. It becomes larger when `disk` does. A new machine starts from the disk with its name if there is one, and otherwise from a new disk with `image`, which is the image of every host of its platform ([RFC 0004](0004-state.md)). The host imports `nixosModules.disk`, which describes the disk of the image. A machine with another disk declares its file systems.

> `r[provider.identity]` Locket MUST NOT make a machine for a host that has or can have one elsewhere.

A second machine would have the key of the host, and that of the log host would also open the log, which takes it from the first. Whether a host answers at the moment decides nothing. Locket makes a machine for a host if the project contains no machine and no disk with the name of the machine in another zone, and one of these holds:

1. The storage of the log contains no object. The log has then never been opened, so no host has joined the locket.
2. The project contains an address with the name of the machine that no machine uses. Locket has made the machine before, and the user has deleted it, or the previous deployment was interrupted. An address that is not declared remains, and `locket diff` says that Locket makes a machine again for its name.
3. The host is not the log host, and the log contains neither `connected/<host>` nor `switched/<host>`.

In every other case `locket deploy` ends with an error, and has made no machine for the host. For the second condition, a user who moves a host from Google Cloud to another place also removes it from `machines` and deletes its address by name. If the address remains and the machine is declared again later, Locket makes a second machine with the key of the host. For the first one, the log of a host in `machines` has to be in a bucket, since a log in a directory cannot be seen from outside.

| Situation | Result |
|---|---|
| A server exists elsewhere, or its machine has another `name` than the declared one | An error, also while it is down. |
| `zone`, or the type of a machine, is changed | An error that names what is present. The user changes the type in Google Cloud. If the address of the machine has its name, the user can also delete the machine, and the next deployment makes it as declared. With an address of another name, it is not made again. A disk stays in its zone. |
| `project` is changed | An error: the new project has no address with the name of the machine, or its account cannot read the bucket. |
| The log host is down, and another host is new in `machines` | `locket deploy` waits for the log. |
| `log.storage` is changed | A second, empty bucket. No host uses it until its credential is replaced (RFC 0001, "Hosts"). |
| A machine is no longer declared | It remains until `--delete` names it. |

One case remains. An empty storage is that of a new locket. If a server runs elsewhere, and the same change of the configuration names an empty storage and declares the server in `machines`, Locket makes a machine for it. So it does if the server was prepared by hand and has not started Locket yet. A server that exists is therefore not declared in `machines`.

### The credential of a machine

The metadata of an instance contains the credential of the host, and the image writes it to the partition `esp` at its first start. A host that has a credential there does not read it from the metadata. Every process of a machine can read the metadata, and with it also obtain a token for the bucket. The image and the systems of the hosts at Google Cloud therefore contain these rules of nftables from the first start:

```text
ip daddr 169.254.169.254 tcp dport 80 meta skuid != 0 reject
ip6 daddr fd20:ce::254 tcp dport 80 meta skuid != 0 reject
```

Port 53 of the first address, the DNS of the machine, remains open. The credential stays in the metadata: root of the host has it already, and so has everybody who can read the disk.

> `r[provider.metadata]` On a machine of a cloud, only root MUST be able to connect to the metadata server by HTTP. A guest of the machine ([RFC 0004](0004-state.md)) MUST NOT reach a link-local address, nor the other address of the metadata server.

### The edge

The records of the addresses of apps and services are `proxied`. A name that a module states as a record is not, since the proxy passes on only HTTP, and neither is the address of a service with its own certificate, since the proxy ends TLS. A visitor connects to Cloudflare, which connects to the public host, checks its certificate, and passes the request on. The host does the same with and without the edge ([RFC 0003](0003-addresses.md)): it obtains its certificates with the challenge `http-01`, which passes through the proxy, and an app receives nothing that identifies a visitor.

The defaults of a zone are right, except these. [`example/`](../example/accounts/cloudflare/default.nix) declares them: `ssl` in `settings`, and the others in one configuration rule and one cache rule. Locket sets none of them by itself.

| Setting | Default | Recommended | Reason |
|---|---|---|---|
| `ssl` | chosen by a scan | `strict` | Without it, Cloudflare may accept any certificate of the host. |
| `email_obfuscation` | on | off | It inserts a script into pages. |
| `disable_rum` | false | true | Web Analytics inserts a script into the pages of free zones. |
| `edge_ttl` | by file extension | `bypass_by_default` | The cache keeps what the app allows with `Cache-Control`, also HTML, and nothing else. |
| `browser_ttl` | 4 hours | `respect_origin` | The default replaces a shorter `Cache-Control` of the app. |

No program of Cloudflare runs on a host.

## Security considerations

The credentials of the vendors are encrypted in the configuration, and on no host. The key of Google Cloud can do everything in the project, so the project contains nothing but the locket. The token of GitHub can change the repositories from which the user deploys. The component of a provider from another flake decides which requests are sent with its token, and to the origins in `accounts` only. Cloudflare reads and can change the traffic of the apps behind its proxy. The MX record of a mail server on a public host contains the address of the host, so the edge does not hide it. A member of the project who can read the metadata of an instance has the credential of the host.

## Drawbacks

- An address that changes, such as that of a host at home, reaches the DNS with the next deployment.
- The image has to be in Google Cloud before the first machine.
- A system of another platform is built on one host, whose processors are not taken into account.
- If the publication fails after the records were made, they are those of a configuration that is not deployed, until the next deployment.
- The records of a zone remain when the zone is no longer declared.
- A change that is made by hand remains until the next deployment. One of a field that is not declared remains after it.
- A provider runs again from the beginning after each answer, so its work grows with the square of the number of requests. It has about ten for a project, and as many for each zone.
- The order of the items in a list is not compared, so a change of only the order of the rules in a zone is not found.

## Rationale and alternatives

**Why run the function again after each answer?** The alternatives are a component that keeps a request open, or one that publishes its progress as a state. The first cannot be repeated by the runtime, and the second needs a type for each step. Here the answers are the state, as the events are that of an app.

**Why does `locket diff` answer the requests that write?** With a plan as a separate step, a provider has two functions that have to agree. Here one function prints and makes the changes.

**Why is a provider not an app on a host?** A host would have the tokens of all vendors, and the machine of the log cannot be made by a host that needs it. In exchange, a change by hand would be found at once, and a record would follow an address without a deployment.

**Why a store, and not Nix's setting `builders`?** The daemon of Nix opens the connection to a builder, as root and with the `ssh` of root, and takes the setting only from a [trusted user](https://nix.dev/manual/nix/latest/command-ref/conf-file#conf-trusted-users). Both would have to be configured on each machine from which the user deploys. The process of the user opens a store.

**Why the names and values of the vendors?** A type for each setting would have to follow every release of an API. The vendor checks the values.

**Why not the client libraries of the vendors?** They need their own access to the network, and have a type for each resource, so that nothing is written once for all. The token of Google Cloud is signed by `object_store`, which the log already uses.

**Why not OpenTofu?** It has providers for all vendors and the preview, and a state file that has to be stored, locked and kept secret.

**Why not rely on the edge?** A certificate of Cloudflare's own authority would save the ACME client. A mail server on the host still needs a public certificate, and without an account at Cloudflare a locket would have no public site.

**Why no DNS server of our own?** It was tried: 233 lines answer from a map, with DNSSEC, and unbound and BIND accept the answers. It needs a registrar that delegates to other servers, which that of Cloudflare does not ([agreement](https://www.cloudflare.com/domain-registration-agreement/), 6.1).

## Prior art

- [Terraform](https://developer.hashicorp.com/terraform/language/providers): a plan before the changes.
- [ExternalDNS](https://github.com/kubernetes-sigs/external-dns): records that follow the services of a cluster.

## Unresolved questions

1. Whether the vendors behave as the stand-in does. Nothing has run against an account.
2. How the image of a release gets into Google Cloud. `nix build .#packages.aarch64-linux.image` builds it, and Google Cloud imports an archive of `disk.raw`, which `tar --format=oldgnu -Sczf locket.tar.gz disk.raw` makes.
