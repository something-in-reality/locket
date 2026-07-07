# network

The network floor (the `012-network` binary): one iroh endpoint per host, a static roster from the
committed lock, and tunnels that carry loopback services — sshd, the log, the cache, the database — over
the mesh.
Discovers nothing; every peer and relay is a rendered fact. Shares no code with palm: the key and the
lock are the only contracts that cross a host boundary.
