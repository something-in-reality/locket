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
- A module can give the service at a local port an address too: `services.locket.addresses."photos.example.org" = 2342;`. The service can use WebSockets.
- A service that has its own certificate states the port at which it ends TLS: `services.locket.addresses."mail.example.org".tls = 8443;`. It receives the connections for this name as they are, so it does not need port 443, not even to order its certificate. Before the bytes of a visitor, it receives their address by the PROXY protocol, which it has to accept at this port.
- A module that provides a service of its own, such as mail, opens its other ports as in any NixOS module, and states its records.

```text
error: app `blog` has the address `example.org`, and no host is public: set `public = true` on a host
error: app `blog` and app `shop` have the address `example.org`: change one of them
```

## Reference-level explanation

### Public hosts

`Declared` (RFC 0001) contains the names of the public hosts, and for each address its hosts and what answers there: an app, or a service of a module at a port, which has its own certificate or not. iroh determines the IPv4 and the IPv6 address at which a host can be reached from outside ([QUIC address discovery](https://datatracker.ietf.org/doc/draft-ietf-quic-address-discovery/)). A public host publishes them as `address/<host>`, and so does every host while there is no configuration, since the first deployment makes DNS records with them (RFC 0002). The records of an app and of a module have the addresses of all public hosts, so they follow a change of an address.

The daemon learns from its system whether its own host is public, as the firewall of the host does. The log has a configuration before the hosts have switched to it, so there is a time in between:

- A host that becomes public publishes its addresses, and accepts a connection from outside once it has switched. Its daemon then starts again, and orders the certificates.
- A host that is no longer public accepts connections from outside until it has switched, and answers them with the new configuration.
- A host that can't switch remains what it was.

> `r[address.public]` A host whose system is not public MUST NOT accept a connection from outside the locket.

### The proxy

Each host accepts HTTP at the loopback address, at port 80. A public host accepts HTTP and HTTPS at all its addresses, and redirects requests from outside by HTTP to HTTPS. Its own programs use the same port 80 by the loopback address. If another program has a port, the host logs an error and tries again every 5 s, and it answers at the other ports in the meantime. Its daemon does not end, since the next deployment, which can correct this, needs it.

The ports 80 and 443 of a public host belong to the proxy alone, and a service has any other port.

The proxy chooses the app by the longest address that is a prefix of the URL in whole segments, and passes the request to a connected host of the app: itself, if it is one of them, and otherwise the first one. The request travels as HTTP/1.1 over a stream of the connection between the two hosts (RFC 0001), which remains open. The other host accepts it only from the hosts in the configuration, and does not pass it on. If no host of the app is connected, the status is 503, and if the other host does not answer, 502.

A service of a module has an address like an app, and answers at a port of the loopback address of its host. The proxy sets `X-Forwarded-For` to the IP address of the visitor and `X-Forwarded-Proto` to `https` or `http`, in place of what the visitor has sent, and removes `Connection`, which concerns one connection only. Behind Cloudflare (RFC 0002), this address is one of Cloudflare's, and that of the visitor is in `CF-Connecting-IP`. Otherwise the service receives the request unchanged, with a body of any size.

A service can accept a WebSocket. After the status 101, each host on the way passes on the bytes in both directions, until a side ends the connection. The proxy passes on no other upgrade, such as `h2c`, since the visitor could then send requests that the proxy does not see. An app answers a request for a WebSocket like every other one.

An app receives the method, the URL, the body, and of the headers only `Content-Encoding`, `Content-Type`, `Range`, and those whose names begin with `Accept` or `If-`. None of them identifies the visitor.

The host that runs the app reads the whole body into memory, where it also has the log. A body has at most 10 MiB. The host that the visitor reaches does not store the body, and passes it on while it arrives.

The log is in the same process, and these limits leave it files and memory:

| Limit | Value | Reason |
|---|---|---|
| connections of visitors | 1,024 | A game with some hundred players, each with a WebSocket and a few other connections of the browser. A further visitor waits until a connection ends. |
| open files | 8,192 | A visitor of a service on the same host takes two. |
| streams of a connection between two hosts | 2,048 | More than the visitors, so the log, which uses the same connection, does not wait for them. |
| TLS handshake | 30 s | |
| head of a request | 30 s, 64 KiB | The time also ends a connection that waits for its next request. |
| time until a silent visitor is asked whether it is there | 60 s | By TCP keepalive, and then every 10 s. A visitor that is gone has no connection after 2.5 min, or after about 15 min if it has not received everything. |
| bodies of requests to apps | 128 MiB together | A further request with a body waits. |

A connection has no limit for its whole duration, and a WebSocket remains open while nothing is sent. It ends when its visitor or the host of its service is gone, and when the public host restarts its daemon.

A website that a person visits can make the browser send requests to an address below `localhost`. The browser states the origin of such a request in `Sec-Fetch-Site` or `Origin`, and the proxy rejects it with the status 403.

> `r[proxy.match]` A request MUST reach the app with the longest matching address, or be answered with the status 404 if there is none.
>
> `r[proxy.headers]` An app MUST NOT receive the address of the visitor, or another header than these.
>
> `r[proxy.visitor]` A service MUST NOT receive an `X-Forwarded-For` or `X-Forwarded-Proto` that the visitor has sent.
>
> `r[proxy.upgrade]` A WebSocket between a visitor and a service MUST remain open until a side ends it or is gone, and MUST then end for both.
>
> `r[proxy.limit]` A request to an app whose body is larger than 10 MiB MUST be answered with the status 413. A host MUST NOT have more than 1,024 connections of visitors at a time. It MUST end one on which a TLS handshake or the head of a request takes more than 30 s, or whose visitor is gone.
>
> `r[proxy.private]` A request from outside the locket MUST NOT reach an app whose address is below `localhost`.
>
> `r[proxy.same-origin]` A request to an address below `localhost` MUST be rejected if `Sec-Fetch-Site` is present and neither `same-origin` nor `none`, or if `Origin` is present and is not the origin of the URL.

### Services with their own certificate

A visitor names the domain in the first message of TLS, the `ClientHello`. If the address of the domain is that of a service with its own certificate, the proxy passes on this message and all following bytes unread, to this host or to another one, whatever protocol the visitor offers. So the service can answer the challenge `tls-alpn-01` by itself. Its address is a whole domain, which no other address can be below, and `locket deploy` rejects another one. At port 80, a request to the domain is redirected to HTTPS.

The service sees a connection from 127.0.0.1, but it needs the address of the visitor, for example to block one that guesses passwords. So every connection begins with a header of the [PROXY protocol](https://www.haproxy.org/download/3.3/doc/proxy-protocol.txt), version 2, which servers such as nginx, HAProxy, Caddy, Stalwart, Postfix and Dovecot read. The host that the visitor reaches writes it, and passes it on to the host of the service. Whoever can send such a header can state any address, so the service must accept it at this port only, and only from 127.0.0.1. A service that cannot read it has a plain port, and the proxy ends TLS for it.

The DNS record of such an address is not `proxied` (RFC 0002), since Cloudflare would end TLS.

> `r[proxy.tls]` A connection to port 443 whose `ClientHello` has the domain of a service with its own certificate MUST reach this service with every byte that the visitor has sent, after a PROXY header with the address of the visitor. A connection that does not begin with a `ClientHello`, such as one with a PROXY header of the visitor, MUST NOT reach it. One with an unknown domain or none MUST be refused.

### Certificates

A public host obtains a certificate for the name of each other public address by ACME with the challenge `http-01`, which also passes a proxy that a provider places before the host. The certificates and the key of the account are in a directory of the host. It is a cache: a host that loses it orders again.

A module whose service needs a certificate for another port, such as that of IMAP, can also use [`security.acme`](https://nixos.org/manual/nixos/stable/#module-security-acme) of NixOS with its default webroot, `/var/lib/acme/acme-challenge`. The proxy answers a challenge from this directory if it contains the token.

An order that fails is repeated after 1 s and then after twice the previous interval, up to 4.5 h, and from 1 s again when the host restarts; the records of a name should therefore exist before its address, since an authority limits the failures in an hour.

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
- After a restart, a host answers no request until it has read the log, and no challenge for the certificate of a module either.
- A name is reachable by IPv4 only if a public host has an IPv4 address.
- With several public hosts, a certificate authority can ask one host for the challenge of another, which fails.
- A host that disappears without closing its connections, for example because it sleeps, seems connected for up to 90 s. A request to one of its apps waits for up to 10 s, and is then answered with the status 502.
- An observer between a host and a relay of the locket sees the endpoint IDs, and can use the relay with the token. A host that was removed can use it too. Neither can read the packets.
- Whoever knows the endpoint ID of a machine at a cloud can look up its address.
- A new release of Locket, and a change of `public`, restart the daemon of a host, which ends every WebSocket and login there.
- One visitor can occupy all 1,024 connections for as long as it is there. The host then answers nobody else, and its log continues.
- An app cannot recognize a visitor, and cannot verify a request that is signed in a header, such as a webhook.
- A link on a website to an address below `localhost` does not work, since the browser marks it like any other request of the site.
- An app can't accept a WebSocket, since it answers with a whole response.
- A service that cannot read the PROXY protocol cannot end TLS itself, for example to check certificates of its visitors.

## Rationale and alternatives

**Why `public`, and not an IP address?** A host can determine its address. It cannot determine whether the user wants strangers to connect.

**Why no option `proxy`?** A proxy needs a public host, and a public host needs a proxy. The option could contradict the other fact.

**Why both IPv4 and IPv6?** In 2026, about half of the users of Google connect by IPv6 ([APNIC](https://blog.apnic.net/2026/04/28/google-hits-50-ipv6)). Nobody writes the addresses, so the second costs nothing.

**Why not `security.acme` of NixOS for the addresses of apps?** Its certificates are part of the system, so a new address would need a switch.

**Why does the rule for origins not apply to public addresses?** It prevents that a website uses what a visitor may do and it may not. Every visitor of a public address may do the same, so the rule would only reject requests that are permitted, such as those of a form on another site. It has to apply where a visitor is recognized.

**Why `tls = <port>`, and not `{ port = <port>; tls = true; }`?** A service has one port, which speaks HTTP or TLS. The proxy ends TLS for all others, so `tls = true` could be read as the opposite of what it does.

**Why does a service with its own certificate always receive a PROXY header?** With an option, a service whose module does not set it would take every visitor for a program of its host, which many servers trust. A service that does not expect the header accepts no connection, which is noticed at once.

**Why does the relay have no name?** A name needs a DNS record and a certificate, and with several public hosts it does not say which of them a host is connected to.

**Why is the relay not a service of its own?** It would need the token in its configuration, which Nix does not know.

## Prior art

- [Caddy](https://caddyserver.com/docs/automatic-https): a site is a name, and HTTPS follows.
- [RFC 6761](https://www.rfc-editor.org/rfc/rfc6761#section-6.3): names below `localhost` resolve to the own host.

## Unresolved questions

1. Whether several public hosts answer a name at the same time, or one after the other.
2. Whether every private app is reachable from every host, or only from the hosts whose users may use it.
