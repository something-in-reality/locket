//! Generates the values and requests for the interfaces of the test guests from their WIT, the
//! same way `schema`'s build script generates locket's own.
//!
//! Each guest in `tests/guests` that has a `wit` directory is resolved together with its `deps`.
//! Each function in an interface of the guests' own packages (any namespace except `wasi:` and
//! `locket:`) becomes a struct named after the function, with the parameters as fields in order,
//! or a unit struct if it has none. The struct implements `Request` with the interface, the
//! function, and the `ok` type of the function's result as the response. A `stream` or a
//! `future` is passed alongside the value, and is neither a field nor part of a response. Each
//! record, variant and enum used by those functions becomes a serde type of the same shape, in
//! the module for its interface: `error-code` in `wasi:sockets/types` becomes
//! `wasi::sockets::types::ErrorCode`. `error` in `locket:component/types` maps to
//! [`schema::Error`]. The output is written to `guests.rs` in `OUT_DIR`, as nested modules.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use heck::{ToSnakeCase, ToUpperCamelCase};
use wit_parser::{Docs, Function, InterfaceId, Resolve, Type, TypeDefKind, TypeId, TypeOwner};

/// The namespaces of packages whose interfaces the guests import rather than define.
const IMPORTED: [&str; 2] = ["wasi", "locket"];

/// The error type returned by every function of a component's interface, which maps to
/// `schema`'s.
const ERROR: (&str, &str, &str) = ("locket:component/types@1.0.0", "error", "schema::Error");

/// The items of each module, keyed by module path and then by item name.
type Modules = BTreeMap<Vec<String>, BTreeMap<String, String>>;

fn main() {
    let guests = Path::new(env!("CARGO_MANIFEST_DIR")).join("guests");
    println!("cargo::rerun-if-changed={}", guests.join("wit").display());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets `OUT_DIR`"));
    let mut directories: Vec<PathBuf> = std::fs::read_dir(&guests)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", guests.display()))
        .flatten()
        .map(|entry| entry.path().join("wit"))
        .filter(|wit| wit.join("world.wit").is_file())
        .collect();
    directories.sort();
    let mut modules = Modules::new();
    for directory in directories {
        println!("cargo::rerun-if-changed={}", directory.display());
        let mut resolve = Resolve::default();
        resolve.push_dir(&directory).unwrap_or_else(|error| {
            panic!("`{}` does not resolve: {error:#}", directory.display())
        });
        let mut writer = Writer {
            resolve: &resolve,
            modules: &mut modules,
        };
        for (interface, _) in &resolve.interfaces {
            if writer.own(interface) {
                writer.requests(interface);
            }
        }
    }
    let mut written = String::new();
    write_modules(&modules, &mut Vec::new(), &mut written);
    let file = out.join("guests.rs");
    std::fs::write(&file, written)
        .unwrap_or_else(|error| panic!("`{}` is not written: {error}", file.display()));
}

/// Writes the items of one guest's resolve into the modules.
struct Writer<'a> {
    resolve: &'a Resolve,
    modules: &'a mut Modules,
}

impl Writer<'_> {
    /// Returns whether `interface` belongs to a guest's own package.
    fn own(&self, interface: InterfaceId) -> bool {
        let interface = &self.resolve.interfaces[interface];
        let Some(package) = interface.package else {
            return false;
        };
        let namespace = &self.resolve.packages[package].name.namespace;
        interface.name.is_some() && !IMPORTED.contains(&namespace.as_str())
    }

    /// Returns the module path of `interface`: its namespace, package and name.
    fn module(&self, interface: InterfaceId) -> Vec<String> {
        let interface = &self.resolve.interfaces[interface];
        let package = interface.package.expect("an interface of a package");
        let name = &self.resolve.packages[package].name;
        let own = interface.name.as_deref().expect("a named interface");
        vec![
            name.namespace.to_snake_case(),
            name.name.to_snake_case(),
            own.to_snake_case(),
        ]
    }

    /// Adds `code` as the item `name` of `module`, unless that item already exists.
    fn add(&mut self, module: Vec<String>, name: String, code: String) {
        self.modules
            .entry(module)
            .or_default()
            .entry(name)
            .or_insert(code);
    }

    /// Adds the request of each function of `interface`.
    fn requests(&mut self, interface: InterfaceId) {
        let resolve = self.resolve;
        for function in resolve.interfaces[interface].functions.values() {
            let (name, code) = self.request(interface, function);
            self.add(self.module(interface), name, code);
        }
    }

    /// Returns the name of the struct for a call to `function` of `interface`, and the code of
    /// the struct and its `impl Request`.
    fn request(&mut self, interface: InterfaceId, function: &Function) -> (String, String) {
        let resolve = self.resolve;
        let id = resolve.id_of(interface).expect("an interface of a package");
        let name = function.name.to_upper_camel_case();
        let fields: Vec<(String, String, Docs)> = (function.params.iter())
            .filter_map(|param| {
                let ty = self.rust(&param.ty)?;
                Some((field(&param.name), ty, Docs::default()))
            })
            .collect();
        let response = match function.result {
            Some(Type::Id(result)) => match &resolve.types[result].kind {
                TypeDefKind::Result(result) => (result.ok.as_ref())
                    .and_then(|ok| self.rust(ok))
                    .unwrap_or_else(|| "()".to_owned()),
                _ => panic!("`{id}/{}` answers no `result`", function.name),
            },
            _ => panic!("`{id}/{}` answers no `result`", function.name),
        };
        let mut code = format!("/// Calls `{}` of `{id}`.\n///\n", function.name);
        code.push_str(&docs(&function.docs));
        code.push_str(&structure(&name, &fields));
        write!(
            code,
            "\nimpl schema::native::Request for {name} {{\n    \
             const INTERFACE: &'static str = {id:?};\n    \
             const FUNCTION: &'static str = {:?};\n    \
             type Response = {response};\n}}\n",
            function.name,
        )
        .expect("a string is written");
        (name, code)
    }

    /// Returns the Rust type of a WIT value. Returns `None` for a `stream` or a `future`, which
    /// is passed alongside the value, and for a tuple that contains only those.
    fn rust(&mut self, ty: &Type) -> Option<String> {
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
            Type::Char => "char".to_owned(),
            Type::String => "String".to_owned(),
            Type::F32 | Type::F64 => panic!("a float has no `Eq`, and is not carried here"),
            Type::ErrorContext => panic!("an error context is not carried"),
            Type::Id(id) => return self.named(*id),
        })
    }

    /// Returns the Rust type of the WIT type `id`.
    fn named(&mut self, id: TypeId) -> Option<String> {
        let resolve = self.resolve;
        let def = &resolve.types[id];
        let owner = match def.owner {
            TypeOwner::Interface(owner) => Some(owner),
            TypeOwner::World(_) | TypeOwner::None => None,
        };
        let interface = owner.and_then(|owner| resolve.id_of(owner));
        if interface.as_deref() == Some(ERROR.0) && def.name.as_deref() == Some(ERROR.1) {
            return Some(ERROR.2.to_owned());
        }
        Some(match &def.kind {
            TypeDefKind::Type(ty) => return self.rust(ty),
            TypeDefKind::Option(ty) => format!("Option<{}>", self.value(ty)),
            TypeDefKind::List(ty) => format!("Vec<{}>", self.value(ty)),
            TypeDefKind::Result(result) => {
                let ok = result
                    .ok
                    .as_ref()
                    .map_or_else(|| "()".to_owned(), |ok| self.value(ok));
                let err =
                    (result.err.as_ref()).map_or_else(|| "()".to_owned(), |err| self.value(err));
                format!("Result<{ok}, {err}>")
            }
            TypeDefKind::Tuple(tuple) => {
                let items: Vec<String> = (tuple.types.iter())
                    .filter_map(|ty| self.rust(ty))
                    .collect();
                if items.is_empty() {
                    return None;
                }
                format!("({},)", items.join(", "))
            }
            TypeDefKind::Stream(_) | TypeDefKind::Future(_) => return None,
            TypeDefKind::Record(_) | TypeDefKind::Variant(_) | TypeDefKind::Enum(_) => {
                let owner = owner.expect("a named type of an interface");
                let name = def
                    .name
                    .as_deref()
                    .expect("a named type")
                    .to_upper_camel_case();
                let module = self.module(owner);
                let path = format!("crate::guests::{}::{name}", module.join("::"));
                let items = self.modules.get(&module);
                let defined = items.is_some_and(|items| items.contains_key(&name));
                if !defined {
                    let code = self.definition(id, &name);
                    self.add(module, name, code);
                }
                path
            }
            other => panic!("a {} is not carried", other.as_str()),
        })
    }

    /// Returns the Rust type of `ty`, which must not be a `stream` or `future`.
    fn value(&mut self, ty: &Type) -> String {
        self.rust(ty)
            .expect("a stream or a future is carried beside a value, not in one")
    }

    /// Returns the definition of the record, variant or enum `id`, named `name`.
    fn definition(&mut self, id: TypeId, name: &str) -> String {
        let def = &self.resolve.types[id];
        let owner = match def.owner {
            TypeOwner::Interface(owner) => self.resolve.id_of(owner),
            TypeOwner::World(_) | TypeOwner::None => None,
        };
        let wit = def.name.as_deref().unwrap_or_default();
        let mut code = format!("/// `{wit}` of `{}`.\n///\n", owner.unwrap_or_default());
        code.push_str(&docs(&def.docs));
        match &def.kind {
            TypeDefKind::Record(record) => {
                let fields: Vec<(String, String, Docs)> = (record.fields.iter())
                    .map(|one| (field(&one.name), self.value(&one.ty), one.docs.clone()))
                    .collect();
                code.push_str(&structure(name, &fields));
            }
            TypeDefKind::Variant(variant) => {
                let cases: Vec<(String, Option<String>, Docs)> = (variant.cases.iter())
                    .map(|case| {
                        let ty = case.ty.as_ref().map(|ty| self.value(ty));
                        (case.name.to_upper_camel_case(), ty, case.docs.clone())
                    })
                    .collect();
                code.push_str(&enumeration(name, &cases));
            }
            TypeDefKind::Enum(enumerated) => {
                let cases: Vec<(String, Option<String>, Docs)> = (enumerated.cases.iter())
                    .map(|case| (case.name.to_upper_camel_case(), None, case.docs.clone()))
                    .collect();
                code.push_str(&enumeration(name, &cases));
            }
            other => panic!("a {} is no definition", other.as_str()),
        }
        code
    }
}

/// The derives of every generated type.
const DERIVES: &str = "#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, \
                       serde::Deserialize, postcard_schema::Schema)]\n";

/// Returns the struct `name` with `fields`, each given as its name, type and docs. Returns a unit
/// struct if `fields` is empty.
fn structure(name: &str, fields: &[(String, String, Docs)]) -> String {
    let mut code = DERIVES.to_owned();
    if fields.is_empty() {
        writeln!(code, "pub struct {name};").expect("a string is written");
        return code;
    }
    writeln!(code, "pub struct {name} {{").expect("a string is written");
    for (field, ty, field_docs) in fields {
        let documented = docs(field_docs);
        if documented.is_empty() {
            writeln!(
                code,
                "    /// The field `{}`.",
                field.trim_start_matches("r#")
            )
            .expect("a string is written");
        } else {
            code.push_str(&indented(&documented));
        }
        writeln!(code, "    pub {field}: {ty},").expect("a string is written");
    }
    code.push_str("}\n");
    code
}

/// Returns the enum `name` with `cases`, each given as its name, payload and docs.
fn enumeration(name: &str, cases: &[(String, Option<String>, Docs)]) -> String {
    let mut code = DERIVES.to_owned();
    writeln!(code, "pub enum {name} {{").expect("a string is written");
    for (case, payload, case_docs) in cases {
        let documented = docs(case_docs);
        if documented.is_empty() {
            writeln!(code, "    /// The case `{case}`.").expect("a string is written");
        } else {
            code.push_str(&indented(&documented));
        }
        match payload {
            Some(ty) => writeln!(code, "    {case}({ty}),"),
            None => writeln!(code, "    {case},"),
        }
        .expect("a string is written");
    }
    code.push_str("}\n");
    code
}

/// Returns the Rust field name for the WIT name `name`, escaped if it is a Rust keyword.
fn field(name: &str) -> String {
    let name = name.to_snake_case();
    let keywords = [
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "static", "struct", "trait", "true", "type", "unsafe",
        "use", "where", "while", "yield",
    ];
    match keywords.contains(&name.as_str()) {
        true => format!("r#{name}"),
        false => name,
    }
}

/// Returns `docs` as rustdoc.
fn docs(docs: &Docs) -> String {
    let contents = docs.contents.as_deref().unwrap_or_default();
    contents
        .lines()
        .map(|line| match line.trim_end() {
            "" => "///\n".to_owned(),
            line => format!("/// {line}\n"),
        })
        .collect()
}

/// Returns `code` indented by four spaces.
fn indented(code: &str) -> String {
    code.lines().map(|line| format!("    {line}\n")).collect()
}

/// Writes the modules of `modules` below `path` into `written`, nested by path.
fn write_modules(modules: &Modules, path: &mut Vec<String>, written: &mut String) {
    if let Some(items) = modules.get(path.as_slice()) {
        for code in items.values() {
            written.push_str(code);
            written.push('\n');
        }
    }
    let children: Vec<String> = modules
        .keys()
        .filter(|module| module.len() > path.len() && module.starts_with(path))
        .map(|module| module[path.len()].clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    for child in children {
        let wit = match path.as_slice() {
            [] => child.clone(),
            [namespace] => format!("{namespace}:{child}"),
            [namespace, package, ..] => format!("{namespace}:{package}/{child}"),
        };
        writeln!(written, "/// The values and requests of `{wit}`.").expect("a string is written");
        writeln!(written, "pub mod {child} {{").expect("a string is written");
        path.push(child);
        write_modules(modules, path, written);
        path.pop();
        written.push_str("}\n\n");
    }
}
