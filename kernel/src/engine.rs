//! The process's one engine, the stores of its instances, and the components it has compiled, by
//! hash.
//!
//! Every kernel of a process shares the engine, and a component compiled once while any of them
//! runs it. The engine keeps each compilation in wasmtime's cache on disk: under the directory
//! `CACHE_DIRECTORY` names, as systemd's `CacheDirectory=` sets it, and else under wasmtime's
//! default, the user's cache directory.
//!
//! The engine's WebAssembly is interrupted at each epoch, which a thread of the process advances
//! every [`TICK`]. An instance's store yields its worker to the runtime at each epoch, so a guest
//! that computes without awaiting holds no worker longer than a tick; on a runtime of one thread
//! ([`crate::ordered`]) it runs on, so no timer of the operating system orders its tasks.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use schema::object::Hash;
use wasmtime::component::Component;
use wasmtime::{Cache, CacheConfig, Config, Engine, Store, UpdateDeadline};

/// How often the engine's epoch advances: the longest a guest computes before its store yields.
const TICK: Duration = Duration::from_millis(10);

/// The engine: components with the async ABI, interrupted at each epoch, its compilations cached.
static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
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
        Err(error) => tracing::warn!("wasmtime's cache does not open: {error:#}"),
    }
    let engine = Engine::new(&config).expect("the engine's configuration is valid");
    let ticked = engine.weak();
    let ticker = std::thread::Builder::new()
        .name(String::from("epoch"))
        .spawn(move || {
            loop {
                std::thread::sleep(TICK);
                let Some(engine) = ticked.upgrade() else {
                    return;
                };
                engine.increment_epoch();
            }
        });
    if let Err(error) = ticker {
        tracing::warn!("the engine's epoch does not advance: {error}");
    }
    engine
});

/// Each component compiled, while one of its users holds it.
static COMPILED: LazyLock<Mutex<HashMap<Hash, Weak<Component>>>> = LazyLock::new(Mutex::default);

/// Returns the engine.
pub(crate) fn engine() -> &'static Engine {
    &ENGINE
}

/// Returns a store of the engine that holds `data`. At each epoch its WebAssembly yields to the
/// runtime and runs on at the next poll; on a runtime of one thread it runs on in place.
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

/// Returns the component `wasm`, whose hash is `hash`, compiled.
///
/// # Errors
///
/// Returns wasmtime's error where `wasm` is no component.
pub(crate) async fn compile(hash: Hash, wasm: Bytes) -> wasmtime::Result<Arc<Component>> {
    if let Some(component) = compiled(hash) {
        return Ok(component);
    }
    let component = crate::blocking(|| Component::new(engine(), &wasm))?;
    let component = Arc::new(component);
    let mut compiled = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
    compiled.retain(|_, held| held.strong_count() > 0);
    compiled.insert(hash, Arc::downgrade(&component));
    Ok(component)
}

/// Returns the component of `hash` where a user holds it compiled.
fn compiled(hash: Hash) -> Option<Arc<Component>> {
    COMPILED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&hash)?
        .upgrade()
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
