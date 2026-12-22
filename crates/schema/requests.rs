//! The request type of each function of a WIT interface, as `schema`'s build script and the
//! tests' build script write them.
//!
//! A function becomes a struct named after it, with its parameters as fields in order, or a unit
//! struct if it has none, and an `impl Request` that specifies the interface, the function, and
//! the `ok` type of its result as the response. A `stream` or a `future` is carried alongside the
//! value, and is neither a field nor part of a response. A record, variant, enum or flags is the
//! type that bindgen generates for it, unless [`Types::own`] names another; a type that holds a
//! stream is carried only as the type [`Types::own`] names, which omits the stream.

use std::fmt::Write as _;

use heck::{ToSnakeCase, ToUpperCamelCase};
use wit_parser::{Docs, Function, InterfaceId, Resolve, Type, TypeDefKind, TypeOwner};

/// Where the requests find the types they carry.
pub(crate) struct Types<'a> {
    /// The trait `Request`.
    pub(crate) request: &'a str,
    /// The type `Interface`.
    pub(crate) interface: &'a str,
    /// The module in which bindgen generates the types of the WIT, or `None` where each that a request
    /// carries is one of [`own`](Types::own).
    pub(crate) bindings: Option<&'a str>,
    /// The WIT types defined elsewhere, by interface at any version and name, with the Rust type
    /// of each.
    pub(crate) own: &'a [(&'a str, &'a str, &'a str)],
}

impl Types<'_> {
    /// Returns the requests of the functions of `interface` in `resolve`.
    pub(crate) fn requests(&self, resolve: &Resolve, interface: InterfaceId) -> String {
        let functions = resolve.interfaces[interface].functions.values();
        functions
            .map(|function| self.request(resolve, interface, function))
            .collect()
    }

    /// Returns the struct for a call to `function` of `interface`, and its `impl Request`.
    fn request(&self, resolve: &Resolve, interface: InterfaceId, function: &Function) -> String {
        let id = resolve.id_of(interface).expect("an interface of a package");
        let name = function.name.to_upper_camel_case();
        let fields: Vec<(String, String)> = (function.params.iter())
            .filter_map(|param| Some((param.name.to_snake_case(), self.rust(resolve, &param.ty)?)))
            .collect();
        let response = match function.result {
            Some(Type::Id(result)) => match &resolve.types[result].kind {
                TypeDefKind::Result(result) => (result.ok.as_ref())
                    .and_then(|ok| self.rust(resolve, ok))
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
            "\nimpl {} for {name} {{\n    \
             const INTERFACE: {interface} = {interface}::from_static({id:?});\n    \
             const FUNCTION: &'static str = {:?};\n    \
             type Response = {response};\n}}\n\n",
            self.request,
            function.name,
            interface = self.interface,
        )
        .expect("a string is written");
        code
    }

    /// Returns the Rust type of a WIT value, or `None` for a `stream` or a `future`, which is
    /// carried alongside the value, and for a tuple that contains only streams and futures.
    fn rust(&self, resolve: &Resolve, ty: &Type) -> Option<String> {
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
                let owner = owner
                    .as_deref()
                    .map(|owner| owner.split('@').next().unwrap_or(owner));
                if let Some((_, _, own)) = self.own.iter().find(|(interface, name, _)| {
                    owner == Some(*interface) && def.name.as_deref() == Some(*name)
                }) {
                    return Some((*own).to_owned());
                }
                match &def.kind {
                    TypeDefKind::Type(ty) => return self.rust(resolve, ty),
                    TypeDefKind::Option(ty) => format!("Option<{}>", self.value(resolve, ty)),
                    TypeDefKind::List(ty) => format!("Vec<{}>", self.value(resolve, ty)),
                    TypeDefKind::Result(result) => {
                        let part = |ty: Option<&Type>| {
                            ty.map_or_else(|| "()".to_owned(), |ty| self.value(resolve, ty))
                        };
                        format!(
                            "Result<{}, {}>",
                            part(result.ok.as_ref()),
                            part(result.err.as_ref())
                        )
                    }
                    TypeDefKind::Tuple(tuple) => {
                        let items: Vec<String> = (tuple.types.iter())
                            .filter_map(|ty| self.rust(resolve, ty))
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
                    | TypeDefKind::Flags(_) => {
                        self.bindings(resolve, def.owner, def.name.as_deref())
                    }
                    other => panic!("a {} is not carried", other.as_str()),
                }
            }
        })
    }

    /// Returns the Rust type of `ty`, which is not a `stream` or a `future`.
    fn value(&self, resolve: &Resolve, ty: &Type) -> String {
        self.rust(resolve, ty)
            .expect("a stream or a future is carried beside a value, not in one")
    }

    /// Returns the path of bindgen's type for the type `name` of `owner`.
    fn bindings(&self, resolve: &Resolve, owner: TypeOwner, name: Option<&str>) -> String {
        let (TypeOwner::Interface(owner), Some(name)) = (owner, name) else {
            panic!("a type of no interface is not carried");
        };
        let bindings = (self.bindings).unwrap_or_else(|| panic!("`{name}` has no Rust type"));
        let interface = &resolve.interfaces[owner];
        let package = &resolve.packages[interface.package.expect("an interface of a package")].name;
        format!(
            "{}::{}::{}::{}::{}",
            bindings,
            package.namespace.to_snake_case(),
            package.name.to_snake_case(),
            (interface.name.as_deref())
                .expect("a named interface")
                .to_snake_case(),
            name.to_upper_camel_case(),
        )
    }
}

/// Returns `docs` as rustdoc.
fn docs(docs: &Docs) -> String {
    let contents = docs.contents.as_deref().unwrap_or_default();
    contents
        .lines()
        .map(|line| format!("/// {line}\n"))
        .collect()
}
