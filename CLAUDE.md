# belmont

The 012 deploy plane: `palm` (the tool: manifest → resolve → lock → deploy), `palmd` (the pull daemon), `irohd`
(the network floor). One library, thin binaries. `~/infra` is the data repo palm reads; palm and irohd share no
code — the key and the lock are the only contracts that cross a host boundary.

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

## Gates

`nix flake check` is the single gate before any commit: fmt (rust + nix via treefmt), clippy `-D warnings`,
nextest, and the VM integration tests. Commits are brief and technical; commit at checkpoints, push before
anything risky.

## Gotchas

- A git flake's `inputs.self` excludes untracked files — `git add` new files before `nix flake check`, or the
  check runs against a tree without them.
- `nix store add` inside the tool sandbox writes to an overlay the nix daemon cannot see; palm (and anything
  else that stages store paths) must run unsandboxed.

## Hard rule

Never run an activation that could break SSH to dev-vm (this box) unless belmont, infra, and fable-context are
pushed and the operator has confirmed. Losing this box loses the session.
