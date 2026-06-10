//! The status component — the control plane's first guest.
//!
//! Pure logic: ask the host about its roster, probe each peer, shape the
//! report. Host name and generation arrive as environment variables set by
//! hostd at instantiation; the mesh arrives as the imported `mesh` interface.

wit_bindgen::generate!({
    path: "../../wit",
    world: "control",
});

use exports::palm::host::status::{Guest, PeerReport, Report};
use palm::host::mesh;

struct Status;

impl Guest for Status {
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

export!(Status);
