//! Writes the request of each function of locket's own interfaces, from their WIT.
//!
//! Each function of an interface of [`PACKAGES`] is a struct named for the function, whose fields
//! are its parameters in order, a unit struct where it has none, and its `impl Request`: the
//! interface, the function, and the `ok` of its result as the response. A `stream` or a `future`
//! is carried beside the value, and is neither a field nor in a response. A package's requests
//! are written to `<package>.rs` in `OUT_DIR`, a module of its own whose items the module that
//! includes it exports.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use heck::{ToSnakeCase, ToUpperCamelCase};
use wit_parser::{Docs, Function, InterfaceId, Resolve, Type, TypeDefKind, TypeOwner};

/// The WIT packages of the requests, each after those it uses.
const PACKAGES: [&str; 11] = [
    "component.wit",
    "provider.wit",
    "machine.wit",
    "dns.wit",
    "bucket.wit",
    "account.wit",
    "cost.wit",
    "kernel.wit",
    "ssh.wit",
    "nix.wit",
    "object.wit",
];

/// The types of the WIT that are `schema`'s own, by interface and name, and the Rust type of
/// each. Every other named type is wit-bindgen's, generated in `crate::provider::bindings`.
const OWN: [(&str, &str, &str); 2] = [
    (
        "locket:kernel/kernel@2.0.0",
        "signed",
        "crate::declaration::Signed",
    ),
    (
        "locket:nix/store@2.0.0",
        "store-path",
        "crate::nix::StorePath",
    ),
];

fn main() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../locket/wit");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets `OUT_DIR`"));
    let mut resolve = Resolve::default();
    for package in PACKAGES {
        let path = directory.join(package);
        println!("cargo::rerun-if-changed={}", path.display());
        resolve
            .push_file(&path)
            .unwrap_or_else(|error| panic!("`{package}` does not resolve: {error:#}"));
    }
    for (_, package) in &resolve.packages {
        let mut written = String::from("mod requests {\n");
        for interface in package.interfaces.values() {
            for function in resolve.interfaces[*interface].functions.values() {
                written.push_str(&request(&resolve, *interface, function));
            }
        }
        written.push_str("}\n\npub use requests::*;\n");
        let file = out.join(format!("{}.rs", package.name.name));
        std::fs::write(&file, written)
            .unwrap_or_else(|error| panic!("`{}` is not written: {error}", file.display()));
    }
}

/// Returns the struct of a call of `function` of `interface`, and its `impl Request`.
fn request(resolve: &Resolve, interface: InterfaceId, function: &Function) -> String {
    let id = resolve.id_of(interface).expect("an interface of a package");
    let name = function.name.to_upper_camel_case();
    let fields: Vec<(String, String)> = (function.params.iter())
        .filter_map(|param| Some((param.name.to_snake_case(), rust(resolve, &param.ty)?)))
        .collect();
    let response = match function.result {
        Some(Type::Id(result)) => match &resolve.types[result].kind {
            TypeDefKind::Result(result) => (result.ok.as_ref())
                .and_then(|ok| rust(resolve, ok))
                .unwrap_or_else(|| "()".to_owned()),
            _ => panic!("`{id}/{}` answers no `result`", function.name),
        },
        _ => panic!("`{id}/{}` answers no `result`", function.name),
    };

    let mut code = format!("/// Calls `{}` of `{id}`.\n///\n", function.name);
    code.push_str(&docs(&function.docs));
    code.push_str(
        "#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, \
         postcard_schema::Schema)]\n",
    );
    if fields.is_empty() {
        writeln!(code, "pub struct {name};").expect("a string is written");
    } else {
        writeln!(code, "pub struct {name} {{").expect("a string is written");
        for (field, ty) in &fields {
            writeln!(
                code,
                "    /// The parameter `{field}`.\n    pub {field}: {ty},"
            )
            .expect("a string is written");
        }
        code.push_str("}\n");
    }
    write!(
        code,
        "\nimpl crate::native::Request for {name} {{\n    \
         const INTERFACE: &'static str = {id:?};\n    \
         const FUNCTION: &'static str = {:?};\n    \
         type Response = {response};\n}}\n\n",
        function.name,
    )
    .expect("a string is written");
    code
}

/// Returns the Rust type of a WIT value; `None` for a `stream` or a `future`, which is carried
/// beside the value, and for a tuple of them alone.
fn rust(resolve: &Resolve, ty: &Type) -> Option<String> {
    Some(match ty {
        Type::Bool => "bool".to_owned(),
        Type::U8 => "u8".to_owned(),
        Type::U16 => "u16".to_owned(),
        Type::U32 => "u32".to_owned(),
        Type::U64 => "u64".to_owned(),
        Type::S8 => "i8".to_owned(),
        Type::S16 => "i16".to_owned(),
        Type::S32 => "i32".to_owned(),
        Type::S64 => "i64".to_owned(),
        Type::F32 => "f32".to_owned(),
        Type::F64 => "f64".to_owned(),
        Type::Char => "char".to_owned(),
        Type::String => "String".to_owned(),
        Type::ErrorContext => panic!("an error context is not carried"),
        Type::Id(id) => {
            let def = &resolve.types[*id];
            let owner = match def.owner {
                TypeOwner::Interface(owner) => resolve.id_of(owner),
                TypeOwner::World(_) | TypeOwner::None => None,
            };
            if let Some((_, _, own)) = OWN.iter().find(|(interface, name, _)| {
                owner.as_deref() == Some(*interface) && def.name.as_deref() == Some(*name)
            }) {
                return Some((*own).to_owned());
            }
            match &def.kind {
                TypeDefKind::Type(ty) => return rust(resolve, ty),
                TypeDefKind::Option(ty) => format!("Option<{}>", value(resolve, ty)),
                TypeDefKind::List(ty) => format!("Vec<{}>", value(resolve, ty)),
                TypeDefKind::Tuple(tuple) => {
                    let items: Vec<String> = (tuple.types.iter())
                        .filter_map(|ty| rust(resolve, ty))
                        .collect();
                    if items.is_empty() {
                        return None;
                    }
                    format!("({},)", items.join(", "))
                }
                TypeDefKind::Stream(_) | TypeDefKind::Future(_) => return None,
                TypeDefKind::Record(_)
                | TypeDefKind::Variant(_)
                | TypeDefKind::Enum(_)
                | TypeDefKind::Flags(_) => bindings(resolve, def.owner, def.name.as_deref()),
                other => panic!("a {} is not carried", other.as_str()),
            }
        }
    })
}

/// Returns the Rust type of `ty`, which is no `stream` or `future`.
fn value(resolve: &Resolve, ty: &Type) -> String {
    rust(resolve, ty).expect("a stream or a future is carried beside a value, not in one")
}

/// Returns the path of wit-bindgen's type of the named type `name` of `owner`, as
/// `crate::provider::bindings` generates it.
fn bindings(resolve: &Resolve, owner: TypeOwner, name: Option<&str>) -> String {
    let (TypeOwner::Interface(owner), Some(name)) = (owner, name) else {
        panic!("a type of no interface is not carried");
    };
    let interface = &resolve.interfaces[owner];
    let package = &resolve.packages[interface.package.expect("an interface of a package")].name;
    format!(
        "crate::provider::bindings::{}::{}::{}::{}",
        package.namespace.to_snake_case(),
        package.name.to_snake_case(),
        (interface.name.as_deref())
            .expect("a named interface")
            .to_snake_case(),
        name.to_upper_camel_case(),
    )
}

/// Returns `docs` as rustdoc.
fn docs(docs: &Docs) -> String {
    let contents = docs.contents.as_deref().unwrap_or_default();
    contents
        .lines()
        .map(|line| format!("/// {line}\n"))
        .collect()
}
