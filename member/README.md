# member

The member daemon (the `012-member` binary): one iroh endpoint per member, a static roster from the
committed lock, and tunnels that carry loopback services — sshd, the log, the database — over the
mesh. The endpoint id is the member's only runtime identity: the daemon loads its key, finds itself
in the roster by endpoint, and takes its name from there — no hostname anywhere.
Discovers nothing; every member and relay is a rendered fact. Shares no code with palm: the key and
the lock are the only contracts that cross a host boundary.
