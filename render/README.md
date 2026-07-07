# render

The surface floor (the `012-render` binary): an app component exports one pure function — input in,
a scene of draw commands out (`wit/render.wit`, kurbo geometry + peniko style) — and the host
rasterizes and presents it. The scene is the wire: serializable data, so the native window here and a
browser transport later consume the same stream. The app imports nothing; no GPU, no window, no clock
crosses the seam. `render/clock` is the proof surface; `nix run .#render-demo` presents it.
