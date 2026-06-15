//! control — the `palm:host` control component: the tool's own control
//! surface, compiled to a wasm component that hostd runs. The host name and
//! generation arrive as environment variables set by hostd at instantiation;
//! the mesh arrives as the imported `mesh` interface.
//!
//! Built only for wasm32 (the flake's component package); on any other
//! target the crate is empty, so a host-side `cargo build --workspace` skips
//! the guest bindings.
#![cfg(target_arch = "wasm32")]

wit_bindgen::generate!({
    path: "../../wit",
    world: "control",
});

use exports::palm::host::status::{Guest, PeerReport, Report};
use palm::host::mesh;

struct Control;

impl Guest for Control {
    fn get() -> Report {
        let peers = mesh::peers()
            .into_iter()
            .map(|name| {
                let reachable = mesh::probe(&name);
                PeerReport { name, reachable }
            })
            .collect();
        Report {
            host: std::env::var("PALM_HOST").unwrap_or_default(),
            generation: std::env::var("PALM_GENERATION").unwrap_or_default(),
            peers,
        }
    }
}

export!(Control);
