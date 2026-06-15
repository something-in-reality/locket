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

use exports::palm::host::status::Guest;
use palm::host::mesh;
use palm::host::types::{PeerReport, Report};

struct Control;

impl Guest for Control {
    fn get() -> Report {
        report()
    }

    fn fleet() -> Vec<Report> {
        // This host's own report, then every roster peer's — each fetched
        // over the mesh by hostd on the guest's behalf. A peer that will not
        // answer is omitted; the row it would fill is adjacency the other
        // hosts already self-report.
        let mut fleet = vec![report()];
        for name in mesh::peers() {
            if let Ok(report) = mesh::status_of(&name) {
                fleet.push(report);
            }
        }
        fleet
    }
}

/// This host's own report: its name and generation (the environment hostd
/// set) and its roster adjacency, probed now.
fn report() -> Report {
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

export!(Control);
