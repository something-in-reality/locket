//! The request type of each function of a WIT interface, as the build script writes them.
//!
//! A function is a struct named after it, with its parameters as fields, and an `impl Request` with
//! the `ok` type of its result as the response. A `stream` or a `future` is carried beside the
//! value, and is neither a field nor part of a response.
//!
//! A request names the first version of the interface that has the function: the one that its `@since` says,
//! or else `<major>.0.0`. So a component that was built with an earlier version answers it.

use std::fmt::Write as _;

use heck::{ToSnakeCase, ToUpperCamelCase};
use wit_parser::{Docs, Function, InterfaceId, Resolve, Stability, Type, TypeDefKind, TypeOwner};

pub(crate) struct Types<'a> {
    pub(crate) request: &'a str,
    pub(crate) interface: &'a str,
    /// The Rust type of each record, variant, enum and flags, by its interface and name.
    pub(crate) own: &'a [(&'a str, &'a str, &'a str)],
}

impl Types<'_> {
    pub(crate) fn requests(&self, resolve: &Resolve, interface: InterfaceId) -> String {
        let functions = resolve.interfaces[interface].functions.values();
        functions
            .map(|function| self.request(resolve, interface, function))
            .collect()
    }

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
        let first = first(resolve, interface, function);
        write!(
            code,
            "\nimpl {} for {name} {{\n    \
             const INTERFACE: {interface} = {interface}::read({first:?});\n    \
             const FUNCTION: &'static str = {:?};\n    \
             type Response = {response};\n}}\n\n",
            self.request,
            function.name,
            interface = self.interface,
        )
        .expect("a string is written");
        code
    }

    /// Returns the Rust type of a WIT value, or `None` for a `stream` or a `future`, and a tuple of
    /// them alone.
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
                        panic!(
                            "`{}` has no Rust type",
                            def.name.as_deref().unwrap_or_default()
                        )
                    }
                    other => panic!("a {} is not carried", other.as_str()),
                }
            }
        })
    }

    fn value(&self, resolve: &Resolve, ty: &Type) -> String {
        self.rust(resolve, ty)
            .expect("a stream or a future is carried beside a value, not in one")
    }
}

fn docs(docs: &Docs) -> String {
    let contents = docs.contents.as_deref().unwrap_or_default();
    contents
        .lines()
        .map(|line| format!("/// {line}\n"))
        .collect()
}

/// Returns the name of `interface` at the first version that has `function`.
fn first(resolve: &Resolve, interface: InterfaceId, function: &Function) -> String {
    let interface = &resolve.interfaces[interface];
    let package = interface.package.expect("an interface of a package");
    let mut package = resolve.packages[package].name.clone();
    if let Some(version) = &mut package.version {
        match &function.stability {
            Stability::Stable { since, .. } => *version = since.clone(),
            _ if version.pre.is_empty() => (version.minor, version.patch) = (0, 0),
            _ => {}
        }
    }
    package.interface_id(interface.name.as_deref().expect("a named interface"))
}
