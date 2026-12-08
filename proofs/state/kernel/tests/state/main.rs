//! The interfaces of state, each rule a test.
//!
//! The guest is built first, by `proofs/state/guests.sh`, and read from
//! `proofs/state/target/wasm32-wasip3/release`. The measurement prints with `--nocapture`, and is
//! taken alone with `--test-threads 1`:
//!
//! ```sh
//! proofs/state/guests.sh
//! nix/cg test --manifest-path proofs/state/Cargo.toml -- --nocapture --test-threads 1
//! ```

mod blobstore;
mod keyvalue;
mod messaging;
mod wit;

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use state::{Blobstore, Instance, Log, State};
use wasmtime::component::{Component, ComponentNamedList, Lift, Linker, Lower, TypedFunc};
use wasmtime::{Engine, StoreLimits};
use wasmtime_wasi::WasiCtx;

/// The engine and linker every test shares, and the guest compiled once.
struct Kernel {
    engine: Engine,
    linker: Linker<State>,
    app: Component,
}

static KERNEL: LazyLock<Kernel> = LazyLock::new(|| {
    let engine = state::engine().expect("the engine");
    let linker = state::linker(&engine).expect("the linker");
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release/guest_app.wasm");
    let app = Component::from_file(&engine, &path)
        .unwrap_or_else(|error| panic!("guest `{}`: {error:#}", path.display()));
    Kernel {
        engine,
        linker,
        app,
    }
});

/// The app's one instance, and what it reaches.
struct App {
    instance: Arc<Instance<State>>,
    log: Log,
    directory: tempfile::TempDir,
}

impl App {
    /// Starts the app reaching `log`, with a blobstore in a new directory, bounded by `limits`.
    async fn start(log: Log, limits: StoreLimits) -> App {
        let directory = tempfile::tempdir().expect("a directory");
        let blobstore = Blobstore::new(directory.path().to_owned());
        let mut wasi = WasiCtx::builder();
        wasi.inherit_stderr();
        let mut state = State::new(wasi.build(), log.clone(), blobstore);
        state.limits = limits;
        let instance = state::start(&KERNEL.engine, &KERNEL.linker, &KERNEL.app, state)
            .await
            .unwrap_or_else(|error| panic!("the app starts: {error:#}"));
        App {
            instance: Arc::new(instance),
            log,
            directory,
        }
    }

    /// Returns the function `name` of the app's interface.
    async fn func<P, R>(&self, name: &str) -> TypedFunc<P, R>
    where
        P: ComponentNamedList + Lower + Send + Sync + 'static,
        R: ComponentNamedList + Lift + Send + Sync + 'static,
    {
        self.instance
            .func("state:app/app", name)
            .await
            .unwrap_or_else(|error| panic!("`{name}`: {error:#}"))
    }

    /// Calls the app's `name` with `params`.
    async fn call<P, R>(&self, name: &str, params: P) -> R
    where
        P: ComponentNamedList + Lower + Send + Sync + 'static,
        R: ComponentNamedList + Lift + Send + Sync + 'static,
    {
        let func = self.func::<P, R>(name).await;
        self.instance
            .call_func(func, params)
            .await
            .unwrap_or_else(|error| panic!("`{name}` answers: {error:#}"))
    }
}

/// Returns a log of the topics `names`, each answered at once.
fn log(names: &[&str]) -> Log {
    let log = Log::default();
    for name in names {
        log.declare(name, Duration::ZERO);
    }
    log
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Waits until `done` holds of what `poll` returns, and returns that.
async fn until<T, F: Future<Output = T>>(
    mut poll: impl FnMut() -> F,
    done: impl Fn(&T) -> bool,
) -> T {
    within(10, async {
        loop {
            let polled = poll().await;
            if done(&polled) {
                return polled;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
}
