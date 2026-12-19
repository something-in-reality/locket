//! The interfaces of a WIT world, as `schema`'s build script and `manifest` count them.

use wit_parser::{Resolve, WorldId, WorldItem, WorldKey};

/// Returns the interfaces that the world `world` of `resolve` imports and exports, each named
/// with its version. An imported interface that defines types and no functions only names types:
/// the kernel links it empty, and it is not counted. An exported interface is always counted,
/// whatever it contains, because it declares what the component provides.
pub(crate) fn interfaces(resolve: &Resolve, world: WorldId) -> (Vec<String>, Vec<String>) {
    let world = &resolve.worlds[world];
    let import = |(key, item): (&WorldKey, &WorldItem)| match item {
        WorldItem::Interface { id, .. }
            if !resolve.interfaces[*id].functions.is_empty()
                || resolve.interfaces[*id].types.is_empty() =>
        {
            Some(resolve.name_world_key(key))
        }
        _ => None,
    };
    let export = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    (
        world.imports.iter().filter_map(import).collect(),
        world.exports.iter().filter_map(export).collect(),
    )
}
