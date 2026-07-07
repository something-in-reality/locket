//! render-clock — the proof surface: an analog clock (UTC), luminous on deep
//! ink. Pure guest logic; time and pointer arrive as input, a scene leaves.

#![cfg(target_arch = "wasm32")]

wit_bindgen::generate!({
    path: "../wit",
    world: "renderer",
    generate_all,
});

use std::f64::consts::TAU;
use std::sync::Mutex;

use peniko::kurbo::{BezPath, Circle, Point as KPoint, Rect, Shape};

// `Input` and `Scene` already live at the root via the world's `use`.
use crate::belmont::render::types::{
    Affine, Blend, Brush, Color, ColorStop, ComposeMode, Draw, FillCmd, LineCap, LineJoin, MixMode,
    Point, PointerButton, PointerEvent, RadialGradient, Stroke, StrokeCmd,
};

/// The pointer, folded from the input's events across frames.
#[derive(Clone, Copy, Default)]
struct Pointer {
    x: f64,
    y: f64,
    inside: bool,
    pressed: bool,
}

static POINTER: Mutex<Pointer> = Mutex::new(Pointer {
    x: 0.0,
    y: 0.0,
    inside: false,
    pressed: false,
});

struct Clock;

impl Guest for Clock {
    fn render(input: Input) -> Scene {
        let pointer = fold(&input.pointer);
        let (w, h) = (input.width as f64, input.height as f64);
        let center = KPoint::new(w / 2.0, h / 2.0);
        let radius = w.min(h) * 0.42;
        let day = input.time.rem_euclid(86_400.0);

        let mut draws = vec![ground(w, h, center, radius)];
        draws.extend(ticks(center, radius));
        draws.extend(hands(center, radius, day));
        draws.extend(glow(pointer));
        Scene { draws }
    }
}

export!(Clock);

fn fold(events: &[PointerEvent]) -> Pointer {
    let mut p = POINTER.lock().expect("single-threaded guest");
    for e in events {
        match e {
            PointerEvent::Moved(at) => {
                p.x = at.x as f64;
                p.y = at.y as f64;
                p.inside = true;
            }
            PointerEvent::Left => p.inside = false,
            PointerEvent::Pressed(PointerButton::Primary) => p.pressed = true,
            PointerEvent::Released(PointerButton::Primary) => p.pressed = false,
            _ => {}
        }
    }
    *p
}

const INK: Color = rgb(0.043, 0.055, 0.078);
const INK_LIT: Color = rgb(0.075, 0.094, 0.141);
const SLATE: Color = rgb(0.353, 0.431, 0.549);
const BONE: Color = rgb(0.902, 0.929, 0.953);
const AMBER: Color = rgb(1.0, 0.702, 0.278);

fn ground(w: f64, h: f64, center: KPoint, radius: f64) -> Draw {
    fill(
        Rect::new(0.0, 0.0, w, h).to_path(0.1),
        Brush::Radial(RadialGradient {
            center: point(center),
            radius: (radius * 2.2) as f32,
            stops: vec![stop(0.0, INK_LIT), stop(1.0, INK)],
        }),
        OVER,
    )
}

fn ticks(center: KPoint, radius: f64) -> Vec<Draw> {
    let mut draws = vec![stroke(
        Circle::new(center, radius).to_path(0.1),
        Brush::Solid(with_alpha(SLATE, 0.55)),
        radius * 0.008,
        OVER,
    )];
    for i in 0..60 {
        let hour = i % 5 == 0;
        let angle = i as f64 / 60.0 * TAU - TAU / 4.0;
        let (outer, inner, width, color) = if hour {
            (0.96, 0.86, 0.012, with_alpha(BONE, 0.85))
        } else {
            (0.96, 0.92, 0.005, with_alpha(SLATE, 0.5))
        };
        draws.push(stroke(
            line(
                at(center, radius * outer, angle),
                at(center, radius * inner, angle),
            ),
            Brush::Solid(color),
            radius * width,
            OVER,
        ));
    }
    draws
}

fn hands(center: KPoint, radius: f64, day: f64) -> Vec<Draw> {
    let hour = (day / 3600.0) % 12.0 / 12.0;
    let minute = (day % 3600.0) / 60.0 / 60.0;
    let second = (day % 60.0) / 60.0;
    let angle = |frac: f64| frac * TAU - TAU / 4.0;

    let tip = at(center, radius * 0.80, angle(second));
    vec![
        // hour and minute: bone, round caps, counterweighted through center
        stroke(
            line(
                at(center, radius * -0.10, angle(hour)),
                at(center, radius * 0.52, angle(hour)),
            ),
            Brush::Solid(BONE),
            radius * 0.035,
            OVER,
        ),
        stroke(
            line(
                at(center, radius * -0.12, angle(minute)),
                at(center, radius * 0.74, angle(minute)),
            ),
            Brush::Solid(BONE),
            radius * 0.022,
            OVER,
        ),
        // second: amber, additive, a glowing tip
        stroke(
            line(at(center, radius * -0.16, angle(second)), tip),
            Brush::Solid(with_alpha(AMBER, 0.9)),
            radius * 0.008,
            PLUS,
        ),
        fill(
            Circle::new(tip, radius * 0.05).to_path(0.1),
            halo(tip, radius * 0.05, AMBER, 0.9),
            PLUS,
        ),
        fill(
            Circle::new(center, radius * 0.025).to_path(0.1),
            Brush::Solid(AMBER),
            OVER,
        ),
    ]
}

/// The pointer answered on the surface: a soft light that brightens while
/// pressed — input travelling host → app → scene, visibly.
fn glow(pointer: Pointer) -> Vec<Draw> {
    if !pointer.inside {
        return Vec::new();
    }
    let at = KPoint::new(pointer.x, pointer.y);
    let (reach, strength) = if pointer.pressed {
        (64.0, 0.85)
    } else {
        (40.0, 0.4)
    };
    let mut draws = vec![fill(
        Circle::new(at, reach).to_path(0.1),
        halo(at, reach, AMBER, strength),
        PLUS,
    )];
    if pointer.pressed {
        draws.push(stroke(
            Circle::new(at, reach * 1.2).to_path(0.1),
            Brush::Solid(with_alpha(AMBER, 0.6)),
            1.5,
            PLUS,
        ));
    }
    draws
}

const OVER: Blend = Blend {
    mix: MixMode::Normal,
    compose: ComposeMode::SrcOver,
};
const PLUS: Blend = Blend {
    mix: MixMode::Normal,
    compose: ComposeMode::Plus,
};
const IDENTITY: Affine = Affine {
    a: 1.0,
    b: 0.0,
    c: 0.0,
    d: 1.0,
    e: 0.0,
    f: 0.0,
};

const fn rgb(r: f64, g: f64, b: f64) -> Color {
    Color {
        r: r as f32,
        g: g as f32,
        b: b as f32,
        a: 1.0,
    }
}

fn with_alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

fn stop(offset: f32, color: Color) -> ColorStop {
    ColorStop { offset, color }
}

/// A light that falls off to nothing at `reach` — the additive halo.
fn halo(center: KPoint, reach: f64, color: Color, strength: f32) -> Brush {
    Brush::Radial(RadialGradient {
        center: point(center),
        radius: reach as f32,
        stops: vec![
            stop(0.0, with_alpha(color, strength)),
            stop(1.0, with_alpha(color, 0.0)),
        ],
    })
}

fn at(center: KPoint, r: f64, angle: f64) -> KPoint {
    KPoint::new(center.x + r * angle.cos(), center.y + r * angle.sin())
}

fn point(p: KPoint) -> Point {
    Point {
        x: p.x as f32,
        y: p.y as f32,
    }
}

fn line(a: KPoint, b: KPoint) -> BezPath {
    let mut path = BezPath::new();
    path.move_to(a);
    path.line_to(b);
    path
}

fn fill(path: BezPath, brush: Brush, blend: Blend) -> Draw {
    Draw::Fill(FillCmd {
        path: path.to_svg(),
        brush,
        transform: IDENTITY,
        blend,
    })
}

fn stroke(path: BezPath, brush: Brush, width: f64, blend: Blend) -> Draw {
    Draw::Stroke(StrokeCmd {
        path: path.to_svg(),
        style: Stroke {
            width: width as f32,
            cap: LineCap::Round,
            join: LineJoin::Round,
        },
        brush,
        transform: IDENTITY,
        blend,
    })
}
