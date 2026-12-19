//! The process's single engine, the stores of its instances, and the components it has compiled,
//! keyed by hash.
//!
//! Every kernel in a process shares the engine, and a component is compiled once as long as any
//! kernel is running it. The engine stores each compilation in wasmtime's on-disk cache, under the
//! directory named by `CACHE_DIRECTORY` (as set by systemd's `CacheDirectory=`), otherwise under
//! wasmtime's default, the user's cache directory.
//!
//! The engine's WebAssembly is interrupted at each epoch, which a thread of the process advances
//! every [`TICK`]. An instance's store yields its worker to the runtime at each epoch, so a guest
//! that computes without awaiting occupies a worker for at most one tick. On a single-threaded
//! runtime ([`crate::ordered`]) the guest continues without yielding, so no operating system
//! timer affects the order of its tasks.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use bytes::Bytes;
use parking_lot::Mutex;
use schema::database::Hash;
use wasmtime::component::Component;
use wasmtime::{Cache, CacheConfig, Config, Engine, Store, UpdateDeadline};

/// The interval at which the engine's epoch advances, which is the longest a guest computes
/// before its store yields.
const TICK: Duration = Duration::from_millis(10);

/// The engine: components use the async ABI, are interrupted at each epoch, and have their
/// compilations cached. Its error is wasmtime's when this host cannot run that configuration, or
/// the failure to spawn the thread that advances the epoch, without which no guest is
/// interrupted.
static ENGINE: LazyLock<wasmtime::Result<Engine>> = LazyLock::new(|| {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    config.epoch_interruption(true);
    let mut cache = CacheConfig::new();
    if let Some(directory) = std::env::var_os("CACHE_DIRECTORY") {
        cache.with_directory(directory);
    }
    match Cache::new(cache) {
        Ok(cache) => {
            config.cache(Some(cache));
        }
        Err(error) => tracing::warn!("failed to open the wasmtime cache: {error:#}"),
    }
    let engine = Engine::new(&config)?;
    let ticked = engine.weak();
    std::thread::Builder::new()
        .name(String::from("epoch"))
        .spawn(move || {
            loop {
                std::thread::sleep(TICK);
                let Some(engine) = ticked.upgrade() else {
                    return;
                };
                engine.increment_epoch();
            }
        })
        .map_err(|error| wasmtime::format_err!("failed to spawn the epoch thread: {error}"))?;
    Ok(engine)
});

/// Each compiled component, for as long as one of its users keeps a reference to it.
static COMPILED: LazyLock<Mutex<HashMap<Hash, Weak<Component>>>> = LazyLock::new(Mutex::default);

/// Creates the engine, unless it exists.
///
/// # Errors
///
/// Returns wasmtime's error if this host cannot run the engine's configuration, and an error if
/// the thread that advances the epoch cannot be spawned.
pub(crate) fn create() -> Result<(), &'static (dyn std::error::Error + Send + Sync)> {
    ENGINE.as_ref().map(|_| ()).map_err(AsRef::as_ref)
}

/// Returns the engine.
///
/// # Panics
///
/// Panics if [`create`] returns an error. A kernel starts only once it has returned `Ok`.
pub(crate) fn engine() -> &'static Engine {
    ENGINE
        .as_ref()
        .expect("a kernel starts once the engine is created")
}

/// Returns a store of the engine that contains `data`. At each epoch its WebAssembly yields to the
/// runtime and resumes at the next poll. On a single-threaded runtime it continues without
/// yielding.
///
/// # Panics
///
/// Panics outside a tokio runtime.
pub(crate) fn store<T: 'static>(data: T) -> Store<T> {
    let mut store = Store::new(engine(), data);
    store.set_epoch_deadline(1);
    if crate::ordered() {
        store.epoch_deadline_callback(|_| Ok(UpdateDeadline::Continue(1)));
    } else {
        store.epoch_deadline_async_yield_and_update(1);
    }
    store
}

/// Returns the compiled component `wasm`, whose hash is `hash`.
///
/// # Errors
///
/// Returns wasmtime's error if `wasm` is not a component.
pub(crate) async fn compile(hash: Hash, wasm: Bytes) -> wasmtime::Result<Arc<Component>> {
    if let Some(component) = compiled(hash) {
        return Ok(component);
    }
    let component = crate::blocking(|| Component::new(engine(), &wasm))?;
    let component = Arc::new(component);
    let mut compiled = COMPILED.lock();
    compiled.retain(|_, held| held.strong_count() > 0);
    compiled.insert(hash, Arc::downgrade(&component));
    Ok(component)
}

/// Returns the compiled component with hash `hash`, if a user still has a reference to it.
fn compiled(hash: Hash) -> Option<Arc<Component>> {
    COMPILED.lock().get(&hash)?.upgrade()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use wasmtime::{Instance, Module};

    use super::*;

    /// A function that computes forever and never awaits.
    const SPIN: &str = r#"(module (func (export "spin") (loop (br 0))))"#;

    #[test]
    fn a_guest_that_never_awaits_yields_its_worker() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the runtime builds");
        let (ran, other) = mpsc::channel();
        runtime.spawn(async move {
            let module = Module::new(engine(), SPIN).expect("the module compiles");
            let mut store = store(());
            let instance = Instance::new_async(&mut store, &module, &[])
                .await
                .expect("the module instantiates");
            let spin = instance
                .get_typed_func::<(), ()>(&mut store, "spin")
                .expect("the module exports `spin`");
            tokio::spawn(async move { ran.send(()) });
            spin.call_async(&mut store, ()).await
        });
        let other = other.recv_timeout(Duration::from_secs(10));
        runtime.shutdown_background();
        assert_eq!(other, Ok(()));
    }
}
