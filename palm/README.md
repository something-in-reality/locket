# palm

The deploy pipeline, one direction: manifest → resolve → lock → deploy. One library; `cli/` (the `palm`
binary) and `daemon/` (`012-palm-daemon`, the pull daemon) are its thin binaries.

## The map

| module | one job |
|---|---|
| `manifest` | the `cluster.toml` grammar — validated newtypes, parse-don't-validate |
| `resolve` | the one reader: walk the data repo, validate, resolve the lock |
| `lock` | the artifact nix consumes: facts plus a pin, generated and committed |
| `identity` | one seed → per-host roots → per-protocol keys (HKDF); hosts do no crypto |
| `secret` | `.secret` files: age-sealed at rest, opened by palm at deploy |
| `rotate` | reseal every secret and re-lock every cluster under a new seed |
| `remote` | remote main is truth: the local clone is a pointer, never a source of bytes |
| `push` | the repo's quasi-CI: prove the lock fresh, validate every cluster, push |
| `nix` | the store edge: build closures, pin the feature tree |
| `cache` | the cluster cache: derived credentials, the ensure step, HTTP push |
| `deploy` | the per-host drive: build, deliver, switch, publish |
| `activate` | the machine edge: deliver root-owned material, switch to a closure |
| `cloud` | cloud resources rendered to OpenTofu and applied |
| `protocol` | the deploy-plane wire: Build / Deploy / Status |
| `mesh` | palm's iroh edge: bind an endpoint, dial a peer |
| `enroll` | provision a host: identity and closure #1 over one stream |
| `ssh` | the stdio bridge behind `ssh -o ProxyCommand` |
| `proc` | private subprocess plumbing |

## The verbs

Author (`lock`, `secret`, `check`), ship (`push`, `build`, `deploy`), operate (`enroll`, `ssh`),
maintain (`rotate`). Each verb's contract is its `--help`.
