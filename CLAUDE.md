# belmont

The 012 deploy plane: `palm` (the tool: manifest → resolve → lock → deploy), `palm-daemon` (the pull daemon),
`network` (the network floor), `render` (the surface floor: an app exports a scene, the host presents). One
library, thin binaries. `~/infra` is the data repo palm reads; palm and network share no code — the key and the
lock are the only contracts that cross a host boundary.

## The grain

Collapse complexity, dissolve concepts, delete code. Deep modules, narrow interfaces; make invalid states
unrepresentable; one name per thing. One path beats two ("1 >>> 2"): a second mechanism is a second branch in the
reader's head. Reach for the S-tier crate (dtolnay/burntsushi quality) that deletes bespoke code; vendor standard
interfaces (wasi:*), never coin a 012 one.

## Comments

A comment earns its place only by saying what the code cannot:

- Module docs (`//!`): 1–3 lines — the module's one job and its place in the pipeline. Nothing else.
- Item docs: only for exported items whose contract isn't evident from name + signature, and only the contract.
- Inline: only for a non-obvious *why* (an invariant, a constraint from outside the code).

Never: restating the type ("a closed set" on an enum), implementation details on definitions, decision history,
negated alternatives, hedging, narration. If code needs a comment to be understood, rename or restructure first.
Delete stale comments on sight — inherited comment style in this codebase is not precedent.

## Names

Role over implementation: the grammar says `log`, `cache`, `database`, `builder`, `network` — never
iggy, attic, postgres, iroh. Units and binaries carry the `012-` prefix (`012-network`,
`012-palm-daemon`); crates keep plain names. Coin a word only when it is truly ours (`palm`); otherwise
standard unix vocabulary.

## Gates

Two tiers. The inner loop is cargo, incremental and warm: `cargo clippy --workspace -- -D warnings` +
`cargo nextest run` + `nix fmt` before each commit. The landing gate is `nix flake check` (hermetic:
treefmt, clippy, nextest, the seam checks) — run once per landing, before any push. Never per-commit:
it cold-builds the workspace and starves the disk. Commits are brief and technical; commit at
checkpoints, push before anything risky.

Always build through `nix develop` — the shell carries sccache, the one warm compiler cache shared
by every checkout. Worktrees keep their own `target/`; never share a `CARGO_TARGET_DIR` (cargo's
build lock serializes concurrent agents). Prefer targeted `-p <crate>` gates in fresh worktrees, and
`git+file://` flake refs over `path:` (a `path:` ref copies `target/` into the store).

## Deploys

Deploys are routine — run them as needed, repos pushed first. The operator holds native SSH to dev
independent of the mesh; the `ssh` feature in infra carries it and must not be removed (noted there).
