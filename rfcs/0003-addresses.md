- Feature Name: `addresses`
- Start Date: 2026-12-27
- Status: Draft. Not implemented yet: HTTPS and certificates. A public host answers at port 80.

# RFC 0003: Addresses

## Summary

An app states the name at which it can be reached, and a host states that strangers may connect to it. From these two facts, Locket derives the DNS records, the certificates and the proxy.

## Motivation

Hosts find each other by their keys, so a locket needs no IP addresses, names or ports inside. A visitor with a browser has no key. The visitor asks DNS for a name, connects to an IP address, and expects a certificate for the name. The present configuration states the host of the proxy, and records. Both follow from which host is public.

## Guide-level explanation

```nix
hosts.server = {
  platform = "aarch64-linux";
  public = true;
  users = [ "alice" ];
  modules = [ "base" "mail" ];
};

apps.blog = { hosts = [ "workstation" ]; address = "example.org"; };
apps.charts = { hosts = [ "server" ]; address = "example.org/charts"; };
apps.notes = { hosts = [ "server" ]; address = "notes.localhost"; };
```

```text
visitor ── example.org ──> server ── the locket's network ──> workstation
           DNS record      TLS, and the choice of the app     runs `blog`
```

- `example.org/charts` is the app `charts`, and every other path of `example.org` is the app `blog`.
- An address below `localhost` is private. It is served on each host of the locket at the loopback address, to programs on that host only. `http://notes.localhost` works in the browser of `workstation`, wherever the app runs.
- A module can give the service at a local port an address too: `services.locket.addresses."mail.example.org" = 8080;`.
- A module that provides a service of its own, such as mail, opens its ports and obtains its certificate as in any NixOS module, and states its records.

```text
error: app `blog` has the address `example.org`, and no host is public: set `public = true` on a host
error: the apps `blog` and `shop` have the address `example.org`: change one of them
```

## Reference-level explanation

### Public hosts

`Declared` (RFC 0001) contains the names of the public hosts, and the host and the port of each service that a module gives an address. iroh determines the IPv4 and the IPv6 address at which a host can be reached from outside ([QUIC address discovery](https://datatracker.ietf.org/doc/draft-ietf-quic-address-discovery/)). A public host publishes them as `address/<host>`. The records of an app and of a module have the addresses of all public hosts, so they follow a change of an address.

> `r[address.public]` A host that is not public MUST NOT accept a connection from outside the locket.

### The proxy

Each host accepts HTTP at the loopback address, at port 80. A public host accepts HTTP and HTTPS at all its addresses, and redirects requests from outside by HTTP to HTTPS.

The proxy chooses the app by the longest address that is a prefix of the URL in whole segments, and passes the request to a connected host of the app: itself, if it is one of them, and otherwise the first one. The request travels as HTTP/1.1 over a stream of a connection between the two hosts. The other host accepts it only from the hosts in the configuration, and does not pass it on. If no host of the app is connected, the status is 503, and if the other host does not answer, 502.

A service of a module has an address like an app, and answers at a port of the loopback address of its host. It receives the request unchanged. The rules for apps below apply to it, except for the headers.

An app receives the method, the URL, the body, and these headers: `Accept`, `Accept-Encoding`, `Accept-Language`, `Content-Encoding`, `Content-Type`, `If-Match`, `If-Modified-Since`, `If-None-Match`, `If-Range`, `If-Unmodified-Since` and `Range`. None of them identifies the visitor.

> `r[proxy.match]` A request MUST reach the app with the longest matching address, or be answered with the status 404 if there is none.
>
> `r[proxy.headers]` An app MUST NOT receive the address of the visitor, or a header that is not in this list.
>
> `r[proxy.private]` A request from outside the locket MUST NOT reach an app whose address is below `localhost`.

### Certificates

A public host obtains a certificate for the name of each public address by ACME with the challenge `http-01`, which also passes a proxy that a provider places before the host. The certificates and the key of the account are in a directory of the host. It is a cache: a host that loses it orders again.

A module whose service needs a certificate uses [`security.acme`](https://nixos.org/manual/nixos/stable/#module-security-acme) of NixOS with its default webroot, `/var/lib/acme/acme-challenge`. The proxy answers a challenge from this directory if it contains the token.

> `r[certificate.renewed]` A certificate MUST be renewed when a third of its lifetime remains.

## Drawbacks

- A site is not reachable while no public host is online.
- A name is reachable by IPv4 only if a public host has an IPv4 address.
- With several public hosts, a certificate authority can ask one host for the challenge of another, which fails.
- An app cannot recognize a visitor, and cannot verify a request that is signed in a header, such as a webhook.
- WebSockets do not work, since an app answers with a whole response.

## Rationale and alternatives

**Why `public`, and not an IP address?** A host can determine its address. It cannot determine whether the user wants strangers to connect.

**Why no option `proxy`?** A proxy needs a public host, and a public host needs a proxy. The option could contradict the other fact.

**Why both IPv4 and IPv6?** In 2026, about half of the users of Google connect by IPv6 ([APNIC](https://blog.apnic.net/2026/04/28/google-hits-50-ipv6)). Nobody writes the addresses, so the second costs nothing.

**Why not `security.acme` of NixOS for the addresses of apps?** Its certificates are part of the system, so a new address would need a switch.

**Why no relay of its own?** iroh provides one as a program, `iroh-relay`, with a list of the endpoints that may use it. A module runs it like any other service.

## Prior art

- [Caddy](https://caddyserver.com/docs/automatic-https): a site is a name, and HTTPS follows.
- [RFC 6761](https://www.rfc-editor.org/rfc/rfc6761#section-6.3): names below `localhost` resolve to the own host.

## Unresolved questions

1. Whether several public hosts answer a name at the same time, or one after the other.
2. Whether every private app is reachable from every host, or only from the hosts whose users may use it.
