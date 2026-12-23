//! Generates, from locket's WIT root (`core/locket/wit`), each name and request type the crate
//! carries:
//!
//! - `interface.rs`: a module for each package of the root, with each of its interfaces as a
//!   constant `Interface`, as a world names it with its version.
//! - `<package>/<interface>.rs`: the request type of each function of the interfaces of the
//!   packages of [`REQUESTS`], or of its one interface, as [`requests`] writes them, in the module
//!   `<interface>_requests`, whose items are re-exported by the module that includes the file.
//! - `native.rs`: for each native component of [`NATIVE`], a function that returns the world its
//!   `world.wit` declares.
//! - `error.rs`: the names of the cases of `error` of `locket:kernel/types`, which must be
//!   `retry(string)` then `reject(string)`, as the constants of `Error`.

#![expect(clippy::panic, reason = "a build script fails the build by panicking")]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use heck::{ToShoutySnakeCase, ToSnakeCase};
use wit_parser::{InterfaceId, Resolve, Type, TypeDefKind, WorldId};

mod requests;
mod world;

/// The packages of the root, and the one interface of a package, whose functions are requests that the
/// crate carries.
const REQUESTS: [&str; 6] = [
    "kernel",
    "database",
    "key/seal",
    "controller",
    "programs",
    "builder",
];

/// The function of each native component, and the crate directory that holds its `world.wit`.
const NATIVE: [(&str, &str); 3] = [
    ("kernel", "../kernel"),
    ("database", "../database"),
    ("unsafe_", "../unsafe"),
];

/// Where the requests find their types, each of which `schema` defines itself. A put's file is
/// carried beside the request's value, as each `stream` is.
const TYPES: requests::Types<'static> = requests::Types {
    request: "crate::Request",
    interface: "crate::Interface",
    own: &[
        (
            "locket:kernel/host",
            "envelope",
            "crate::declaration::Envelope",
        ),
        ("locket:kernel/host", "signed", "crate::declaration::Signed"),
        (
            "locket:database/types",
            "position",
            "crate::database::Position",
        ),
        ("locket:database/read", "start", "crate::database::Start"),
        ("locket:database/read", "page", "crate::database::Page"),
        ("locket:database/write", "put", "crate::database::Put<()>"),
        (
            "locket:database/write",
            "conflict",
            "crate::database::Conflict",
        ),
        (
            "locket:database/write",
            "expected",
            "crate::database::Expected",
        ),
        (
            "locket:programs/unsafe",
            "command",
            "crate::programs::Command",
        ),
        ("locket:programs/login", "screen", "crate::programs::Screen"),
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
        let within = &package.name.name;
        let carried = |interface: &str| {
            REQUESTS.contains(&within.as_str())
                || REQUESTS.contains(&format!("{within}/{interface}").as_str())
        };
        if package.name.namespace != "locket"
            || !package.interfaces.keys().any(|name| carried(name))
        {
            continue;
        }
        let directory = out.join(within);
        std::fs::create_dir_all(&directory)
            .unwrap_or_else(|error| panic!("failed to create `{}`: {error}", directory.display()));
        for (name, interface) in &package.interfaces {
            if !carried(name) || passes_resource(&resolve, *interface) {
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

/// Returns the constant `Interface` named after `interface`, with its version.
fn constant(resolve: &Resolve, interface: InterfaceId) -> String {
    let id = resolve.id_of(interface).expect("an interface of a package");
    let name = resolve.interfaces[interface]
        .name
        .as_deref()
        .expect("a named interface");
    format!(
        "/// `{id}`.\npub const {}: super::Interface = super::Interface::from_static({id:?});\n",
        name.to_shouty_snake_case()
    )
}

/// Returns the function `name` that returns the world `world` of `resolve`, whose interfaces
/// [`world::interfaces`] counts.
fn world_function(resolve: &Resolve, world: WorldId, name: &str, directory: &str) -> String {
    let (imports, exports) = world::interfaces(resolve, world);
    let list = |names: Vec<String>| {
        let interfaces: Vec<String> = (names.iter())
            .map(|name| format!("Interface::from_static({name:?})"))
            .collect();
        interfaces.join(", ")
    };
    format!(
        "/// Returns the world of the native component that `core/{}/world.wit` declares.\n\
         pub fn {name}() -> World {{\n    \
         World {{\n        \
         imports: vec![{}],\n        \
         exports: vec![{}],\n    \
         }}\n}}\n\n",
        directory.trim_start_matches("../"),
        list(imports),
        list(exports),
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
