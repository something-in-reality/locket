# belmont

The 012 platform: `palm` (author & release — manifest → resolve → lock → push, the one trigger;
each member pulls Deploy facts off the log and converges its host), `member` (the member daemon:
the iroh mesh),
`event-log` (the iggy log client), `runtime` (the wasmtime app host), `wit/` (vendored interfaces),
`template/` (the app scaffold `palm new` stamps). `~/infra` is the data repo palm reads; palm and
member share no code — the key and the lock are the only contracts that cross a host boundary.

Design authority lives in `~/docs/transcripts/` and its rulings, not in this file's history.
Invariants and the app grammar are under active design (transcripts/001): treat prior claims of
"invariant" or "standing rule" as unratified until the definition document exists. Standard
terminology always (Unix, Nix, Rust, event sourcing); coin nothing new. Every new concept —
interface, grammar word, provider resource, credential, policy — needs dyl's sign-off before it
lands; implementation behind ratified interfaces is Claude's, freely. No temporary solutions:
design the long-term thing, then build it once.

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
names. State facts mathematically ("apps are functions"), not as metaphor.

## Gates

Two tiers. The inner loop is cargo, incremental and warm: `cargo clippy --workspace -- -D warnings`
+ `cargo nextest run` + `nix fmt` before each commit. The landing gate is `nix flake check`
(hermetic) — once per landing, before any push; never per-commit.

Always build through `nix develop` (sccache). One build process at a time on dev (5 cores):
cap cargo with `-j 3` and nix with `--max-jobs 2 --cores 2` — concurrent builds have crashed
the box. Heavy or foreign-arch builds go to a remote builder (`nix build --store ssh-ng://…
--eval-store auto`), never emulated locally.

## Deploys

Deploys are routine — run them as needed, repos pushed first. The operator holds native SSH to
dev independent of the mesh; the `ssh` feature in infra carries it and must not be removed.
