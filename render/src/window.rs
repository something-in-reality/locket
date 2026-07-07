//! The native presenter: a winit window blitting the rasterized scene via
//! softbuffer. Thin by design — everything beneath the blit is the wire.

use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tracing::warn;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowAttributes, WindowId};

use crate::{Input, Point, PointerButton, PointerEvent, Surface, rasterize};

const FRAME: Duration = Duration::from_millis(16);

pub fn present(surface: Surface, title: &str) -> Result<()> {
    let event_loop = EventLoop::new().context("opening the display")?;
    let mut presenter = Presenter {
        surface,
        title: title.to_owned(),
        window: None,
        pointer: Vec::new(),
        next_frame: Instant::now(),
        error: None,
    };
    event_loop.run_app(&mut presenter)?;
    presenter.error.map_or(Ok(()), Err)
}

type Blit = softbuffer::Surface<Rc<Window>, Rc<Window>>;

struct Presenter {
    surface: Surface,
    title: String,
    window: Option<(Rc<Window>, Blit)>,
    pointer: Vec<PointerEvent>,
    next_frame: Instant,
    // winit's loop cannot return an error from a handler; carry it out.
    error: Option<anyhow::Error>,
}

impl Presenter {
    fn redraw(&mut self) -> Result<()> {
        let Some((window, blit)) = &mut self.window else {
            return Ok(());
        };
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return Ok(());
        };

        let input = Input {
            width: size.width,
            height: size.height,
            scale: window.scale_factor() as f32,
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64(),
            pointer: std::mem::take(&mut self.pointer),
        };
        let scene = match self.surface.render(&input) {
            Ok(scene) => scene,
            // The frame trapped and its instance was rebuilt; drop this frame
            // and keep presenting rather than tear the window down.
            Err(e) => {
                warn!(error = %e, "skipping a trapped frame");
                return Ok(());
            }
        };
        let pixels = rasterize(&scene, size.width, size.height);

        blit.resize(w, h)
            .map_err(|e| anyhow::anyhow!("resizing the frame buffer: {e}"))?;
        let mut buffer = blit
            .buffer_mut()
            .map_err(|e| anyhow::anyhow!("mapping the frame buffer: {e}"))?;
        for (out, px) in buffer.iter_mut().zip(pixels.chunks_exact(4)) {
            *out = u32::from_be_bytes([0, px[0], px[1], px[2]]);
        }
        buffer
            .present()
            .map_err(|e| anyhow::anyhow!("presenting the frame: {e}"))?;
        Ok(())
    }
}

impl ApplicationHandler for Presenter {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attributes = WindowAttributes::default().with_title(&self.title);
        let opened = event_loop
            .create_window(attributes)
            .context("opening the window")
            .and_then(|window| {
                let window = Rc::new(window);
                let context = softbuffer::Context::new(window.clone())
                    .map_err(|e| anyhow::anyhow!("opening the softbuffer context: {e}"))?;
                let blit = softbuffer::Surface::new(&context, window.clone())
                    .map_err(|e| anyhow::anyhow!("opening the softbuffer surface: {e}"))?;
                Ok((window, blit))
            });
        match opened {
            Ok(pair) => self.window = Some(pair),
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer.push(PointerEvent::Moved(Point {
                    x: position.x as f32,
                    y: position.y as f32,
                }));
            }
            WindowEvent::CursorLeft { .. } => self.pointer.push(PointerEvent::Left),
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => PointerButton::Primary,
                    MouseButton::Right => PointerButton::Secondary,
                    MouseButton::Middle => PointerButton::Auxiliary,
                    _ => return,
                };
                self.pointer.push(match state {
                    ElementState::Pressed => PointerEvent::Pressed(button),
                    ElementState::Released => PointerEvent::Released(button),
                });
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.redraw() {
                    self.error = Some(e);
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if now >= self.next_frame {
            self.next_frame = now + FRAME;
            if let Some((window, _)) = &self.window {
                window.request_redraw();
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}
