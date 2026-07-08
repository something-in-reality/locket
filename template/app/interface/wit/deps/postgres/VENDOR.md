spin:postgres@4.2.0
source:  https://github.com/spinframework/spin (wit/deps/spin-postgres@4.2.0)
tag:     v4.0.2  (commit bfc7543b21b6edda13286caea9f3f8e623125108, vendored 2026-07-08)
files:   postgres.wit  (types verbatim; surface deviates, below)

Deviation: `connection-builder` (set-ca-root) is omitted. It is transport configuration, and
transport is the host's business under credentials-as-capability: `open(address)` takes a role
noun ("read"/"write"), never a location, so the guest has nothing to configure. Everything else
is vendored and hosted in full — the sync trio and the 0.3-ABI async trio
(open-async/query-async/execute-async).
