//! [`check`]: a component's imports and exports held to its world.

use std::collections::BTreeSet;

use wasmtime::Engine;
use wasmtime::component::Component;
use world::{Direction, World};

/// The packages every component imports, which no world states: Rust's standard library on
/// `wasm32-wasip3` imports `wasi:cli` and `wasi:clocks` whatever the world.
const EVERY: [&str; 3] = ["wasi:cli/", "wasi:clocks/", "wasi:random/"];

/// The interface of the plug's types, which a component imports with any plug line.
const TYPES: &str = "locket:plug/types@1";

/// What a component does that its world does not state.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unstated {
    /// An import the world does not state.
    Import(String),
    /// An export the world does not state.
    Export(String),
    /// An export the world states that the component lacks.
    Missing(String),
}

/// Checks `component`'s imports and exports against `world`, by each name's compatible version.
pub fn check(engine: &Engine, component: &Component, world: &World) -> Result<(), Vec<Unstated>> {
    let stated = |direction| -> BTreeSet<String> {
        world
            .lines
            .iter()
            .filter(|line| line.direction == direction)
            .map(|line| world::key(&line.name()))
            .collect()
    };
    let (imports, exports) = (stated(Direction::Import), stated(Direction::Export));
    let ty = component.component_type();
    let mut unstated = Vec::new();
    for (name, _) in ty.imports(engine) {
        let key = world::key(name);
        let every = key == TYPES || EVERY.iter().any(|package| name.starts_with(package));
        if !every && !imports.contains(&key) {
            unstated.push(Unstated::Import(name.to_owned()));
        }
    }
    let actual: BTreeSet<String> = ty.exports(engine).map(|(name, _)| world::key(name)).collect();
    unstated.extend(actual.difference(&exports).cloned().map(Unstated::Export));
    unstated.extend(exports.difference(&actual).cloned().map(Unstated::Missing));
    if unstated.is_empty() {
        Ok(())
    } else {
        unstated.sort();
        Err(unstated)
    }
}
