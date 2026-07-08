# belmont

The 012 platform: `palm` (manifest → resolve → lock → deploy), `palm-daemon` (the pull daemon and
builder), `network` (the mesh floor), `runtime` (the data-plane host: `012-runtime` serves apps from
the log, `012-replay` serves them from fixture tapes — one host, two seats), `render` (the surface
floor, prototype), `wit/` (the interface home: vendored packages + `belmont:object`), `template/`
(the app scaffold `palm new` stamps). `~/infra` is the data repo palm reads; palm and network share
no code — the key and the lock are the only contracts that cross a host boundary.

Two invariants score every change: **correctness is a replay** (apps are functions over the log;
the deterministic floor makes replay exact; the transcript is the contract) and **authority is a
derivation** (one seed, HKDF leaves, capability = WIT import; nothing key-shaped stored or
declared). A proposal that makes something unreplayable or stores something derivable is wrong.

## The grain

Collapse complexity, dissolve concepts, delete code. Deep modules, narrow interfaces; make invalid
states unrepresentable; one name per thing. One path beats two ("1 >>> 2"). Vendor the protocol,
own the policy: build directly on the crate's intended API (iroh, iggy, wasmtime, crane); sit one
layer down only when its model contradicts ours, with the contract difference written at the seam.
Vendor standard WIT verbatim; coin one only where no standard exists, built for deletion.

## Standing rules

- Truth is split: repos + lock carry spatial truth (what exists, where it runs); the log carries
  temporal truth (what happened, which version is current). Server state is the only durable
  position; clients are folds over it — never cache authority.
- A capability lands only with a tape representation: if an effect cannot appear in a transcript,
  the host cannot grant it. A capability not exercised by a template fixture does not exist.
- Scale by topic granularity (shard by entity), never by partitions — one ordered sequence per
  topic is what makes replay a fold.
- Apps: consumers may start before producers; commit offsets only after effects; effects are
  idempotent (the replay gate delivers every event twice to prove it); park loudly on poison,
  never skip. The plane's instruction topics warn-and-commit instead — undecodable instructions
  must not wedge a daemon.
- Tests in three layers: pure (cargo test), replay (the fixture harness — no VM, deterministic),
  plane (build/deploy/enroll machinery — the only layer that ever needs a VM).

## Comments

A comment earns its place only by saying what the code cannot:

- Module docs (`//!`): 1–3 lines — the module's one job and its place in the pipeline.
- Item docs: only for exported items whose contract isn't evident from name + signature.
- Inline: only a non-obvious why — an invariant, a constraint from outside the code.

Never: restating the type, implementation details on definitions, decision history, negated
alternatives, hedging, narration. Delete stale comments on sight.

## Names

Role over implementation: `log`, `cache`, `database`, `builder`, `network` — never iggy, attic,
postgres, iroh. Units and binaries carry the `012-` prefix; crates and WIT packages keep plain
names (identifiers can't start with a digit). Coin a word only when it is truly ours (`palm`);
otherwise standard unix vocabulary. State facts mathematically ("apps are functions"), not as
metaphor.

## Gates

Two tiers. The inner loop is cargo, incremental and warm: `cargo clippy --workspace -- -D warnings`
+ `cargo nextest run` + `nix fmt` before each commit. The landing gate is `nix flake check`
(hermetic: treefmt, clippy, nextest, wit-resolve, wit-template-drift, template-replay) — once per
landing, before any push; never per-commit.

Always build through `nix develop` — the shell carries sccache, one warm compiler cache under
every checkout. Worktrees keep their own `target/`; never share a `CARGO_TARGET_DIR` (cargo's
build lock serializes concurrent agents). Prefer targeted `-p <crate>` gates in fresh worktrees,
and `git+file://` flake refs over `path:` (a `path:` ref copies `target/` into the store). After a
landing, `nix run .#push-deps` sends crane's dep artifacts to the 012 cache so fresh checkouts
substitute them.

## Deploys

Deploys are routine — run them as needed, repos pushed first. The operator holds native SSH to dev
independent of the mesh; the `ssh` feature in infra carries it and must not be removed (noted
there).
