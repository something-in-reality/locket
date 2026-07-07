//! render — the surface floor: loads an app component, feeds it input, takes
//! back a scene of draw commands, and rasterizes. One wire, any presenter.

mod raster;
pub mod window;

pub use raster::rasterize;

use std::path::Path;

use anyhow::{Context, Result};
use wasmtime::component::{Component, Linker};
use wasmtime::{Engine, Store};

wasmtime::component::bindgen!({
    path: "wit",
    world: "renderer",
    additional_derives: [Clone, PartialEq, serde::Serialize, serde::Deserialize],
});

// `Input` and `Scene` already live at the root via the world's `use`.
pub use o12::render::types::{
    Affine, Blend, Brush, ClipCmd, Color, ColorStop, ComposeMode, Draw, FillCmd, LineCap, LineJoin,
    LinearGradient, MixMode, Point, PointerButton, PointerEvent, RadialGradient, Stroke, StrokeCmd,
};

/// A running app behind the surface seam. The component imports nothing —
/// instantiation needs no linker entries — and keeps its own state between
/// frames.
pub struct Surface {
    store: Store<()>,
    app: Renderer,
}

impl Surface {
    pub fn load(wasm: &Path) -> Result<Self> {
        let engine = Engine::default();
        let component = wt(Component::from_file(&engine, wasm))
            .with_context(|| format!("loading the app component at {}", wasm.display()))?;
        let linker = Linker::new(&engine);
        let mut store = Store::new(&engine, ());
        let app = wt(Renderer::instantiate(&mut store, &component, &linker))
            .context("instantiating the app")?;
        Ok(Self { store, app })
    }

    /// One frame across the seam: input in, a scene of draws out.
    pub fn render(&mut self, input: &Input) -> Result<Scene> {
        wt(self.app.call_render(&mut self.store, input)).context("rendering a frame")
    }
}

/// wasmtime 46's `Error` is its own type, not a `std::error::Error`; lift it
/// into anyhow by message.
fn wt<T>(r: wasmtime::Result<T>) -> Result<T> {
    r.map_err(|e| anyhow::anyhow!("{e:?}"))
}
