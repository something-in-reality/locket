//! Generates, from locket's WIT root (`crates/locket/wit`), each name and request type the crate
//! carries:
//!
//! - `interface.rs`: a module for each package of the root, with the name of each of its
//!   interfaces as a constant, as a world names it with its version.
//! - `<package>/<interface>.rs`: the request type of each function of the interfaces of the
//!   packages of [`REQUESTS`], as [`requests`] writes them, in the module `<interface>_requests`,
//!   whose items are re-exported by the module that includes the file.
//! - `native.rs`: for each native component of [`NATIVE`], a function named after it that returns
//!   the world its `world.wit` declares.
//! - `error.rs`: the names of the cases of `error` of `locket:kernel/types`, which must be
//!   `retry(string)` then `reject(string)`, as the constants of `Error`.

#![expect(clippy::panic, reason = "a build script fails the build by panicking")]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use heck::{ToShoutySnakeCase, ToSnakeCase};
use wit_parser::{InterfaceId, Resolve, Type, TypeDefKind, WorldId, WorldItem};

mod requests;

/// The packages of the root whose functions are requests that the crate carries.
const REQUESTS: [&str; 5] = ["kernel", "database", "infrastructure", "shell", "nix"];

/// The native components, each with the crate directory that holds its `world.wit`.
const NATIVE: [(&str, &str); 2] = [("kernel", "../kernel"), ("database", "../database")];

/// Where the requests find their types: each record, variant, enum and flags is wit-bindgen's,
/// in `crate::provider::bindings`, except the types `schema` defines itself. A put's body is
/// carried beside the request's value, as each `stream` is.
const TYPES: requests::Types<'static> = requests::Types {
    request: "crate::Request",
    bindings: "crate::provider::bindings",
    own: &[
        (
            "locket:kernel/host",
            "envelope",
            "crate::declaration::Envelope",
        ),
        (
            "locket:infrastructure/machine",
            "provision",
            "crate::provider::machine::Provision",
        ),
        (
            "locket:database/database",
            "put",
            "crate::database::Put<()>",
        ),
        (
            "locket:database/database",
            "offset",
            "crate::database::Offset",
        ),
        (
            "locket:database/database",
            "conflict",
            "crate::database::Conflict",
        ),
        (
            "locket:database/database",
            "start",
            "crate::database::Start",
        ),
        (
            "locket:database/database",
            "expected",
            "crate::database::Expected",
        ),
        ("locket:database/database", "hash", "crate::database::Hash"),
        ("locket:nix/cache", "store-path", "crate::nix::StorePath"),
    ],
};

fn main() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../locket/wit");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets `OUT_DIR`"));
    println!("cargo::rerun-if-changed={}", root.display());
    let mut resolve = Resolve::default();
    resolve
        .push_dir(&root)
        .unwrap_or_else(|error| panic!("the WIT root does not resolve: {error:#}"));

    let mut interfaces = String::new();
    for (_, package) in &resolve.packages {
        let mut module = String::new();
        for interface in package.interfaces.values() {
            module.push_str(&constant(&resolve, *interface));
        }
        let name = &package.name;
        writeln!(
            interfaces,
            "/// The interfaces of `{name}`.\npub mod {} {{\n{module}}}\n",
            name.name.to_snake_case(),
        )
        .expect("a string is written");
    }
    write(&out.join("interface.rs"), &interfaces);
    write(&out.join("error.rs"), &error(&resolve));

    for (_, package) in &resolve.packages {
        if package.name.namespace != "locket" || !REQUESTS.contains(&package.name.name.as_str()) {
            continue;
        }
        let directory = out.join(&package.name.name);
        std::fs::create_dir_all(&directory)
            .unwrap_or_else(|error| panic!("failed to create `{}`: {error}", directory.display()));
        for (name, interface) in &package.interfaces {
            if passes_resource(&resolve, *interface) {
                continue;
            }
            let module = format!("{}_requests", name.to_snake_case());
            let requests = TYPES.requests(&resolve, *interface);
            let written = format!("mod {module} {{\n{requests}}}\n\npub use {module}::*;\n");
            write(&directory.join(format!("{name}.rs")), &written);
        }
    }

    let mut native = String::new();
    for (name, directory) in NATIVE {
        let path = manifest.join(directory).join("world.wit");
        println!("cargo::rerun-if-changed={}", path.display());
        let package = resolve
            .push_file(&path)
            .unwrap_or_else(|error| panic!("`{}` does not resolve: {error:#}", path.display()));
        let world = resolve
            .select_world(&[package], None)
            .unwrap_or_else(|error| panic!("`{}` has no one world: {error:#}", path.display()));
        native.push_str(&world_function(&resolve, world, name, directory));
    }
    write(&out.join("native.rs"), &native);
}

/// Returns whether a function of `interface` takes or returns a resource. Such an interface, as
/// `locket:kernel/apps`, is served on its caller's host alone, so no request of it is carried.
fn passes_resource(resolve: &Resolve, interface: InterfaceId) -> bool {
    let functions = resolve.interfaces[interface].functions.values();
    functions.into_iter().any(|function| {
        let params = function.params.iter().map(|param| &param.ty);
        params
            .chain(&function.result)
            .any(|ty| holds_resource(resolve, ty))
    })
}

/// Returns whether `ty` is or holds a resource.
fn holds_resource(resolve: &Resolve, ty: &Type) -> bool {
    let Type::Id(id) = ty else {
        return false;
    };
    let holds = |ty: &Option<Type>| ty.as_ref().is_some_and(|ty| holds_resource(resolve, ty));
    match &resolve.types[*id].kind {
        TypeDefKind::Handle(_) | TypeDefKind::Resource => true,
        TypeDefKind::Type(ty) | TypeDefKind::Option(ty) | TypeDefKind::List(ty) => {
            holds_resource(resolve, ty)
        }
        TypeDefKind::Result(result) => holds(&result.ok) || holds(&result.err),
        TypeDefKind::Tuple(tuple) => tuple.types.iter().any(|ty| holds_resource(resolve, ty)),
        _ => false,
    }
}

/// Returns the constant named after `interface` whose value is its name with its version.
fn constant(resolve: &Resolve, interface: InterfaceId) -> String {
    let id = resolve.id_of(interface).expect("an interface of a package");
    let name = resolve.interfaces[interface]
        .name
        .as_deref()
        .expect("a named interface");
    format!(
        "/// `{id}`.\npub const {}: &str = {id:?};\n",
        name.to_shouty_snake_case()
    )
}

/// Returns the function `name` that returns the world `world` of `resolve`: each interface it
/// imports, except one that defines types and no functions, and each interface it exports.
fn world_function(resolve: &Resolve, world: WorldId, name: &str, directory: &str) -> String {
    let world = &resolve.worlds[world];
    let interface = |item: &WorldItem| match item {
        WorldItem::Interface { id, .. } => Some(&resolve.interfaces[*id]),
        WorldItem::Function(_) | WorldItem::Type { .. } => None,
    };
    let imports = (world.imports.iter())
        .filter(|(_, item)| {
            interface(item).is_some_and(|i| !i.functions.is_empty() || i.types.is_empty())
        })
        .map(|(key, _)| format!("{:?}", resolve.name_world_key(key)));
    let exports = (world.exports.iter())
        .filter(|(_, item)| interface(item).is_some())
        .map(|(key, _)| format!("{:?}", resolve.name_world_key(key)));
    let list = |names: Vec<String>| names.join(", ");
    format!(
        "/// Returns the world of the native component `{name}`, as `crates/{}/world.wit`\n\
         /// declares it.\n\
         pub fn {name}() -> World {{\n    \
         let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();\n    \
         World {{\n        \
         imports: names(&[{}]),\n        \
         exports: names(&[{}]),\n    \
         }}\n}}\n\n",
        directory.trim_start_matches("../"),
        list(imports.collect()),
        list(exports.collect()),
    )
}

/// Returns the constants of `Error` that name the cases of `error` of `locket:kernel/types`.
fn error(resolve: &Resolve) -> String {
    let kernel = (resolve.packages.iter())
        .find(|(_, package)| package.name.namespace == "locket" && package.name.name == "kernel")
        .map(|(_, package)| package)
        .expect("the WIT root has `locket:kernel`");
    let types = &resolve.interfaces[kernel.interfaces["types"]];
    let error = &resolve.types[types.types["error"]];
    let TypeDefKind::Variant(variant) = &error.kind else {
        panic!("`locket:kernel/types`'s `error` is not a variant");
    };
    let cases: Vec<(&str, Option<Type>)> = (variant.cases.iter())
        .map(|case| (case.name.as_str(), case.ty))
        .collect();
    let [(retry, Some(Type::String)), (reject, Some(Type::String))] = cases.as_slice() else {
        panic!(
            "`locket:kernel/types`'s `error` is not `variant {{ retry(string), reject(string) }}`"
        );
    };
    format!(
        "impl Error {{\n    \
         /// The name of the case of `locket:kernel/types`'s `error` that is [`Error::Retry`].\n    \
         pub const RETRY: &str = {retry:?};\n\n    \
         /// The name of the case of `locket:kernel/types`'s `error` that is [`Error::Reject`].\n    \
         pub const REJECT: &str = {reject:?};\n}}\n"
    )
}

/// Writes `contents` to `path`.
fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents)
        .unwrap_or_else(|error| panic!("`{}` is not written: {error}", path.display()));
}
