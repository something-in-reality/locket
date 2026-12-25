# Write an app

An app is a WebAssembly component that answers HTTP: it exports `wasi:http/handler`, of WASI 0.3. Nothing in it is
Locket's, so any other WASI host serves it too.

## Create it

In the directory that has your `locket.nix`:

```console
$ locket new app site
```

This writes `site/`:

| File | Contents |
|---|---|
| `src/lib.rs` | The code, which answers each request with a greeting |
| `world.wit` | What the app may call, and what it answers |
| `flake.nix` | Its settings, its topics and its memory |

## Deploy it

The app is an input of your `flake.nix`. `follows` builds it with the toolchain of your release of Locket:

```nix
inputs.site = {
  url = "path:./site";
  inputs.locket.follows = "locket";
};
```

`locket.nix` says where it runs and what it serves:

```nix
apps.site = {
  hosts = [ "server" ];
  hostnames = [ "example.org" ];
};
```

`locket deploy` builds it into the system of each of its hosts. If the host returns to its previous system, the app
returns to its previous version with it.

## Try it without Locket

The first command builds the app, and the second serves it at `http://localhost:8080`:

```console
$ nix build ./site
$ wasmtime serve --env greeting=hello result/component.wasm
```

## What an app may do

An app calls the interfaces that its `world.wit` imports, and nothing else.

| Import | What it gives |
|---|---|
| `wasi:http/client` | Any site over HTTPS, but no local address |
| `wasi:sockets` | The network of the app's host, as for a database that runs there |
| `wasi:filesystem` | A folder of the app's own. An app that has hostnames too then runs on one host |
| `locket:database/{read, write}` | Its own topics in the log of events |
| `locket:key/derive` | A secret that Locket derives for it, the same at each call |
| `locket:key/open` | The secrets that `locket.nix` gives it, as [Secrets](secrets.md) shows |

`locket deploy` names an app that begins to open sockets or to run programs as `root`, before it asks you.

The app's flake sets nothing else of a host. If the app needs a service of the system, such as PostgreSQL, write a
NixOS module for that, and list it in `modules` of the host. An app from another repository can bring the module along,
and you list it beside your own:

```nix
hosts.server.modules = [ ./modules/base inputs.site.nixosModules.default ];
```

That module is NixOS configuration like any other, so it can do anything on the host.
