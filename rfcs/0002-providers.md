- Feature Name: `providers`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0002: Providers

## Summary

A provider is a program on the vendor's own tool, outside of Locket. `locket deploy` starts it on the machine from which the user deploys, with the desired state as JSON on standard input. There are two roles: a provider of *machines* makes the hosts and the storage of the log, and a provider of *names* makes the DNS records. Locket's repository contains one for each role, `google-cloud` and `cloudflare`. Cloudflare is also the edge: its proxy stands before the public hosts, and Locket works in the same way without it.

## Motivation

A locket needs a machine that is always online, a storage, and DNS records. The present implementation makes them with 3,339 lines of program for two vendors. A machine and a bucket are made once in years, and the records follow from the configuration. The vendors maintain tools for both. A locket at another vendor, or on machines that somebody owns, must not need a change of Locket.

## Guide-level explanation

```nix
machines = {
  provider = "google-cloud";
  project = "example";
  zone = "australia-southeast1-b";
  types.server = "c4a-standard-1";
};

names = {
  provider = "cloudflare";
  zones = [ "example.org" ];
};
```

```text
$ locket diff
+  google-cloud  server: c4a-standard-1
-  cloudflare  example.org  A old.example.org -> 203.0.113.1
+  cloudflare  example.org  A example.org -> 203.0.113.7
~  cloudflare  example.org  ssl: "full" -> "strict"
```

Both are optional. Without `machines`, a host is any machine that was started from the image and has received its credential, and `log.storage` is any URL. Without `names`, `locket deploy` prints the records, and the user enters them where the domain is managed.

`names.secret` contains the token of Cloudflare, with the permissions to read these zones and to edit their DNS, settings, configuration rules and cache rules. For Google Cloud, the user creates a project with a billing account and logs in with `gcloud auth login`.

A provider is the file `providers/<name>` of the configuration, or the one of Locket with this name. The smallest one is a shell script.

### Sources without GitHub

The source of an app is any flake, and a host can serve it. `locket run` has the form of the program that Git calls to reach a server, so a directory of repositories on a host is a Git server without an open port. `locket` sets `GIT_SSH_COMMAND` for the Nix commands that it starts.

```sh
locket run alice@server git init --bare /srv/git/blog.git
git push alice@server:/srv/git/blog.git main       # inputs.blog.url = "git+ssh://alice@server/srv/git/blog.git"
```

## Reference-level explanation

### The interface

| | `machines` | `names` |
|---|---|---|
| Started | while the hosts are built, before Locket connects to the log | after the configuration is published, when each public host has an `address` |
| Input | `settings`, `storage`, the URL of the `image`, and the open `ports` of the public hosts | `settings`, `addresses` of the public hosts, `apps` with the names of their addresses, `records` |

`settings` are the other attributes of `machines` or `names`. Locket passes them on and does not know them. The working directory is the configuration, so a provider can call `locket key <host>` and `locket secret read names.secret`.

A provider prints one line for each change, which begins with `+`, `~` or `-`, and exits with 0 if the vendor's resources are the desired ones. With `--diff` it prints the same lines and changes nothing. A provider reads the present resources each time, so it needs no state of its own, and a deployment that was interrupted is repeated.

> `r[provider.diff]` With `--diff`, a provider MUST NOT change a resource.
>
> `r[provider.repeat]` A provider MUST make no change if the resources are the desired ones.
>
> `r[provider.failed]` `locket deploy` MUST NOT publish a configuration if the provider of machines has failed, and MUST fail if the provider of names has failed.

### Records

A module states the records of its services in `locket.records`, each with a type, a name and a content. Where the content is omitted, it is the addresses of the public hosts. `locket deploy` reads them from the evaluated hosts, so the log does not contain them.

> `r[provider.names]` The zones in `names` MUST contain the records of the apps and the modules, and no other.

### Data

A provider deletes only what it can make again: records and settings. A bucket and a disk are never deleted, changed in place or replaced. The machine has deletion protection. A machine that is no longer declared remains until the user deletes it with the vendor's tool.

> `r[provider.data]` A provider MUST NOT delete a resource that contains data.

### The first deployment

The provider of machines makes the storage, the address, and the machine, whose metadata contains its credential. The image writes the credential to the boot partition at its first start. `locket deploy` then waits for the log, as it always does, and publishes. The host switches, learns its address, and publishes `address/<host>`, which the provider of names receives.

### The edge

The provider `cloudflare` creates the records of apps with `proxied`, and those of modules without it, since the proxy passes on only HTTP. A visitor then connects to Cloudflare, which connects to the public host, checks its certificate, and passes the request on. The host does the same with and without the edge ([RFC 0003](0003-addresses.md)): it obtains its certificates with the challenge `http-01`, which passes through the proxy, and an app receives nothing that identifies a visitor.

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

The credentials of the vendors are on the machine from which the user deploys, and on no host. Cloudflare reads and can change the traffic of the apps behind its proxy. The MX record of a mail server on a public host contains the address of the host, so the edge does not hide it. The metadata of a machine can be read by its processes and by the members of the project.

## Drawbacks

- An address that changes reaches the DNS with the next deployment.
- Two languages: a provider is not checked by the compiler. `shellcheck` runs when it is built, and a test runs it against stand-ins.
- `gcloud` with its dependencies is 1.0 GiB, and takes about 2 s for each question.
- A change that is made by hand remains until the next deployment.

## Rationale and alternatives

**Why not a part of `locket`?** Both forms were written and tried against stand-ins of the services. The programs have 71 lines for Google Cloud and 49 for Cloudflare. In Rust, with plain HTTP, they are 168 and 111, and 38 that both share. The official crates for Google Cloud add 40 crates to the lock file, and their types differ for each resource. In a script, an error in a test looks like a missing resource; `google-cloud` therefore reads each resource in an assignment.

**Why not an app with a trait?** The previous draft did that. It needed a comparison in several handlers, secrets inside requests, a log in memory for the first deployment, and a token on a host. In exchange, a record followed an address without a deployment.

**Why not OpenTofu?** It has the providers and the preview, and a state file that has to be stored, locked and kept secret.

**Why not rely on the edge?** If hosts used a certificate of Cloudflare's own authority, `crates/web` would lose about 180 of 733 lines: the orders, their renewal, and the redirect. A mail server on the host still needs a public certificate. Without an account at Cloudflare, a locket would have no public site. The choice of the app, the way to another host, private addresses, and the relay remain in both cases.

**Why no edge that Locket hides?** `proxied` is one field in the provider. A fact for it in Locket would name a feature that most DNS services do not have.

**Why no DNS server of our own?** It was tried: 233 lines answer from a map, with DNSSEC, and unbound and BIND accept the answers. It needs a registrar that delegates to other servers. Cloudflare's registrar does not ([agreement](https://www.cloudflare.com/domain-registration-agreement/), 6.1), and its proxy needs the zone at Cloudflare, except on the Business plan. As a provider of `names`, it can be added without a change of this RFC.

## Prior art

- [Terraform](https://developer.hashicorp.com/terraform/language/providers): providers outside the program, and a plan before the changes.
- [ExternalDNS](https://github.com/kubernetes-sigs/external-dns): records that follow the services of a cluster.
- [Git credential helpers](https://git-scm.com/docs/gitcredentials): a program that is found by its name, with text on standard input and output.

## Unresolved questions

1. Whether the image removes the credential from the metadata, or `gcloud` does after the first connection.
2. Whether the two programs behave with the vendors as with the stand-ins. Neither has run against an account.
3. Whether a home server, whose address changes, needs a deployment for it, or a timer that runs the provider of names.
