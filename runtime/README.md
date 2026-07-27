# runtime

The data-plane host, once, seated twice: the member daemon applies apps to the log (consume
→ handle → commit-on-Ok), `012-replay` applies the same host to fixture tapes and writes the
transcript the app commits as its contract. Same linker, grants, retry/park policy, and
deterministic floor (deterministic-wasi-ctx + trap clocks) in both seats — replay tests the
production host, not a mirror.

An app is a function: `handle: event → effects`. The host owns the loop, the offsets, and
every capability behind the world's imports — wasi:messaging producer (topic grants) and
spin:postgres (role nouns, credentials host-side). The manifest (`app.toml`) declares the
irreducible facts; build.rs derives the rest; the harness enforces both directions, delivers
every event twice to gate idempotence, and executes SQL against an ephemeral postgres running
the app's schema.

Modules: `host` (wasmtime, one linker, the floor, and `Source` — where an app's bytes come
from), `host/messaging` + `host/database` (the capability implementations; the database
connector speaks postgres over one iroh stream to the database member), `consume` (the loop:
retry, park-on-poison), `manifest`, `replay` (the `012-replay` binary) + `harness/` (the
second seat: fixtures, transcript, ephemeral postgres).
