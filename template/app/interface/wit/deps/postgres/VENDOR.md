spin:postgres@4.2.0
source:  https://github.com/spinframework/spin (wit/deps/spin-postgres@4.2.0)
tag:     v4.0.2  (commit bfc7543b21b6edda13286caea9f3f8e623125108, vendored 2026-07-08)
files:   postgres.wit  (types verbatim; surface trimmed, below)

Deviation: only the sync trio — connection.open/query/execute — is vendored. The *-async
functions use the component-model 0.3 ABI the p2 host doesn't carry, and connection-builder
(set-ca-root) is transport configuration, which is the host's business: `open(address)` takes
a role noun ("read"/"write"), never a location, so the guest has nothing to configure.
Re-vendor the full surface at the 0.3 re-vendor.
