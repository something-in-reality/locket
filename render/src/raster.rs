//! One interpreter of the wire: scene in, premultiplied RGBA8 out, on the CPU
//! via vello_cpu. A GPU interpreter (vello) reads the same scene unchanged.

use peniko::kurbo::{Affine, BezPath, Cap, Join, Shape, Stroke};
use peniko::{BlendMode, Color, Compose, Mix};
use tracing::warn;
use vello_cpu::{Pixmap, RenderContext, Resources};

use crate::{Blend, Brush, ComposeMode, Draw, LineCap, LineJoin, MixMode, Scene};

/// vello_cpu addresses `u16`; cap so an oversized surface can't wrap to a
/// tiny buffer.
fn dim(x: u32) -> u16 {
    x.min(u16::MAX as u32) as u16
}

/// Rasterize a scene to premultiplied RGBA8 (`width * height * 4` bytes).
pub fn rasterize(scene: &Scene, width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (dim(width), dim(height));
    let mut ctx = RenderContext::new(w, h);
    for d in &scene.draws {
        match d {
            Draw::Fill(f) => {
                let path = path(&f.path);
                ctx.set_transform(affine(&f.transform));
                ctx.set_paint(brush(&f.brush));
                blended(&mut ctx, blend(&f.blend), &path, 0.0, |ctx| {
                    ctx.fill_path(&path)
                });
            }
            Draw::Stroke(s) => {
                let path = path(&s.path);
                ctx.set_transform(affine(&s.transform));
                ctx.set_paint(brush(&s.brush));
                ctx.set_stroke(stroke(&s.style));
                blended(
                    &mut ctx,
                    blend(&s.blend),
                    &path,
                    s.style.width as f64,
                    |ctx| ctx.stroke_path(&path),
                );
            }
            Draw::PushClip(c) => {
                ctx.set_transform(affine(&c.transform));
                ctx.push_layer(Some(&path(&c.path)), None, None, None, None);
            }
            Draw::PopClip => ctx.pop_layer(),
        }
    }
    ctx.flush();
    let mut resources = Resources::new();
    let mut pixmap = Pixmap::new(w, h);
    ctx.render_to_pixmap(&mut resources, &mut pixmap);
    pixmap.data_as_u8_slice().to_vec()
}

/// Premultiplied RGBA8 to straight alpha, in place. `rasterize` returns the
/// premultiplied form vello_cpu produces; encoders that read straight alpha
/// (PNG) need this first, or an `a < 1` pixel ships darkened. A fully
/// transparent or opaque pixel is already correct.
pub fn unpremultiply(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a == 0 || a == 255 {
            continue;
        }
        for c in &mut px[..3] {
            *c = ((*c as u16 * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

/// Draw under a blend. A non-default blend needs its own layer: an *erasing*
/// compose writes to the backdrop wherever the layer covers, so it is clipped
/// to the exact path; additive/over modes are no-ops where the source is
/// transparent, so the cheaper bounding box suffices.
fn blended(
    ctx: &mut RenderContext,
    blend: BlendMode,
    path: &BezPath,
    inflate: f64,
    draw: impl Fn(&mut RenderContext),
) {
    if blend == BlendMode::default() {
        draw(ctx);
    } else if erases(blend) {
        ctx.push_layer(Some(path), Some(blend), None, None, None);
        draw(ctx);
        ctx.pop_layer();
    } else {
        let bbox = path.bounding_box().inflate(inflate, inflate).to_path(0.1);
        ctx.push_layer(Some(&bbox), Some(blend), None, None, None);
        draw(ctx);
        ctx.pop_layer();
    }
}

fn erases(blend: BlendMode) -> bool {
    use Compose::{Clear, Copy, DestAtop, DestIn, DestOut, SrcIn, SrcOut, Xor};
    matches!(
        blend.compose,
        Clear | Copy | SrcIn | SrcOut | DestIn | DestOut | DestAtop | Xor
    )
}

fn path(svg: &str) -> BezPath {
    BezPath::from_svg(svg).unwrap_or_else(|e| {
        warn!(error = %e, "unparseable svg path in scene; drawing nothing");
        BezPath::default()
    })
}

fn affine(a: &crate::Affine) -> Affine {
    Affine::new([
        a.a as f64, a.b as f64, a.c as f64, a.d as f64, a.e as f64, a.f as f64,
    ])
}

fn color(c: &crate::Color) -> Color {
    Color::new([c.r, c.g, c.b, c.a])
}

fn stops(stops: &[crate::ColorStop]) -> Vec<(f32, Color)> {
    stops.iter().map(|s| (s.offset, color(&s.color))).collect()
}

fn brush<I>(b: &Brush) -> peniko::Brush<I> {
    match b {
        Brush::Solid(c) => peniko::Brush::Solid(color(c)),
        Brush::Linear(g) => peniko::Brush::Gradient(
            peniko::Gradient::new_linear(point(&g.start), point(&g.end))
                .with_stops(stops(&g.stops).as_slice()),
        ),
        Brush::Radial(g) => peniko::Brush::Gradient(
            peniko::Gradient::new_radial(point(&g.center), g.radius)
                .with_stops(stops(&g.stops).as_slice()),
        ),
    }
}

fn point(p: &crate::Point) -> peniko::kurbo::Point {
    peniko::kurbo::Point::new(p.x as f64, p.y as f64)
}

fn stroke(s: &crate::Stroke) -> Stroke {
    Stroke::new(s.width as f64)
        .with_caps(match s.cap {
            LineCap::Butt => Cap::Butt,
            LineCap::Round => Cap::Round,
            LineCap::Square => Cap::Square,
        })
        .with_join(match s.join {
            LineJoin::Miter => Join::Miter,
            LineJoin::Round => Join::Round,
            LineJoin::Bevel => Join::Bevel,
        })
}

fn blend(b: &Blend) -> BlendMode {
    let mix = match b.mix {
        MixMode::Normal => Mix::Normal,
        MixMode::Multiply => Mix::Multiply,
        MixMode::Screen => Mix::Screen,
        MixMode::Overlay => Mix::Overlay,
        MixMode::Darken => Mix::Darken,
        MixMode::Lighten => Mix::Lighten,
        MixMode::ColorDodge => Mix::ColorDodge,
        MixMode::ColorBurn => Mix::ColorBurn,
        MixMode::HardLight => Mix::HardLight,
        MixMode::SoftLight => Mix::SoftLight,
        MixMode::Difference => Mix::Difference,
        MixMode::Exclusion => Mix::Exclusion,
        MixMode::Hue => Mix::Hue,
        MixMode::Saturation => Mix::Saturation,
        MixMode::Color => Mix::Color,
        MixMode::Luminosity => Mix::Luminosity,
    };
    let compose = match b.compose {
        ComposeMode::Clear => Compose::Clear,
        ComposeMode::Copy => Compose::Copy,
        ComposeMode::Dest => Compose::Dest,
        ComposeMode::SrcOver => Compose::SrcOver,
        ComposeMode::DestOver => Compose::DestOver,
        ComposeMode::SrcIn => Compose::SrcIn,
        ComposeMode::DestIn => Compose::DestIn,
        ComposeMode::SrcOut => Compose::SrcOut,
        ComposeMode::DestOut => Compose::DestOut,
        ComposeMode::SrcAtop => Compose::SrcAtop,
        ComposeMode::DestAtop => Compose::DestAtop,
        ComposeMode::Xor => Compose::Xor,
        ComposeMode::Plus => Compose::Plus,
        ComposeMode::PlusLighter => Compose::PlusLighter,
    };
    BlendMode::new(mix, compose)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Blend, ComposeMode, FillCmd, MixMode};

    fn solid_fill(svg: &str, r: f32, g: f32, b: f32) -> Draw {
        Draw::Fill(FillCmd {
            path: svg.into(),
            brush: Brush::Solid(crate::Color { r, g, b, a: 1.0 }),
            transform: crate::Affine {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                e: 0.0,
                f: 0.0,
            },
            blend: Blend {
                mix: MixMode::Normal,
                compose: ComposeMode::SrcOver,
            },
        })
    }

    #[test]
    fn fill_reaches_the_pixels() {
        let scene = Scene {
            draws: vec![solid_fill("M0 0 L8 0 L8 4 L0 4 Z", 1.0, 0.0, 0.0)],
        };
        let px = rasterize(&scene, 8, 4);
        assert_eq!(px.len(), 8 * 4 * 4);
        assert_eq!(&px[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn draws_layer_in_order() {
        let scene = Scene {
            draws: vec![
                solid_fill("M0 0 L4 0 L4 4 L0 4 Z", 1.0, 0.0, 0.0),
                solid_fill("M0 0 L4 0 L4 4 L0 4 Z", 0.0, 0.0, 1.0),
            ],
        };
        let px = rasterize(&scene, 4, 4);
        assert_eq!(&px[0..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn unpremultiply_recovers_straight_alpha() {
        // Half-alpha red, premultiplied (rgb halved): straight form is full red.
        let mut px = vec![128, 0, 0, 128];
        unpremultiply(&mut px);
        assert_eq!(px, vec![255, 0, 0, 128]);
    }

    #[test]
    fn garbage_path_draws_nothing() {
        let scene = Scene {
            draws: vec![solid_fill("not a path", 1.0, 1.0, 1.0)],
        };
        let px = rasterize(&scene, 2, 2);
        assert_eq!(&px[0..4], &[0, 0, 0, 0]);
    }
}
