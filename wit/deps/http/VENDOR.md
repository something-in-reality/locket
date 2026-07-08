wasi:http@0.2.12
source:  https://github.com/WebAssembly/WASI (proposals/http/wit — wasi-http was archived into the monorepo 2025-11)
tag:     v0.2.12  (commit 281ba75fafcd50961ef55f9e52747afcc9b71ede, vendored 2026-07-08)
files:   types.wit handler.wit  (verbatim, unmodified)

Deviation: proxy.wit (the proxy world) is not vendored — only outgoing-handler + types need to
resolve, and the proxy world's imports drag wasi:cli/random/wall-clock in. Upstream's package
declaration lives in proxy.wit, so package.wit here is local: the one-line header, nothing else.
Dep closure: wasi:io (error, poll, streams) and wasi:clocks (monotonic-clock), vendored beside.
