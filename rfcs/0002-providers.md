- Feature Name: `providers`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0002: Providers

## Summary

A provider is an app that makes the resources of an account, such as DNS records, buckets and machines, equal to the configuration. It handles `configuration`, requests the present resources from the service, and requests the changes. It uses the interfaces of RFC 0001. What differs between two services is how to read their resources and how to write one change; everything else is written once. This RFC adds three things to the core: parameters of any type, records that modules state, and the deletion of data.

## Motivation

A locket needs resources that are not on its hosts: the records of its domains, a bucket for the log, a machine in a cloud. The present implementation has four providers of 5,419 lines, each with its own way through its service. The core already has the parts of that loop. A deployment is an event, a call to a service is a `request`, retries belong to the host, and `locket diff` can try a change.

## Guide-level explanation

```nix
apps.cloudflare = {
  hosts = [ "server" ];
  zones."example.org" = { ssl = "strict"; always_use_https = true; };
};

apps.google-cloud = {
  hosts = [ "server" ];
  project = "example";
  buckets.example-log = { location = "australia-southeast1"; };
};

hosts.server = {
  platform = "aarch64-linux";
  public = true;
  google-cloud = { zone = "australia-southeast1-b"; machineType = "c4a-standard-1"; };
  users = [ "alice" ];
  modules = [ "base" "mail" ];
};
```

`apps/cloudflare/token.secret` contains the token of the account. Locket contains the providers `cloudflare` and `google-cloud`. Another provider is an input like any other app.

A namespace is a DNS zone or a Google Cloud project. It belongs to the locket as a whole: a resource that the configuration does not declare is deleted.

```text
$ locket diff
+ cloudflare   example.org  AAAA example.org -> server
~ cloudflare   example.org  ssl: full -> strict
- google-cloud example/old-backups

error: `google-cloud` deletes the bucket `example/old-backups`, which contains data: add `--delete google-cloud/example/old-backups`
```

A provider implements one trait, and the crate `locket-provider` makes an app of it:

```rust
/// The resources of an account.
pub trait Provider {
    /// The resources that the configuration and the addresses of the hosts require.
    fn desired(&self, state: &State) -> Resources;
    /// The requests that read the present resources of a namespace.
    fn read(&self, namespace: &str) -> Vec<Request>;
    /// The resources in the answers to these requests.
    fn present(&self, answers: &[Answer]) -> Resources;
    /// The request that makes one change.
    fn write(&self, change: &Change) -> Request;
}

locket_provider::export!(Cloudflare);
```

The crate handles the events, compares, orders the changes, asks for the next page, refuses to delete data that is not named, and reports what failed. A provider contains the names and the URLs of a service, and no control flow.

### Sources without GitHub

The source of an app is any flake. A host of the locket can serve it: `locket run` has the form of the program that Git calls to reach a server, so a directory of repositories on a host is a Git server without a program of its own and without an open port.

```nix
inputs.blog.url = "git+ssh://alice@server/srv/git/blog.git";
```

```sh
locket run alice@server git init --bare /srv/git/blog.git
git push alice@server:/srv/git/blog.git main
```

`locket` sets `GIT_SSH_COMMAND` for the Nix commands that it starts. The module `git` of a configuration declares the directory as state, so the backup contains it (RFC 0004). There is no provider for GitHub: a public mirror is a second remote.

## Reference-level explanation

### Parameters

A parameter is an import whose interface has one function, `get`, that returns a value of any WIT type. `locket deploy` encodes the argument from the configuration by that type, and reports a missing or misspelled field as it reports a missing argument. `setting` of RFC 0001 is the case of a text.

> `r[parameter.typed]` `locket deploy` MUST reject an argument that is not a value of the type of its parameter.

### Records

A module states the DNS records of its services in `locket.records`. The target of a record is a name or a host. `Configuration` contains the records of all hosts, and one record for the `address` of each app, whose target is the public hosts.

A public host publishes `address/<host>`, which contains the IPv4 and IPv6 addresses at which it can be reached. A provider of DNS handles both `configuration` and `address`, so a record follows the address of its host.

### Changes

On `configuration` and on `address`, the crate requests the present resources. When every `answer` is there, it compares them with the desired ones and requests the changes: first what others need, such as an address before its machine, and deletions in the reverse order. It stores nothing: the service is asked each time.

> `r[provider.exact]` After its last `answer`, a namespace MUST contain the declared resources and no other, except those that the service creates and does not let anybody delete.
>
> `r[provider.repeat]` A provider MUST request no change if the present resources are the desired ones.
>
> `r[provider.deployed]` A provider MUST NOT request changes for a configuration that is not the current one.

### Deletion of data

A kind of resource declares whether it contains data: a disk, a bucket. `locket deploy` runs the providers as `locket diff` does, on a copy of the log whose outside performs requests that only read. If a change deletes data, `locket deploy` publishes nothing, unless `--delete` names the resource. The named resources are part of `Configuration`.

> `r[provider.data]` A host MUST NOT perform a request that deletes data unless the current configuration names the resource.

### Machines

`hosts.<name>.google-cloud` declares a machine. The provider creates its address, its disk from the image of the release, and the instance. The instance needs the credential of the host, which must not be in the log. A request can therefore contain the name of a secret in place of its value, and the host that performs the request inserts it.

> `r[provider.secret]` An event MUST NOT contain a credential.

### The first deployment

The log needs a storage, and its host needs a machine, and both can be resources. `locket deploy` starts the log in memory if the storage does not exist, and runs the providers itself. When the storage exists, it copies the log there. When the log host has started, it opens the storage, by which the process of `locket deploy` loses its access to it.

> `r[provider.first]` An interrupted first deployment MUST be completed by repeating it.

## Security considerations

The host of a provider can read the token of its account. A provider in `hosts = [ "server" ]` therefore lets an attacker on `server` change the DNS records of the locket. The alternative, tokens that exist only on the machine from which the user deploys, does not let a record follow the address of a host.

## Drawbacks

- A resource that somebody else creates in a namespace is deleted.
- A change that is made by hand remains until the next deployment.
- The comparison is a sequence of handlers, which is harder to follow than a program that waits for each answer. It is written once.

## Rationale and alternatives

**Why is a provider an app?** It needs a credential, requests, retries, a record of what happened and a preview. An app has them. The alternative is a program that `locket deploy` runs, which was the design before this one. It cannot follow an address, and ends when the user closes the laptop.

**Why not OpenTofu?** Its state is a file that has to be stored, locked and secured, and its providers do not run in the sandbox of an app. This RFC needs no state.

**Why no periodic comparison?** Nothing has required it. It can be added with a timer.

## Prior art

- [Terraform](https://developer.hashicorp.com/terraform/plugin/framework): a provider with a schema, a plan before the changes.
- [Kubernetes controllers](https://kubernetes.io/docs/concepts/architecture/controller/): comparison of the desired and the present state.
- [ExternalDNS](https://github.com/kubernetes-sigs/external-dns): records that follow the services of a cluster.

## Unresolved questions

1. Whether two providers are enough to know the trait. A third one, for another cloud, is written before the trait is stable.
2. How a request contains a secret in a body that the provider encodes.
3. Whether the undeclared resources of an account that existed before Locket are shown once before they are deleted. For the first deployment of a namespace, `locket diff` shows all of them.
