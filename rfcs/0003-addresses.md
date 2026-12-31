- Feature Name: `addresses`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0003: Addresses

## Summary

An app states the name at which it can be reached, and a host states that strangers may connect to it. From these two facts, Locket derives the DNS records, the certificates, the proxy and the relay.

## Motivation

Hosts find each other by their keys, so a locket needs no IP addresses, names or ports inside. A visitor with a browser has no key. The visitor asks DNS for a name, connects to an IP address, and expects a certificate for the name. In Locket 5, the configuration stated the host of the proxy, and records. Both follow from which host is public.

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
error: app `blog` and app `shop` have the address `example.org`: change one of them
```

## Reference-level explanation

### Public hosts

`Declared` (RFC 0001) contains the names of the public hosts, and for each address its hosts and what answers there: an app, or a service of a module at a port. iroh determines the IPv4 and the IPv6 address at which a host can be reached from outside ([QUIC address discovery](https://datatracker.ietf.org/doc/draft-ietf-quic-address-discovery/)). A public host publishes them as `address/<host>`, and so does every host while there is no configuration, since the first deployment makes DNS records with them (RFC 0002). The records of an app and of a module have the addresses of all public hosts, so they follow a change of an address.

> `r[address.public]` A host that is not public MUST NOT accept a connection from outside the locket.

### The proxy

Each host accepts HTTP at the loopback address, at port 80. A public host accepts HTTP and HTTPS at all its addresses, and redirects requests from outside by HTTP to HTTPS. These are separate listeners: whether a host is public changes nothing for its own programs. If another program has a port, the host logs an error and tries again every 5 s, and it answers at the other ports in the meantime. Its daemon does not end, since the next deployment, which can correct this, needs it.

The proxy chooses the app by the longest address that is a prefix of the URL in whole segments, and passes the request to a connected host of the app: itself, if it is one of them, and otherwise the first one. The request travels as HTTP/1.1 over a stream of the connection between the two hosts (RFC 0001), which remains open. The other host accepts it only from the hosts in the configuration, and does not pass it on. If no host of the app is connected, the status is 503, and if the other host does not answer, 502.

A service of a module has an address like an app, and answers at a port of the loopback address of its host. It receives the request unchanged. The rules for apps below apply to it, except for the headers.

An app receives the method, the URL, the body, and of the headers only `Content-Encoding`, `Content-Type`, `Range`, and those whose names begin with `Accept` or `If-`. None of them identifies the visitor.

The host that runs the app reads the whole body into memory, where it also has the log. A body has at most 10 MiB. The host that the visitor reaches does not store the body, and passes it on while it arrives.

A host has at most 128 connections of visitors at a time, and each ends after 5 min, including the TLS handshake. Without these limits, slow connections would leave no files and no memory for the log, which is in the same process. A further visitor waits until a connection ends. A connection between two hosts permits 1,024 streams, so the log, which uses the same connection, does not wait for web requests.

A website that a person visits can make the browser send requests to an address below `localhost`. The browser states the origin of such a request in `Sec-Fetch-Site` or `Origin`, and the proxy rejects it with the status 403.

> `r[proxy.match]` A request MUST reach the app with the longest matching address, or be answered with the status 404 if there is none.
>
> `r[proxy.headers]` An app MUST NOT receive the address of the visitor, or another header than these.
>
> `r[proxy.limit]` A request to an app whose body is larger than 10 MiB MUST be answered with the status 413. A host MUST NOT have more than 128 connections of visitors at a time, and MUST end each after 5 min.
>
> `r[proxy.private]` A request from outside the locket MUST NOT reach an app whose address is below `localhost`.
>
> `r[proxy.same-origin]` A request to an address below `localhost` MUST be rejected if `Sec-Fetch-Site` is present and neither `same-origin` nor `none`, or if `Origin` is present and is not the origin of the URL.

### Certificates

A public host obtains a certificate for the name of each public address by ACME with the challenge `http-01`, which also passes a proxy that a provider places before the host. The certificates and the key of the account are in a directory of the host. It is a cache: a host that loses it orders again.

A module whose service needs a certificate uses [`security.acme`](https://nixos.org/manual/nixos/stable/#module-security-acme) of NixOS with its default webroot, `/var/lib/acme/acme-challenge`. The proxy answers a challenge from this directory if it contains the token.

An order that fails is repeated after 1 s and then after twice the previous interval, up to 4.5 h, and from 1 s again when the host restarts or the public names change; the records of a name should therefore exist before its address, since an authority limits the failures in an hour.

> `r[certificate.renewed]` A certificate MUST be renewed at the latest when a third of its lifetime remains.

### The relay

Two hosts that cannot connect to each other directly use a relay, which forwards encrypted packets. Each public host runs one for the locket at `http://<address>:3340/`. The hosts use these relays beside the public relays of iroh, and prefer the nearest one. They learn their own addresses from the public relays, which also remain in networks that permit the ports 80 and 443 only.

A machine reaches a host by the relay that the host prefers, so `locket` needs the relays of the locket too. Every member derives the same token from the locket's public key, and sends it to a relay whose URL has the scheme `http`.

> `r[relay.members]` A relay MUST accept only machines that send the token of the locket.

### The address of a machine at a cloud

A machine finds a host by its endpoint ID in the DNS of iroh, which contains the relay that the host prefers. The first connection therefore takes about a second, until both know the address of the other. A machine in `google-cloud.machines` (RFC 0002) also publishes its public addresses there, and receives connections at UDP port 3341, so the first packet already goes to it directly. If a firewall drops the packet, the relay is used as for every other host.

> `r[address.published]` A host MUST NOT publish its IP addresses there unless it is a machine at a cloud, and MUST NOT publish a private one.

Every other host publishes only its relay, so whoever knows its endpoint ID does not learn where it is. The relay of a public host is an exception: its URL contains the address of that host, and each host that prefers this relay publishes the URL.

## Drawbacks

- A site is not reachable while no public host is online.
- After a restart, a host answers no request until it has read the log, and no challenge for the certificate of a module either, since only the log says that the host is public.
- A name is reachable by IPv4 only if a public host has an IPv4 address.
- With several public hosts, a certificate authority can ask one host for the challenge of another, which fails.
- A host that disappears without closing its connections, for example because it sleeps, seems connected for up to 90 s. A request to one of its apps waits for up to 30 s, and is then answered with the status 502.
- An observer between a host and a relay of the locket sees the endpoint IDs, and can use the relay with the token. A host that was removed can use it too. Neither can read the packets.
- Whoever knows the endpoint ID of a machine at a cloud can look up its address.
- A transfer that takes more than 5 min is cut, also one of a module.
- One visitor can occupy all 128 connections. The host then answers nobody else, and its log continues.
- An app cannot recognize a visitor, and cannot verify a request that is signed in a header, such as a webhook.
- A link on a website to an address below `localhost` does not work, since the browser marks it like any other request of the site.
- WebSockets do not work, since an app answers with a whole response.

## Rationale and alternatives

**Why `public`, and not an IP address?** A host can determine its address. It cannot determine whether the user wants strangers to connect.

**Why no option `proxy`?** A proxy needs a public host, and a public host needs a proxy. The option could contradict the other fact.

**Why both IPv4 and IPv6?** In 2026, about half of the users of Google connect by IPv6 ([APNIC](https://blog.apnic.net/2026/04/28/google-hits-50-ipv6)). Nobody writes the addresses, so the second costs nothing.

**Why not `security.acme` of NixOS for the addresses of apps?** Its certificates are part of the system, so a new address would need a switch.

**Why does the rule for origins not apply to public addresses?** It prevents that a website uses what a visitor may do and it may not. Every visitor of a public address may do the same, so the rule would only reject requests that are permitted, such as those of a form on another site. It has to apply where a visitor is recognized.

**Why does the relay have no name?** A name needs a DNS record and a certificate, and with several public hosts it does not say which of them a host is connected to.

**Why is the relay not a service of its own?** It would need the token in its configuration, which Nix does not know.

## Prior art

- [Caddy](https://caddyserver.com/docs/automatic-https): a site is a name, and HTTPS follows.
- [RFC 6761](https://www.rfc-editor.org/rfc/rfc6761#section-6.3): names below `localhost` resolve to the own host.

## Unresolved questions

1. Whether several public hosts answer a name at the same time, or one after the other.
2. Whether every private app is reachable from every host, or only from the hosts whose users may use it.
