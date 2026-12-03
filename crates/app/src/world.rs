//! What a component imports and exports, read from the compiled component.

use std::collections::BTreeSet;

use wasmtime::component::Component;

/// The names of a component's imports and exports, such as `wasi:http/handler@0.3.2`: what it
/// may reach and what it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct World {
    imports: BTreeSet<String>,
    exports: BTreeSet<String>,
}

impl World {
    /// Returns the world of `component`.
    pub(crate) fn of(component: &Component) -> World {
        let engine = component.engine();
        let ty = component.component_type();
        World {
            imports: ty
                .imports(engine)
                .map(|(name, _)| name.to_owned())
                .collect(),
            exports: ty
                .exports(engine)
                .map(|(name, _)| name.to_owned())
                .collect(),
        }
    }

    /// Returns the names the component imports, in order.
    pub fn imports(&self) -> impl Iterator<Item = &str> {
        self.imports.iter().map(String::as_str)
    }

    /// Returns the names the component exports, in order.
    pub fn exports(&self) -> impl Iterator<Item = &str> {
        self.exports.iter().map(String::as_str)
    }
}
