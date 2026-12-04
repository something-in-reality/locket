# app-template

A component of standard WASI worlds, built for `wasm32-wasip3`, which exports `wasi:http/handler`
and answers `src/index.html` at `/`. It depends on nothing of locket: any host that implements its
imports runs it.

- `nix build` writes `result/component.wasm`, once `cargo test` passes on this machine's target.
- `src/lib.rs` is the component; `wit/world.wit` its imports beside WASI 0.3, vendored in
  `wit/deps/`.
- A locket's host runs it from a part whose input is this flake:

```nix
{
  inputs.app-template = "github:<owner>/app-template";
  nixos = { inputs, pkgs, ... }: {
    locket.runner.apps.app-template = {
      component = "${inputs.app-template.packages.${pkgs.stdenv.hostPlatform.system}.default}/component.wasm";
      ingress = [ "app-template.example.com" ];
    };
  };
}
```

| A component that | Uses | Which the runner backs with |
|---|---|---|
| Serves HTTP | exports `wasi:http/handler` | Each name of its `ingress`, a new instance per request |
| Keeps state | imports `wasi:keyvalue/{store, atomics, batch}@0.2.0-draft` | The log: bucket `b` of app `a` is the table of topic `a/b`, `""` of `a/default`; bucket `p/b` is topic `p/b`, read-only, where its `read` holds `p` |
| Reacts to state | exports `wasi:keyvalue/watcher@0.2.0-draft` | Each entry of the buckets it `watch`es, in order, one at a time |
| Keeps files | imports `wasi:blobstore@0.2.0-draft` | Container `c` of app `a` is the table of topic `a/blobs/c`, each object's content in the blob store |
| Reads settings and secrets | imports `wasi:config/store@0.2.0-rc.1` | Its `config`, and its `secrets` |
| Logs | `wasi:cli`'s stdout and stderr | Lines to the journal with the field `app` |
| Calls out | imports `wasi:http/client`, `wasi:sockets` | Linked only where its `outgoing` holds `http`, `sockets` |

A host's build refuses a component that imports anything else, imports what its `outgoing` does
not grant, or lacks the export its `ingress` or `watch` needs.
