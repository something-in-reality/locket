# runtime

The data-plane host: the loop that applies an app to the log (consume → handle →
commit-on-Ok), and the linker, grants, retry/park policy and deterministic floor
(deterministic-wasi-ctx + trap clocks) it runs under. `belmont-replay` is the only caller
built — it applies that host to committed fixtures and writes the transcript the app commits
as its contract. Nothing places an app on a member yet: `member` links this crate for
`host::database::ALPN`, to serve the database bridge at its home, and nothing else.

An app is a function: `handle: event → effects`. The host owns the loop, the offsets, and
every capability behind the world's imports — wasi:messaging producer (topic grants) and
spin:postgres (role nouns, credentials host-side). The manifest (`app.toml`) declares the
irreducible facts; build.rs derives the rest; the harness enforces both directions, delivers
every event twice to gate idempotence, and executes SQL against an ephemeral postgres running
the app's schema.

Modules: `host` (wasmtime, one linker, the floor, the grant boundary),
`host/messaging` + `host/database` (the capability implementations; the database
connector speaks postgres over one iroh stream to the database member), `consume` (the loop:
retry, park-on-poison), `manifest`, `replay` (the `belmont-replay` binary) + `harness/` (the
what belmont-replay runs: fixtures, transcript, ephemeral postgres).
