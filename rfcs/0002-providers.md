- Feature Name: `providers`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0002: Providers

## Summary

`locket deploy` makes the machines and the storage of the log in a project of Google Cloud, and the DNS records at Cloudflare, by plain HTTP from the machine from which the user deploys. It reads the present resources each time and stores nothing about them. Both providers are optional: a host can be any machine, the storage any URL, and the records can be entered by hand. Cloudflare is also the edge: its proxy stands before the public hosts, and Locket works in the same way without it.

## Motivation

A locket needs a machine that is always online, a storage, and DNS records. Locket 5 made them with 3,339 lines of program for two vendors, as components with a state of their own. A machine and a bucket are made once in years, and the records follow from the configuration.

## Guide-level explanation

```nix
google-cloud = {
  project = "example";
  zone = "australia-southeast1-b";
  image = "projects/example/global/images/locket-0-7-0";
  machines.server = "c4a-standard-1";
};
```

```text
$ locket diff
+ addresses server
+ instances server
- example.org A 203.0.113.1
+ example.org A 203.0.113.7
```

`google-cloud.secret` beside `flake.nix` contains the key of a service account with the role Owner of the project, in which the APIs of Compute Engine and IAM are enabled. `cloudflare.secret` contains a token that can read zones and edit their DNS, configuration rules and cache rules. `locket secret seal` writes both.

Without `google-cloud`, a host is any installed NixOS that has received its credential, and `log.storage` is any URL. Without `cloudflare.secret`, `locket deploy` and `locket diff` print the records with the addresses that are known, and the user enters them where the domain is managed.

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

The systems are built by `nix build --eval-store auto` with `NIX_REMOTE=ssh-ng://root@<host>`: the Nix of the user evaluates and copies the derivations to the host, whose daemon builds them. The results remain in the store of the host. `locket deploy` reads their closures and archives from it, and streams each archive that the log does not have into the log. They are not in the store of the user's machine, so its Nix need not trust the user, and `locket diff` can't compare their kernels: it leaves out the step `reboot` for them.

> `r[deploy.platform]` `locket deploy` MUST build a system on a machine of its platform.

### Order

`locket deploy` makes the storage and the machines first, and then waits for the log, as it always does. It makes the records before it publishes the configuration: a public host orders the certificate of a new name as soon as it has the configuration, and a certificate authority limits the orders that fail because the name does not resolve.

The records contain the addresses of all public hosts, `address/<host>` in the log:

- **The first deployment.** A host publishes its address also while there is no configuration. The log host is connected before `locket deploy` can use the log, so its address is known.
- **A new public host later.** The log accepts it only when the configuration contains it, so its address is not known. The records remain as they are, the configuration is published, and `locket deploy` makes the records after the hosts have switched. If the address is still missing, for example since the host is offline, `locket deploy` names the host and fails, and the next deployment makes the records. In this case a name that is new in the same deployment has no record yet when its certificate is ordered. To avoid the limit of the authority, the user deploys the host first and the name second.

`locket diff` prints the same changes and makes none. An interrupted deployment is repeated.

> `r[provider.diff]` `locket diff` MUST NOT change a resource.
>
> `r[provider.repeat]` A provider MUST make no change if the resources are the desired ones.
>
> `r[provider.address]` The records MUST NOT be changed while the address of a public host is unknown.
>
> `r[provider.failed]` `locket deploy` MUST NOT publish a configuration if the machines could not be made, and MUST fail if the records could not be made.

### Google Cloud

Locket makes six kinds of resources: the service account `locket`, the bucket of `log.storage`, the access of this account to the bucket, a firewall rule, and for each of `machines` an address and an instance. The access is added to the policy of the bucket, whose other members remain. The instances use the bucket without a key, and their access is limited to Cloud Storage. The firewall rule permits every port, since the firewall of the host decides, as on every other machine.

> `r[provider.data]` Locket MUST NOT delete, replace or restart a machine, and MUST NOT delete a bucket or a disk.
>
> `r[provider.identity]` Locket MUST NOT make a machine for a host that has or can have one elsewhere.

A second machine would have the key of the host, and that of the log host would also open the log, which takes it from the first. Whether a host answers at the moment decides nothing. Locket makes a machine for a host if the project contains no instance with its name in any zone, and one of these holds:

1. The storage of the log contains no object. The log has then never been opened, so no host has joined the locket.
2. The project contains an address with the name of the host that no instance uses. Locket has made the machine before, and the user has deleted it, or the previous deployment was interrupted.
3. The host is not the log host, and the log contains neither `connected/<host>` nor `switched/<host>`.

In every other case `locket deploy` ends with an error, and has made no machine for the host. For the second condition, a user who moves a host from Google Cloud to another place also removes it from `machines`. For the first one, the log of a host in `machines` has to be in a bucket, since a log in a directory cannot be seen from outside.

| Situation | Result |
|---|---|
| A server exists elsewhere, or its instance has another name, and somebody declares it in `machines` | An error, also while it is down. |
| `zone`, or the type of a machine, is changed | An error that names the present machine. The user changes it in Google Cloud, or deletes it, and the next deployment makes it as declared. |
| `project` is changed | An error: the new project has no address with the name of the host, or its account cannot read the bucket. |
| The log host is down, and another host is new in `machines` | `locket deploy` waits for the log. |
| `log.storage` is changed | A second, empty bucket. No host uses it until its credential is replaced (RFC 0001, "Hosts"). |
| A machine is no longer declared | It remains, with deletion protection, until the user deletes it. |

One case remains. An empty storage is that of a new locket. If a server runs elsewhere, and the same change of the configuration names an empty storage and declares the server in `machines`, Locket makes a machine for it. So it does if the server was prepared by hand and has not started Locket yet. A server that exists is therefore not declared in `machines`.

### The credential of a machine

The metadata of an instance contains the credential of the host, and the image writes it to the boot partition at its first start. Every process of a machine can read the metadata, and with it also obtain a token for the bucket. The image and the systems of the hosts at Google Cloud therefore contain this rule of nftables from the first start:

```text
ip daddr 169.254.169.254 tcp dport 80 meta skuid != 0 reject
```

Port 53 of the same address, the DNS of the machine, remains open. The credential stays in the metadata: root of the host has it already, and so has everybody who can read the disk.

> `r[provider.metadata]` On a machine of a cloud, only root MUST be able to connect to the metadata server by HTTP.

### Records

A module states the records of its services in `services.locket.records`, with the fields of Cloudflare's API. A record without a type has the addresses of the public hosts:

```nix
services.locket.records = [
  { name = "mail.example.org"; }
  { name = "example.org"; type = "MX"; content = "mail.example.org"; priority = 10; }
];
```

> `r[provider.names]` A zone that contains a record of the locket MUST contain the records of the apps and the modules, and no other. A zone without one MUST NOT be changed.

In such a zone, the phases of the configuration rules and of the cache rules contain the rule below, and no other.

### The edge

The records of the addresses of apps and services are `proxied`. A name that a module states as a record is not, since the proxy passes on only HTTP. A visitor connects to Cloudflare, which connects to the public host, checks its certificate, and passes the request on. The host does the same with and without the edge ([RFC 0003](0003-addresses.md)): it obtains its certificates with the challenge `http-01`, which passes through the proxy, and an app receives nothing that identifies a visitor.

The defaults of a zone are right, except these, which one configuration rule and one cache rule set:

| Setting | Default | Value | Reason |
|---|---|---|---|
| `ssl` | chosen by a scan | `strict` | Without it, Cloudflare may accept any certificate of the host. |
| `email_obfuscation` | on | off | It inserts a script into pages. |
| `disable_rum` | false | true | Web Analytics inserts a script into the pages of free zones. |
| `edge_ttl` | by file extension | `bypass_by_default` | The cache keeps what the app allows with `Cache-Control`, also HTML, and nothing else. |
| `browser_ttl` | 4 hours | `respect_origin` | The default replaces a shorter `Cache-Control` of the app. |

No program of Cloudflare runs on a host.

## Security considerations

The credentials of the vendors are encrypted in the configuration, and on no host. The key of Google Cloud can do everything in the project, so the project contains nothing but the locket. Cloudflare reads and can change the traffic of the apps behind its proxy. The MX record of a mail server on a public host contains the address of the host, so the edge does not hide it. A member of the project who can read the metadata of an instance has the credential of the host.

## Drawbacks

- An address that changes, such as that of a host at home, reaches the DNS with the next deployment.
- The image has to be in Google Cloud before the first machine.
- A system of another platform is built on one host, whose processors are not taken into account.
- If the publication fails after the records were made, they are those of a configuration that is not deployed, until the next deployment.
- The records of a zone remain when nothing is declared in it any longer.
- A change that is made by hand remains until the next deployment. One that Locket does not compare, such as that of a firewall rule, remains after it.

## Rationale and alternatives

**Why a part of `locket`, and not a program on the vendor's tool?** Both were written. As scripts on `gcloud` and `curl` they had 120 lines, against 237 in Rust. `gcloud` with its dependencies is 1.0 GiB, a script is not checked by the compiler, and in bash an error in a test looks like a missing resource. In Rust, both providers run against a vendor in memory, which can fail at each request.

**Why a store, and not Nix's setting `builders`?** The daemon of Nix opens the connection to a builder, as root and with the `ssh` of root, and takes the setting only from a [trusted user](https://nix.dev/manual/nix/latest/command-ref/conf-file#conf-trusted-users). Both would have to be configured on each machine from which the user deploys. The process of the user opens a store.

**Why no interface for other providers?** Without one, a locket at another vendor needs a machine that somebody has started, a URL, and the printed records. An interface is designed when a third provider exists.

**Why not an app with a trait?** An earlier draft did that. It needed a comparison in several handlers, secrets inside requests, a log in memory for the first deployment, and a token on a host. In exchange, a record followed an address without a deployment.

**Why not the client libraries of Google Cloud?** They add 40 crates, and have a type for each resource, so that nothing is written once for all. The token is signed by `object_store`, which the log already uses.

**Why not OpenTofu?** It has the providers and the preview, and a state file that has to be stored, locked and kept secret.

**Why not rely on the edge?** A certificate of Cloudflare's own authority would save the ACME client. A mail server on the host still needs a public certificate, and without an account at Cloudflare a locket would have no public site.

**Why no DNS server of our own?** It was tried: 233 lines answer from a map, with DNSSEC, and unbound and BIND accept the answers. It needs a registrar that delegates to other servers, which that of Cloudflare does not ([agreement](https://www.cloudflare.com/domain-registration-agreement/), 6.1).

## Prior art

- [Terraform](https://developer.hashicorp.com/terraform/language/providers): a plan before the changes.
- [ExternalDNS](https://github.com/kubernetes-sigs/external-dns): records that follow the services of a cluster.

## Unresolved questions

1. Whether the vendors behave as the stand-in does. Nothing has run against an account.
2. How the image of a release gets into Google Cloud. `nix build .#packages.aarch64-linux.image` builds it, and Google Cloud imports an archive of `disk.raw`, which `tar --format=oldgnu -Sczf locket.tar.gz disk.raw` makes.
