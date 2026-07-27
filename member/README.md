# member

The member daemon (the `012-member` binary): one program owning the member — the iroh endpoint, its
router, and every role the lock hands this host. Serves ssh and the deliver protocol on every member,
bridges the log and database servers onto their ALPNs at their home hosts (no loopback carry
anywhere else), hosts the apps the lock places here, consumes deploy instructions and switches the
system, builds on the builder host. The store module is the bytes half of the floor: a blob store
every member serves on the mesh, an index folded from the log's closure facts (recovery is replay),
and the loopback binary cache nix realises through — the builder ingests each closure's NARs
and publishes the facts; a nar miss reads through the mesh from the builder. `--enroll` is its
first-boot mode, alive only in a stamped image: it reads the medium off the kernel cmdline, writes
the identity it names, blanks the medium out of the UKI, then realises and switches into the closure
the medium names — the seed never comes here, and the log is not touched. The endpoint id is the
member's only runtime identity: the daemon loads its key, finds itself in the roster by endpoint, and
takes its name from there — no hostname anywhere. Discovers nothing; every member and relay is a
rendered fact. Links palm for the converge-plane semantics and runtime for the app host.
