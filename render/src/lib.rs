//! render — the surface floor: loads an app component, feeds it input, takes
//! back a scene of draw commands, and rasterizes. One wire, any presenter.

mod raster;
pub mod window;

pub use raster::{rasterize, unpremultiply};

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store};

wasmtime::component::bindgen!({
    path: "wit",
    world: "renderer",
    additional_derives: [Clone, PartialEq, serde::Serialize, serde::Deserialize],
});

// `Input` and `Scene` already live at the root via the world's `use`.
pub use belmont::render::types::{
    Affine, Blend, Brush, ClipCmd, Color, ColorStop, ComposeMode, Draw, FillCmd, LineCap, LineJoin,
    LinearGradient, MixMode, Point, PointerButton, PointerEvent, RadialGradient, Stroke, StrokeCmd,
};

/// The epoch advances every tick; a `render` call that runs past
/// `EPOCH_TICK * FRAME_BUDGET_TICKS` traps instead of wedging the presenter.
const EPOCH_TICK: Duration = Duration::from_millis(10);
const FRAME_BUDGET_TICKS: u64 = 10; // 100ms

/// A running app behind the surface seam. The component imports nothing —
/// instantiation needs no linker entries — and keeps its own state between
/// frames; a frame that overruns its epoch deadline is discarded and rebuilt.
pub struct Surface {
    engine: Engine,
    pre: RendererPre<()>,
    store: Store<()>,
    app: Renderer,
}

impl Surface {
    pub fn load(wasm: &Path) -> Result<Self> {
        // epoch_interruption lets a runaway frame hit its deadline and trap
        // rather than hold the event-loop thread forever.
        let mut config = Config::new();
        config.epoch_interruption(true);
        let engine = Engine::new(&config)
            .map_err(anyhow::Error::from)
            .context("engine")?;
        let component = Component::from_file(&engine, wasm)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("loading the app component at {}", wasm.display()))?;
        let linker = Linker::new(&engine);
        let pre = RendererPre::new(
            linker
                .instantiate_pre(&component)
                .map_err(anyhow::Error::from)?,
        )
        .map_err(anyhow::Error::from)
        .context("pre-instantiating the app")?;

        // Advance the epoch on a timer so a stuck frame reaches the deadline set
        // per call in `render`.
        let ticker = engine.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(EPOCH_TICK);
                ticker.increment_epoch();
            }
        });

        let (store, app) = instantiate(&engine, &pre)?;
        Ok(Self {
            engine,
            pre,
            store,
            app,
        })
    }

    /// One frame across the seam: input in, a scene of draws out. A frame that
    /// overruns its budget traps; its poisoned store is discarded and rebuilt so
    /// the next frame starts clean.
    pub fn render(&mut self, input: &Input) -> Result<Scene> {
        self.store.set_epoch_deadline(FRAME_BUDGET_TICKS);
        match self.app.call_render(&mut self.store, input) {
            Ok(scene) => Ok(scene),
            Err(trap) => {
                let (store, app) = instantiate(&self.engine, &self.pre)?;
                self.store = store;
                self.app = app;
                Err(anyhow::Error::from(trap).context("rendering a frame"))
            }
        }
    }
}

fn instantiate(engine: &Engine, pre: &RendererPre<()>) -> Result<(Store<()>, Renderer)> {
    let mut store = Store::new(engine, ());
    store.set_epoch_deadline(FRAME_BUDGET_TICKS);
    let app = pre
        .instantiate(&mut store)
        .map_err(anyhow::Error::from)
        .context("instantiating the app")?;
    Ok((store, app))
}
