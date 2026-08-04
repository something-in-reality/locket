# palm

One direction: manifest → resolve → lock → push. One library; `cli/` (the `palm` binary) is its
thin binary, and the host daemon links it for the converge semantics. Identity is the `identity`
crate's: every verb takes the root seed and mints the cluster it names.

## The map

Modules in dependency order — each uses only those above it.

| module | one job |
|---|---|
| `manifest` | the `cluster.toml` grammar — validated newtypes, parse-don't-validate |
| `tree` | the data repo's three roots on disk: selections and file placements |
| `check` | seedless validation: the declaration, the tree and the committed lock agree |
| `resolve` | the reader: walk the repo, validate, render the lock |
| `secrets` | `.secret` files: age-sealed to endpoint ids at rest, validated at apply |
| `cloud` | cloud resources rendered to OpenTofu and applied |
| `dial` | palm's one entry into the network: the log, over the mesh |
| `repo` | the data repo's git edge — remote main is truth |
| `apply` | author the lock, validate, commit, converge the cloud, push |
| `build` | one host's disk image: UKI, credential, layout, pool |
| `status` | fold the status topic into the latest outcome per host |

## The verbs

Author (`secret`, `check`, `update`), ship (`apply`, `build`), operate (`status`),
maintain (`rotate`). Each verb's contract is its `--help`.
