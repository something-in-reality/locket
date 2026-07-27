wasi:messaging@0.2.0-draft
source:  https://github.com/WebAssembly/wasi-messaging
commit:  f027346294829a72e6462ca65df46629eb51e804  (main, verified HEAD at vendor time)
files:   messaging.wit types.wit guest.wit producer.wit request-reply.wit  (verbatim except below)

Deviation: `incoming-handler.handle` is `async func` in our text; upstream declares it sync.
WASI 0.3 makes async the component model's native call convention (stream/future/async func),
the runtime lifts `handle` through the concurrent export ABI, and apps await imports inside it —
a sync-typed handle forbids exactly that ("cannot block a synchronous task before returning").
Upstream is a dormant 0.2 draft that predates 0.3; reconcile at its 0.3 rebase.

Vendored, not fetched: builds read these files, never the network. Re-vendor by re-fetching the five
files from the commit above. The world the template targets is `incoming-handler` (see template/app/interface/wit/world.wit).
