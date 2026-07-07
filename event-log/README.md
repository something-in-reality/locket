# event-log

The log client — a thin front over Iggy, the one write path. Every host reads and writes the log at
`127.0.0.1:8012`; the broker runs on the `log` host and the network daemon carries it everywhere else.
Payloads are protobuf, named by `content_type`; a consumer is a position in the sequence. Nothing here
networks beyond loopback.
