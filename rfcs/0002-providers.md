- Feature Name: `providers`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0002: Providers

## Summary

`locket deploy` makes the machines and the storage of the log in a project of Google Cloud, and the DNS records at Cloudflare, by plain HTTP from the machine from which the user deploys. It reads the present resources each time and stores nothing about them. Both providers are optional: a host can be any machine, the storage any URL, and the records can be entered by hand. Cloudflare is also the edge: its proxy stands before the public hosts, and Locket works in the same way without it.

## Motivation

A locket needs a machine that is always online, a storage, and DNS records. The present implementation makes them with 3,339 lines of program for two vendors, as components with a state of their own. A machine and a bucket are made once in years, and the records follow from the configuration.

## Guide-level explanation

```nix
google-cloud = {
  project = "example";
  zone = "australia-southeast1-b";
  image = "projects/example/global/images/locket-0-6-0";
  machines.server = "c4a-standard-1";
};

cloudflare.zones = [ "example.org" ];
```

```text
$ locket diff
+ server: address
+ server: c4a-standard-1
- example.org A 203.0.113.1
+ example.org A 203.0.113.7
~ example.org: settings/ssl {"value":"strict"}
```

`google-cloud.secret` beside `flake.nix` contains the key of a service account with the role Owner of the project, in which the APIs of Compute Engine and IAM are enabled. `cloudflare.secret` contains a token that can read the zones and edit their DNS, settings, configuration rules and cache rules. `locket secret seal` writes both.

Without `google-cloud`, a host is any machine that was started from the image and has received its credential, and `log.storage` is any URL. Without `cloudflare`, `locket deploy` and `locket diff` print the records with the addresses that are known, and the user enters them where the domain is managed.

### Sources without GitHub

The source of an app is any flake, and a host can serve it. `locket run` has the form of the program that Git calls to reach a server, so a directory of repositories on a host is a Git server without an open port. `locket` sets `GIT_SSH_COMMAND` for the Nix commands that it starts.

```sh
locket run alice@server git init --bare /srv/git/blog.git
git push alice@server:/srv/git/blog.git main       # inputs.blog.url = "git+ssh://alice@server/srv/git/blog.git"
```

## Reference-level explanation

### Order

`locket deploy` makes the machines and the storage before it uses the log. It then waits for the log, as it always does, and publishes the configuration. After that, it waits until each public host that is connected has published its `address`, and makes the records at Cloudflare. The first deployment is therefore an ordinary one: the machine starts, connects, switches, and publishes its address.

`locket diff` prints the same changes and makes none. An interrupted deployment is repeated.

> `r[provider.diff]` `locket diff` MUST NOT change a resource.
>
> `r[provider.repeat]` A provider MUST make no change if the resources are the desired ones.
>
> `r[provider.failed]` `locket deploy` MUST NOT publish a configuration if the machines could not be made, and MUST fail if the records could not be made.

### Google Cloud

A provider makes six kinds of resources: the service account `locket`, the bucket of `log.storage`, the access of this account to the bucket, a firewall rule, and for each of `machines` an address and an instance. The bucket is readable for this account only. The instances use it without a key, and their access is limited to Cloud Storage. The firewall rule permits every port, since the firewall of the host decides, as on every other machine. If the type of a machine differs, the instance restarts with the declared one.

> `r[provider.data]` Locket MUST NOT delete a resource that can contain data, such as a bucket, a disk or an instance.

An instance has deletion protection. One that is no longer declared remains until the user deletes it with the tools of the vendor.

The metadata of an instance contains the credential of the host. The image writes it to the boot partition at its first start, and permits only root to connect to the metadata server. The credential stays in the metadata: whoever can read it there as root of the host has it already.

### Records

A module states the records of its services in `locket.records`, with the fields of Cloudflare's API. A record without a type has the addresses of the public hosts:

```nix
locket.records = [
  { name = "mail.example.org"; }
  { name = "example.org"; type = "MX"; content = "mail.example.org"; priority = 10; }
];
```

> `r[provider.names]` The zones in `cloudflare.zones` MUST contain the records of the apps and the modules, and no other.

### The edge

The records of apps are `proxied`, and those of modules are not, since the proxy passes on only HTTP. A visitor then connects to Cloudflare, which connects to the public host, checks its certificate, and passes the request on. The host does the same with and without the edge ([RFC 0003](0003-addresses.md)): it obtains its certificates with the challenge `http-01`, which passes through the proxy, and an app receives nothing that identifies a visitor.

The defaults of a zone are right, except these:

| Setting | Default | Value | Reason |
|---|---|---|---|
| `ssl` | chosen by a scan | `strict` | Without it, Cloudflare may accept any certificate of the host. |
| `min_tls_version` | `1.0` | `1.2` | |
| `browser_cache_ttl` | 4 hours | 0 | The default replaces a shorter `Cache-Control` of the app. |
| `email_obfuscation` | on | off | It inserts a script into pages. |
| `disable_rum`, a configuration rule | false | true | Web Analytics inserts a script into the pages of free zones. |
| `edge_ttl`, a cache rule | by file extension | `bypass_by_default` | The cache keeps what the app allows with `Cache-Control`, also HTML, and nothing else. |

No program of Cloudflare runs on a host.

## Security considerations

The credentials of the vendors are encrypted in the configuration, and on no host. The key of Google Cloud can do everything in the project, so the project contains nothing but the locket. Cloudflare reads and can change the traffic of the apps behind its proxy. The MX record of a mail server on a public host contains the address of the host, so the edge does not hide it. A member of the project who can read the metadata of an instance has the credential of the host.

## Drawbacks

- An address that changes, such as that of a host at home, reaches the DNS with the next deployment.
- The image has to be in Google Cloud before the first machine.
- A bucket name is global. If another project has taken it, the deployment fails.
- A change that is made by hand remains until the next deployment, and one that Locket does not compare, such as a firewall rule, remains after it.

## Rationale and alternatives

**Why a part of `locket`, and not a program on the vendor's tool?** Both were written. As scripts on `gcloud` and `curl` they had 120 lines, against 239 in Rust. `gcloud` with its dependencies is 1.0 GiB, a script is not checked by the compiler, and in bash an error in a test looks like a missing resource. In Rust, both providers run against a vendor in memory, which can fail at each request.

**Why no interface for other providers?** Without one, a locket at another vendor needs a machine that somebody has started, a URL, and the printed records. An interface is designed when a third provider exists.

**Why not an app with a trait?** An earlier draft did that. It needed a comparison in several handlers, secrets inside requests, a log in memory for the first deployment, and a token on a host. In exchange, a record followed an address without a deployment.

**Why not the client libraries of Google Cloud?** They add 40 crates, and have a type for each resource, so that nothing is written once for all. The token is signed by `object_store`, which the log already uses.

**Why not OpenTofu?** It has the providers and the preview, and a state file that has to be stored, locked and kept secret.

**Why not rely on the edge?** If hosts used a certificate of Cloudflare's own authority, about 180 lines of `crates/web` would go. A mail server on the host still needs a public certificate, and without an account at Cloudflare a locket would have no public site.

**Why no DNS server of our own?** It was tried: 233 lines answer from a map, with DNSSEC, and unbound and BIND accept the answers. It needs a registrar that delegates to other servers, which that of Cloudflare does not ([agreement](https://www.cloudflare.com/domain-registration-agreement/), 6.1).

## Prior art

- [Terraform](https://developer.hashicorp.com/terraform/language/providers): a plan before the changes.
- [ExternalDNS](https://github.com/kubernetes-sigs/external-dns): records that follow the services of a cluster.

## Unresolved questions

1. Whether the vendors behave as the stand-in does. Nothing has run against an account.
2. How the image of a release gets into Google Cloud.
