//! Drives the proof component across the whole seam, headless: input in,
//! scene out, pixels out, and the wire through a serializer and back.
//! `RENDER_CLOCK_WASM` names the component; absent (a bare `cargo nextest`),
//! the test passes vacuously — the `render-seam` flake check always sets it.

use std::path::PathBuf;

use render::{Input, Point, PointerButton, PointerEvent, Scene, Surface, rasterize};

fn input(pointer: Vec<PointerEvent>) -> Input {
    Input {
        width: 320,
        height: 320,
        scale: 1.0,
        time: 1_720_000_000.0,
        pointer,
    }
}

#[test]
fn the_seam_holds() {
    let Some(wasm) = std::env::var_os("RENDER_CLOCK_WASM").map(PathBuf::from) else {
        eprintln!("RENDER_CLOCK_WASM unset; skipping");
        return;
    };
    let mut surface = Surface::load(&wasm).expect("instantiating the clock");

    // A scene comes out, and the same input yields the same scene.
    let scene = surface.render(&input(Vec::new())).expect("first frame");
    assert!(!scene.draws.is_empty());
    let again = surface.render(&input(Vec::new())).expect("second frame");
    assert_eq!(scene, again);

    // Input travels: the pointer arriving changes the scene, releasing it
    // restores the original.
    let moved = surface
        .render(&input(vec![
            PointerEvent::Moved(Point { x: 42.0, y: 24.0 }),
            PointerEvent::Pressed(PointerButton::Primary),
        ]))
        .expect("pointer frame");
    assert_ne!(scene, moved);
    let cleared = surface
        .render(&input(vec![
            PointerEvent::Released(PointerButton::Primary),
            PointerEvent::Left,
        ]))
        .expect("cleared frame");
    assert_eq!(scene, cleared);

    // The wire carries: the scene round-trips through a serializer unchanged —
    // what a browser transport would send is what the window consumed.
    let bytes = serde_json::to_vec(&scene).expect("serializing the scene");
    let carried: Scene = serde_json::from_slice(&bytes).expect("deserializing the scene");
    assert_eq!(scene, carried);

    // The interpreter accepts it: pixels, with the clock actually drawn.
    let pixels = rasterize(&scene, 320, 320);
    assert_eq!(pixels.len(), 320 * 320 * 4);
    assert!(pixels.chunks_exact(4).any(|px| px[3] != 0));
}
