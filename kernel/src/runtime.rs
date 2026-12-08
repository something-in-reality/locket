//! The process's one engine, and the components it has compiled, by hash.
//!
//! Every kernel of a process shares the engine, and a component compiled once while any of them
//! runs it. Under the feature `test-utils` the engine also keeps each compilation in wasmtime's
//! cache on disk, which test processes share.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use bytes::Bytes;
use locket::Hash;
use wasmtime::component::Component;
use wasmtime::{Config, Engine};

/// The engine: components with the async ABI.
static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    #[cfg(feature = "test-utils")]
    match wasmtime::Cache::new(wasmtime::CacheConfig::new()) {
        Ok(cache) => {
            config.cache(Some(cache));
        }
        Err(error) => tracing::warn!("wasmtime's cache does not open: {error:#}"),
    }
    Engine::new(&config).expect("the engine's configuration is valid")
});

/// Each component compiled, while one of its users holds it.
static COMPILED: LazyLock<Mutex<HashMap<Hash, Weak<Component>>>> = LazyLock::new(Mutex::default);

/// Returns the engine.
pub(crate) fn engine() -> &'static Engine {
    &ENGINE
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
    let component = tokio::task::spawn_blocking(move || Component::new(engine(), &wasm))
        .await
        .map_err(|error| wasmtime::format_err!("compiling ended: {error}"))??;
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
