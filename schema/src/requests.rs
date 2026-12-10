//! Each request of the tree, checked against the WIT of its interface: the interface and the
//! function exist, and the postcard of the request and of its response is laid out as the
//! function's parameters and the `ok` of its result.
//!
//! A layout is compared as postcard writes it: a record, a struct and a tuple are their fields in
//! order, a newtype its field, a map a list of pairs, a variant and an enum their cases by index.
//! A `stream` or a `future` is carried beside the value, and is no part of it.

use std::path::Path;

use postcard_schema::Schema;
use postcard_schema::schema::{DataModelType, DataModelVariant, NamedType};
use wit_parser::{Resolve, Type, TypeDefKind};

use crate::native::Request;
use crate::provider::{Apply, Plan, bucket, cost, dns, machine};
use crate::{kernel, nix, ssh};

/// A value as postcard lays it out.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Layout {
    Bool,
    U8,
    U16,
    U32,
    U64,
    S8,
    S16,
    S32,
    S64,
    F32,
    F64,
    Char,
    String,
    Option(Box<Layout>),
    List(Box<Layout>),
    /// Fields in order, none nested in another.
    Fields(Vec<Layout>),
    /// Each case's payload, by index.
    Cases(Vec<Layout>),
}

impl Layout {
    /// Returns the layout of `fields` in order: a single field is itself, and a field that is
    /// fields is spliced in.
    fn fields(fields: impl IntoIterator<Item = Layout>) -> Layout {
        let mut flat = Vec::new();
        for field in fields {
            match field {
                Layout::Fields(inner) => flat.extend(inner),
                field => flat.push(field),
            }
        }
        if flat.len() == 1 {
            flat.remove(0)
        } else {
            Layout::Fields(flat)
        }
    }
}

/// Returns the layout of a Rust type's postcard, as its schema states it.
fn rust(named: &NamedType) -> Layout {
    match named.ty {
        DataModelType::Bool => Layout::Bool,
        DataModelType::U8 => Layout::U8,
        DataModelType::U16 => Layout::U16,
        DataModelType::U32 => Layout::U32,
        DataModelType::U64 => Layout::U64,
        DataModelType::I8 => Layout::S8,
        DataModelType::I16 => Layout::S16,
        DataModelType::I32 => Layout::S32,
        DataModelType::I64 => Layout::S64,
        DataModelType::F32 => Layout::F32,
        DataModelType::F64 => Layout::F64,
        DataModelType::Char => Layout::Char,
        DataModelType::String => Layout::String,
        DataModelType::ByteArray => Layout::List(Box::new(Layout::U8)),
        DataModelType::Option(inner) => Layout::Option(Box::new(rust(inner))),
        DataModelType::Unit | DataModelType::UnitStruct => Layout::fields([]),
        DataModelType::NewtypeStruct(inner) => rust(inner),
        DataModelType::Seq(inner) => Layout::List(Box::new(rust(inner))),
        DataModelType::Tuple(items) | DataModelType::TupleStruct(items) => {
            Layout::fields(items.iter().map(|item| rust(item)))
        }
        DataModelType::Map { key, val } => {
            Layout::List(Box::new(Layout::fields([rust(key), rust(val)])))
        }
        DataModelType::Struct(fields) => Layout::fields(fields.iter().map(|field| rust(field.ty))),
        DataModelType::Enum(variants) => Layout::Cases(
            variants
                .iter()
                .map(|variant| match variant.ty {
                    DataModelVariant::UnitVariant => Layout::fields([]),
                    DataModelVariant::NewtypeVariant(inner) => rust(inner),
                    DataModelVariant::TupleVariant(items) => {
                        Layout::fields(items.iter().map(|item| rust(item)))
                    }
                    DataModelVariant::StructVariant(fields) => {
                        Layout::fields(fields.iter().map(|field| rust(field.ty)))
                    }
                })
                .collect(),
        ),
        other => panic!(
            "`{}` is laid out as {other:?}, which no WIT type is",
            named.name
        ),
    }
}

/// Returns the layout of a WIT value's postcard; `None` for a `stream` or a `future`, which is
/// carried beside the value.
fn wit(resolve: &Resolve, ty: &Type) -> Option<Layout> {
    Some(match ty {
        Type::Bool => Layout::Bool,
        Type::U8 => Layout::U8,
        Type::U16 => Layout::U16,
        Type::U32 => Layout::U32,
        Type::U64 => Layout::U64,
        Type::S8 => Layout::S8,
        Type::S16 => Layout::S16,
        Type::S32 => Layout::S32,
        Type::S64 => Layout::S64,
        Type::F32 => Layout::F32,
        Type::F64 => Layout::F64,
        Type::Char => Layout::Char,
        Type::String => Layout::String,
        Type::ErrorContext => panic!("an error context is not carried"),
        Type::Id(id) => match &resolve.types[*id].kind {
            TypeDefKind::Type(ty) => return wit(resolve, ty),
            TypeDefKind::Record(record) => Layout::fields(
                record
                    .fields
                    .iter()
                    .filter_map(|field| wit(resolve, &field.ty)),
            ),
            TypeDefKind::Tuple(tuple) => {
                Layout::fields(tuple.types.iter().filter_map(|ty| wit(resolve, ty)))
            }
            TypeDefKind::Variant(variant) => Layout::Cases(
                variant
                    .cases
                    .iter()
                    .map(|case| {
                        let payload = case.ty.as_ref().and_then(|ty| wit(resolve, ty));
                        Layout::fields(payload)
                    })
                    .collect(),
            ),
            TypeDefKind::Enum(enumeration) => Layout::Cases(
                enumeration
                    .cases
                    .iter()
                    .map(|_| Layout::fields([]))
                    .collect(),
            ),
            TypeDefKind::Option(ty) => Layout::Option(Box::new(layout(resolve, ty))),
            TypeDefKind::List(ty) => Layout::List(Box::new(layout(resolve, ty))),
            TypeDefKind::Map(key, value) => Layout::List(Box::new(Layout::fields([
                layout(resolve, key),
                layout(resolve, value),
            ]))),
            TypeDefKind::Stream(_) | TypeDefKind::Future(_) => return None,
            other => panic!("{other:?} is not carried"),
        },
    })
}

/// Returns the layout of `ty`, which is no `stream` or `future`.
fn layout(resolve: &Resolve, ty: &Type) -> Layout {
    wit(resolve, ty).expect("a stream or a future is carried beside a value, not in one")
}

/// The WIT packages of the requests, in the order each is resolved after those it uses.
const PACKAGES: [&str; 10] = [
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
];

/// Returns the packages of locket's own interfaces.
fn resolve() -> Resolve {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../locket/wit");
    let mut resolve = Resolve::default();
    for package in PACKAGES {
        resolve
            .push_file(directory.join(package))
            .unwrap_or_else(|error| panic!("`{package}` does not resolve: {error:#}"));
    }
    resolve
}

/// Returns where `R`'s layout and its response's differ from its function's, as the request's
/// name and what differs; `None` where they agree.
fn check<R: Request>(resolve: &Resolve) -> Option<String> {
    let name = std::any::type_name::<R>();
    let Some((_, interface)) = resolve
        .interfaces
        .iter()
        .find(|(id, _)| resolve.id_of(*id).as_deref() == Some(R::INTERFACE))
    else {
        return Some(format!("{name}: no interface `{}`", R::INTERFACE));
    };
    let Some(function) = interface.functions.get(R::FUNCTION) else {
        return Some(format!(
            "{name}: no function `{}/{}`",
            R::INTERFACE,
            R::FUNCTION
        ));
    };
    let parameters = Layout::fields(
        function
            .params
            .iter()
            .filter_map(|param| wit(resolve, &param.ty)),
    );
    let ok = match &function.result {
        Some(Type::Id(id)) => match &resolve.types[*id].kind {
            TypeDefKind::Result(result) => {
                Layout::fields(result.ok.as_ref().and_then(|ok| wit(resolve, ok)))
            }
            _ => return Some(format!("{name}: `{}` answers no `result`", R::FUNCTION)),
        },
        _ => return Some(format!("{name}: `{}` answers no `result`", R::FUNCTION)),
    };
    let (value, response) = (rust(R::SCHEMA), rust(<R::Response as Schema>::SCHEMA));
    let mut differs = Vec::new();
    if value != parameters {
        differs.push(format!("value {value:?}, parameters {parameters:?}"));
    }
    if response != ok {
        differs.push(format!("response {response:?}, result {ok:?}"));
    }
    (!differs.is_empty()).then(|| format!("{name}: {}", differs.join("; ")))
}

// Each request of the tree is the call of a function of its interface's WIT, laid out as the
// function's parameters, its response as the `ok` of the function's result.
#[test]
fn each_request_is_laid_out_as_its_function_in_the_wit() {
    let resolve = resolve();
    let checks: [fn(&Resolve) -> Option<String>; 18] = [
        check::<Plan<Vec<machine::Machine>>>,
        check::<Apply<Vec<machine::Machine>>>,
        check::<machine::Machines>,
        check::<Plan<Vec<dns::Record>>>,
        check::<Apply<Vec<dns::Record>>>,
        check::<Plan<Vec<bucket::Bucket>>>,
        check::<Apply<Vec<bucket::Bucket>>>,
        check::<bucket::Access>,
        check::<Plan<()>>,
        check::<Apply<()>>,
        check::<cost::Cost>,
        check::<kernel::Declare>,
        check::<kernel::Declared>,
        check::<ssh::Open>,
        check::<nix::Requisites>,
        check::<nix::Missing>,
        check::<nix::Export>,
        check::<nix::Import>,
    ];
    let differs: Vec<String> = checks.iter().filter_map(|check| check(&resolve)).collect();
    assert!(differs.is_empty(), "{}", differs.join("\n"));
}
