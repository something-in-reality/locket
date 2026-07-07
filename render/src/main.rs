//! 012-render — present an app component's surface in a native window, or
//! write one frame to a PNG for headless verification.

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Context, Result};
use render::{Input, Surface, rasterize, unpremultiply};

const USAGE: &str = "usage: 012-render <app.wasm> [--png <out.png>]";

fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .without_time()
        .init();

    let mut wasm = None;
    let mut png = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--png" => png = Some(PathBuf::from(args.next().context(USAGE)?)),
            _ if wasm.is_none() => wasm = Some(PathBuf::from(arg)),
            _ => anyhow::bail!("{USAGE}"),
        }
    }
    let wasm = wasm.context(USAGE)?;
    let mut surface = Surface::load(&wasm)?;

    match png {
        Some(out) => {
            let (width, height) = (960, 960);
            let input = Input {
                width,
                height,
                scale: 1.0,
                time: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64(),
                pointer: Vec::new(),
            };
            let scene = surface.render(&input)?;
            let mut pixels = rasterize(&scene, width, height);
            unpremultiply(&mut pixels);
            image::save_buffer(
                &out,
                &pixels,
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .with_context(|| format!("writing {}", out.display()))?;
            Ok(())
        }
        None => {
            let title = wasm.file_stem().and_then(|s| s.to_str()).unwrap_or("012");
            render::window::present(surface, title)
        }
    }
}
