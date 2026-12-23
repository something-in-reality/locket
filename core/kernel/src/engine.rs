//! The process's one engine, the stores of its instances, and the components it has compiled.
//! wasmtime caches each compilation under the directory that systemd names in `CACHE_DIRECTORY`, or
//! else its own.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use bytes::Bytes;
use parking_lot::Mutex;
use schema::database::Hash;
use wasmtime::component::Component;
use wasmtime::{Cache, CacheConfig, Config, Engine, Store, UpdateDeadline};

/// The longest a guest computes before its store yields the worker to the runtime.
const TICK: Duration = Duration::from_millis(10);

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

/// Each component that an instance still uses, by the hash of its file, so that a process compiles
/// it once.
static COMPILED: LazyLock<Mutex<HashMap<Hash, Weak<Component>>>> = LazyLock::new(Mutex::default);

pub(crate) fn create() -> Result<(), &'static (dyn std::error::Error + Send + Sync)> {
    ENGINE.as_ref().map(|_| ()).map_err(AsRef::as_ref)
}

pub(crate) fn engine() -> &'static Engine {
    ENGINE
        .as_ref()
        .expect("a kernel starts once the engine is created")
}

/// Returns a store that contains `data`. At each epoch its guest yields to the runtime, or goes on
/// if `ordered`, so that no timer of the operating system orders the tasks of a simulation.
pub(crate) fn store<T: 'static>(data: T, ordered: bool) -> Store<T> {
    let mut store = Store::new(engine(), data);
    store.set_epoch_deadline(1);
    if ordered {
        store.epoch_deadline_callback(|_| Ok(UpdateDeadline::Continue(1)));
    } else {
        store.epoch_deadline_async_yield_and_update(1);
    }
    store
}

pub(crate) async fn compile(hash: Hash, wasm: Bytes) -> wasmtime::Result<Arc<Component>> {
    if let Some(component) = compiled(hash) {
        return Ok(component);
    }
    let component = crate::blocking(|| Component::new(engine(), &wasm))?;
    let component = Arc::new(component);
    let mut compiled = COMPILED.lock();
    compiled.retain(|_, weak| weak.strong_count() > 0);
    compiled.insert(hash, Arc::downgrade(&component));
    Ok(component)
}

fn compiled(hash: Hash) -> Option<Arc<Component>> {
    COMPILED.lock().get(&hash)?.upgrade()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use wasmtime::{Instance, Module};

    use super::*;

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
            let mut store = store((), false);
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
