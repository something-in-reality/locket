- Feature Name: `addresses`
- Start Date: 2026-12-27
- Status: Draft

# RFC 0003: Addresses

## Summary

An app states the name at which it can be reached, and a host states that strangers may connect to it. From these two facts, Locket derives the DNS records, the certificates, the proxy and the relay.

## Motivation

Hosts find each other by their keys, so a locket needs no IP addresses, names or ports inside. A visitor with a browser has no key. The visitor asks DNS for a name, connects to an IP address, and expects a certificate for the name. The present configuration states the host of the proxy, the host of the relay, and records. All of them follow from which host is public.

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
- A module that provides a service of its own, such as mail, opens its ports as in any NixOS module and states its records.

```text
error: app `blog` has the address `example.org`, and no host is public: set `public = true` on a host
error: the apps `blog` and `shop` have the address `example.org`: change one of them
```

## Reference-level explanation

### Public hosts

iroh determines the IPv4 and the IPv6 address at which a host can be reached from outside ([QUIC address discovery](https://datatracker.ietf.org/doc/draft-ietf-quic-address-discovery/)). A public host publishes them as `address/<host>`. The records of an app and of a module have the addresses of all public hosts, so they follow a change of an address.

> `r[address.public]` A host that is not public MUST NOT accept a connection from outside the locket.

### The proxy

Each public host accepts HTTP and HTTPS. It chooses the app by the longest address that is a prefix of the URL in whole segments, and passes the request to a connected host of the app: itself, if it is one of them, and otherwise the first one. The request travels over a stream of the connection between the two hosts, as HTTP/1.1.

> `r[proxy.match]` A request MUST reach the app with the longest matching address, or be answered with the status 404.
>
> `r[proxy.origin]` An app MUST receive the address of the visitor in `Forwarded`, and the proxy MUST remove such a header that the visitor sent.
>
> `r[proxy.private]` A request from outside the locket MUST NOT reach an app whose address is below `localhost`.

### Certificates

The proxy obtains a certificate for each public name by ACME with the challenge `tls-alpn-01`, which needs no other port and no DNS. The key of the ACME account and the keys of the certificates are derived from the locket's key. `locket deploy` encrypts them for the public hosts, like secrets. A certificate is published as `certificate/<name>`, so that every public host has it, and a module can use it at `/run/certificates/<name>`.

> `r[certificate.renewed]` A certificate MUST be renewed when a third of its lifetime remains.

### The relay

Two hosts that cannot connect to each other directly use a relay, which forwards encrypted packets. Each public host is a relay for the hosts of the locket and for nobody else. Without a public host, the hosts use the public relays of iroh.

> `r[relay.members]` A relay MUST accept only the hosts of the locket and the holders of its key.

## Drawbacks

- A site is not reachable while no public host is online.
- A name is reachable by IPv4 only if a public host has an IPv4 address.

## Rationale and alternatives

**Why `public`, and not an IP address?** A host can determine its address. It cannot determine whether the user wants strangers to connect.

**Why no options `proxy` and `relay`?** Both need a public host, and a public host needs both. Two options could contradict the third fact.

**Why both IPv4 and IPv6?** In 2026, about half of the users of Google connect by IPv6 ([APNIC](https://blog.apnic.net/2026/04/28/google-hits-50-ipv6)). Nobody writes the addresses, so the second costs nothing.

**Why not `security.acme` of NixOS?** Its certificates belong to one host. With `tls-alpn-01`, the challenge must be answered by the process that has port 443, which is the proxy.

## Prior art

- [Caddy](https://caddyserver.com/docs/automatic-https): a site is a name, and HTTPS follows.
- [Tailscale](https://tailscale.com/kb/1232/derp-servers): relays that see encrypted packets only.
- [RFC 6761](https://www.rfc-editor.org/rfc/rfc6761#section-6.3): names below `localhost` resolve to the own host.

## Unresolved questions

1. Whether several public hosts answer a name at the same time, or one after the other. ACME challenges reach any of them.
2. Whether every private app is reachable from every host, or only from the hosts whose users may use it.
3. Which present mechanism of the mail module needs a certificate before the proxy has one.
