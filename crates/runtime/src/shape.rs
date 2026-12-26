use std::{collections::BTreeMap, sync::LazyLock};

use locket_core::{Encoded, Record};
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned, ser::SerializeTuple};
use wasmtime::{Result, bail, component::Val, format_err};
use wit_parser::{InterfaceId, Resolve, Type, TypeDefKind};

/// The shape of the values of an event type, as declared in WIT.
///
/// It is published as `shape/<type>`, and never changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shape(pub(crate) Kind);

impl Record for Shape {
    const TYPE: &'static str = "shape@1";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Kind {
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
    List(Box<Kind>),
    Option(Box<Kind>),
    Tuple(Vec<Kind>),
    Record(Vec<(String, Kind)>),
    Enum(Vec<String>),
    Variant(Vec<(String, Option<Kind>)>),
}

/// The event types of the core, whose values hosts publish.
static CORE: LazyLock<BTreeMap<String, Shape>> = LazyLock::new(|| {
    let mut resolve = Resolve::default();
    let mut package = |name, text| resolve.push_str(name, text).expect("the package is valid WIT");
    package("log.wit", include_str!("../../../wit/log.wit"));
    let events = package("events.wit", include_str!("../../../wit/events.wit"));
    let interfaces = resolve.packages[events].interfaces.iter();
    interfaces
        .filter_map(|(name, id)| Some((format!("{name}@1"), Shape::of_interface(&resolve, *id)?)))
        .collect()
});

impl Shape {
    /// Returns the shapes of the core's event types by their names, such as `switched@1`.
    ///
    /// They do not include `configuration@1` and `shape@1`, which are declared in Rust.
    #[must_use]
    pub fn core() -> &'static BTreeMap<String, Self> {
        &CORE
    }

    /// Returns the text form of a value in [WAVE], such as `{number: 42, outcome: switched}`.
    ///
    /// # Errors
    ///
    /// Returns an error if the value does not have this shape.
    ///
    /// # Examples
    ///
    /// ```
    /// use locket_core::{Encoded, Outcome, Switched};
    /// use locket_runtime::Shape;
    ///
    /// let value = Encoded::new(&Switched { number: 42, outcome: Outcome::Switched });
    /// let text = Shape::core()["switched@1"].print(&value)?;
    ///
    /// assert_eq!(text, "{number: 42, outcome: switched}");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// [WAVE]: https://github.com/bytecodealliance/wasm-tools/tree/main/crates/wasm-wave
    pub fn print(&self, value: &Encoded) -> Result<String> {
        self.decode(value)?.to_wave()
    }

    /// Returns the shape of the type that has the name of its interface.
    pub(crate) fn of_interface(resolve: &Resolve, id: InterfaceId) -> Option<Self> {
        let interface = &resolve.interfaces[id];
        let ty = interface.types.get(interface.name.as_deref()?)?;
        Kind::new(resolve, &Type::Id(*ty)).ok().map(Self)
    }

    pub(crate) fn encode(&self, value: &Val) -> Encoded {
        Encoded::new(&Typed(&self.0, value))
    }

    pub(crate) fn decode(&self, value: &Encoded) -> Result<Val> {
        self.0.decode(&mut &**value.bytes())
    }
}

impl Kind {
    pub(crate) fn new(resolve: &Resolve, ty: &Type) -> Result<Self> {
        let boxed = |ty| Self::new(resolve, ty).map(Box::new);
        Ok(match ty {
            Type::Bool => Self::Bool,
            Type::U8 => Self::U8,
            Type::U16 => Self::U16,
            Type::U32 => Self::U32,
            Type::U64 => Self::U64,
            Type::S8 => Self::S8,
            Type::S16 => Self::S16,
            Type::S32 => Self::S32,
            Type::S64 => Self::S64,
            Type::F32 => Self::F32,
            Type::F64 => Self::F64,
            Type::Char => Self::Char,
            Type::String => Self::String,
            Type::ErrorContext => bail!("an event contains no `error-context`"),
            Type::Id(id) => match &resolve.types[*id].kind {
                TypeDefKind::Type(ty) => Self::new(resolve, ty)?,
                TypeDefKind::List(ty) => Self::List(boxed(ty)?),
                TypeDefKind::Option(ty) => Self::Option(boxed(ty)?),
                TypeDefKind::Tuple(tuple) => {
                    let types = tuple.types.iter();
                    Self::Tuple(types.map(|ty| Self::new(resolve, ty)).collect::<Result<_>>()?)
                }
                TypeDefKind::Record(record) => {
                    let fields = record.fields.iter();
                    let field = |field: &wit_parser::Field| {
                        Ok((field.name.clone(), Self::new(resolve, &field.ty)?))
                    };
                    Self::Record(fields.map(field).collect::<Result<_>>()?)
                }
                TypeDefKind::Enum(ty) => {
                    Self::Enum(ty.cases.iter().map(|case| case.name.clone()).collect())
                }
                TypeDefKind::Variant(variant) => {
                    let case = |case: &wit_parser::Case| {
                        let ty = case.ty.as_ref().map(|ty| Self::new(resolve, ty)).transpose()?;
                        Ok((case.name.clone(), ty))
                    };
                    Self::Variant(variant.cases.iter().map(case).collect::<Result<_>>()?)
                }
                other => bail!("an event contains no `{}`", other.as_str()),
            },
        })
    }

    /// Decodes a value, and removes its encoding from the front of `from`.
    fn decode(&self, from: &mut &[u8]) -> Result<Val> {
        fn take<T: DeserializeOwned>(from: &mut &[u8]) -> Result<T> {
            let (value, rest) = postcard::take_from_bytes(from)?;
            *from = rest;
            Ok(value)
        }
        Ok(match self {
            Self::Bool => Val::Bool(take(from)?),
            Self::U8 => Val::U8(take(from)?),
            Self::U16 => Val::U16(take(from)?),
            Self::U32 => Val::U32(take(from)?),
            Self::U64 => Val::U64(take(from)?),
            Self::S8 => Val::S8(take(from)?),
            Self::S16 => Val::S16(take(from)?),
            Self::S32 => Val::S32(take(from)?),
            Self::S64 => Val::S64(take(from)?),
            Self::F32 => Val::Float32(take(from)?),
            Self::F64 => Val::Float64(take(from)?),
            Self::Char => Val::Char(take(from)?),
            Self::String => Val::String(take(from)?),
            Self::List(item) => {
                let length = take::<usize>(from)?;
                Val::List((0..length).map(|_| item.decode(from)).collect::<Result<_>>()?)
            }
            Self::Option(some) => {
                let some = take::<bool>(from)?.then(|| some.decode(from).map(Box::new));
                Val::Option(some.transpose()?)
            }
            Self::Tuple(kinds) => {
                Val::Tuple(kinds.iter().map(|kind| kind.decode(from)).collect::<Result<_>>()?)
            }
            Self::Record(fields) => {
                let field = |(name, kind): &(String, Self)| Ok((name.clone(), kind.decode(from)?));
                Val::Record(fields.iter().map(field).collect::<Result<_>>()?)
            }
            Self::Enum(cases) => {
                let index = take::<usize>(from)?;
                Val::Enum(cases.get(index).ok_or_else(|| format_err!("no case {index}"))?.clone())
            }
            Self::Variant(cases) => {
                let index = take::<usize>(from)?;
                let (name, kind) =
                    cases.get(index).ok_or_else(|| format_err!("no case {index}"))?;
                let value = kind.as_ref().map(|kind| kind.decode(from).map(Box::new));
                Val::Variant(name.clone(), value.transpose()?)
            }
        })
    }
}

/// A value of a kind, which has the encoding of the Rust type of the same shape.
struct Typed<'a>(&'a Kind, &'a Val);

impl Serialize for Typed<'_> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        fn tuple<'a, S: Serializer>(
            to: S,
            items: impl ExactSizeIterator<Item = Typed<'a>>,
        ) -> Result<S::Ok, S::Error> {
            let mut tuple = to.serialize_tuple(items.len())?;
            items.into_iter().try_for_each(|item| tuple.serialize_element(&item))?;
            tuple.end()
        }
        // The position of a case. Postcard encodes the index of a variant and a `u32` alike.
        let index = |found: Option<usize>| {
            let index = found.and_then(|index| u32::try_from(index).ok());
            index.ok_or_else(|| serde::ser::Error::custom("the value has no such case"))
        };
        match (self.0, self.1) {
            (Kind::Bool, Val::Bool(it)) => it.serialize(to),
            (Kind::U8, Val::U8(it)) => it.serialize(to),
            (Kind::U16, Val::U16(it)) => it.serialize(to),
            (Kind::U32, Val::U32(it)) => it.serialize(to),
            (Kind::U64, Val::U64(it)) => it.serialize(to),
            (Kind::S8, Val::S8(it)) => it.serialize(to),
            (Kind::S16, Val::S16(it)) => it.serialize(to),
            (Kind::S32, Val::S32(it)) => it.serialize(to),
            (Kind::S64, Val::S64(it)) => it.serialize(to),
            (Kind::F32, Val::Float32(it)) => it.serialize(to),
            (Kind::F64, Val::Float64(it)) => it.serialize(to),
            (Kind::Char, Val::Char(it)) => it.serialize(to),
            (Kind::String, Val::String(it)) => it.serialize(to),
            (Kind::List(item), Val::List(items)) => {
                to.collect_seq(items.iter().map(|it| Typed(item, it)))
            }
            (Kind::Option(some), Val::Option(it)) => {
                it.as_deref().map(|it| Typed(some, it)).serialize(to)
            }
            (Kind::Tuple(kinds), Val::Tuple(items)) => {
                tuple(to, kinds.iter().zip(items).map(|(kind, it)| Typed(kind, it)))
            }
            (Kind::Record(fields), Val::Record(items)) => {
                tuple(to, fields.iter().zip(items).map(|((_, kind), (_, it))| Typed(kind, it)))
            }
            (Kind::Enum(cases), Val::Enum(name)) => {
                index(cases.iter().position(|case| case == name))?.serialize(to)
            }
            (Kind::Variant(cases), Val::Variant(name, value)) => {
                let index = index(cases.iter().position(|(case, _)| case == name))?;
                match (&cases[index as usize].1, value) {
                    (Some(kind), Some(it)) => (index, Typed(kind, it)).serialize(to),
                    _ => index.serialize(to),
                }
            }
            _ => Err(serde::ser::Error::custom("the value has another shape")),
        }
    }
}
