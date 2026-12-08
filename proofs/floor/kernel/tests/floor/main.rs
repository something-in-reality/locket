//! The kernel's floor, each proof a module.
//!
//! The guests are built first:
//!
//! ```sh
//! nix/cg build --manifest-path proofs/floor/Cargo.toml --target wasm32-wasip3 --release \
//!   -p guest-store -p guest-proc -p guest-blob -p guest-service -p guest-middleware \
//!   -p guest-client -p guest-grants
//! ```
//!
//! and read from `$FLOOR_GUESTS`, a directory of `guest_<name>.wasm`, else from
//! `proofs/floor/target/wasm32-wasip3/release`.

mod blob;
mod grants;
mod proc;
mod store;
mod web;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use floor::{Instance, State, blob::Blobs};
use wasmtime::Engine;
use wasmtime::component::{Component, Linker};
use wasmtime_wasi::WasiCtx;

/// The engine and linker every test shares, and each guest compiled once.
struct Floor {
    engine: Engine,
    linker: Linker<State>,
    components: Mutex<BTreeMap<String, Component>>,
}

static FLOOR: LazyLock<Floor> = LazyLock::new(|| {
    let engine = floor::engine().expect("the engine");
    let linker = floor::linker(&engine).expect("the linker");
    Floor {
        engine,
        linker,
        components: Mutex::default(),
    }
});

/// Returns the guest `name`, compiled.
fn component(name: &str) -> Component {
    let mut components = FLOOR.components.lock().expect("the cache's lock");
    let component = components.entry(name.to_owned()).or_insert_with(|| {
        let guests = std::env::var_os("FLOOR_GUESTS").map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/wasm32-wasip3/release"),
            PathBuf::from,
        );
        let path = guests.join(format!("guest_{name}.wasm"));
        Component::from_file(&FLOOR.engine, &path)
            .unwrap_or_else(|error| panic!("guest `{}`: {error:#}", path.display()))
    });
    component.clone()
}

/// Starts the guest `name`'s one instance in a store of `state`.
async fn start(name: &str, state: State) -> Instance<State> {
    floor::start(&FLOOR.engine, &FLOOR.linker, &component(name), state)
        .await
        .unwrap_or_else(|error| panic!("guest `{name}` starts: {error:#}"))
}

/// Returns the state of a guest granted `wasi` alone.
fn state(wasi: WasiCtx) -> State {
    State::new(wasi, Blobs::default())
}
