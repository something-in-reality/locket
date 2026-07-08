spin:postgres@4.2.0
source:  https://github.com/spinframework/spin (wit/deps/spin-postgres@4.2.0)
tag:     v4.0.2  (commit bfc7543b21b6edda13286caea9f3f8e623125108, vendored 2026-07-08)
files:   postgres.wit  (verbatim, unmodified)

The sync trio — connection.open/query/execute (and connection-builder.build) — is the p2-usable
surface; the *-async functions use the component-model 0.3 ABI and wait on host async support.
