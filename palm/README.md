# palm

The release pipeline, one direction: manifest → resolve → lock → push. One library; `cli/` (the `palm`
binary) is its thin binary, and the host daemon links it for the converge semantics.

## The map

Groups in dependency order — each uses only groups above it.

| module | one job |
|---|---|
| **`lock/`** | **manifest in, lock out — the pure core** |
| `lock::manifest` | the `cluster.toml` grammar — validated newtypes, parse-don't-validate |
| `lock::resolve` | the one reader: walk the data repo, validate, resolve the lock |
| `lock` (root) | the artifact nix consumes: facts plus a pin, generated and committed |
| **`seed/`** | **the seed, its keys, its secrets** |
| `seed::identity` | one seed → per-host roots → per-protocol keys (HKDF); hosts do no crypto |
| `seed::secret` | `.secret` files: age-sealed at rest, opened by palm at push |
| `seed::rotate` | reseal every secret and re-lock every cluster under a new seed |
| **`repo/`** | **remote main is truth** |
| `repo::remote` | the local clone is a pointer, never a source of bytes |
| `repo::push` | the release sequence: re-author, commit, push, publish the Build fact, deliver secrets |
| **`converge/`** | **build, deliver, switch** |
| `converge::nix` | the store edge: build closures, pin the feature tree |
| `converge::build` | remote main into a resolved cluster: the rev is the only source |
| `converge::image` | `palm image`: the disk a machine boots, generic or content-addressed |
| `converge::activate` | the machine edge: switch to a built closure |
| `converge::stamp` | one host's medium into the image's cmdline region |
| `converge::cloud` | cloud resources rendered to OpenTofu and applied |
| `converge::protocol` | the deploy wire: Build / Deploy / Status / PathInfo |
| `converge::deliver` | secrets resealed per host and pushed over the deliver protocol |
| `converge::operator` | the operator principal: a least-privilege broker reader, provisioned at push |
| `converge::roles` | which host holds each role, its state paths and its derived credential |
| `converge::status` | fold the status topic into the latest outcome per host |
| **`mesh/`** | **dial, bridge, the medium** |
| `mesh` (root) | palm's iroh edge: bind an endpoint, dial a peer |
| `mesh::enroll` | the medium: what a host enrols holding, as a content-addressed blob |
| `mesh::ssh` | the stdio bridge behind `ssh -o ProxyCommand` |
| `proc` | subprocess plumbing: run to completion, bail on nonzero |

## The verbs

Author (`new`, `secret`, `check`), ship (`push`, `image`), operate (`ssh`, `status`),
maintain (`rotate`). Each verb's contract is its `--help`.
