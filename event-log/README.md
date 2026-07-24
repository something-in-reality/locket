# event-log

The log client — a thin front over Iggy, the one write path. The broker runs loopback-bound on the
`log` host, whose member daemon bridges the log ALPN to it; the log host itself speaks that loopback
socket, every other member speaks the same iggy wire across the mesh (`Log::open_mesh`). Payloads
are protobuf, named by `content_type`; a consumer is a position in the sequence.
