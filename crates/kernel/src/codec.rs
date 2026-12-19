//! Encoding of a [`Val`] as postcard, laid out according to its [`Type`], so that a serde type of
//! the same shape reads and writes the same bytes.
//!
//! Each type is encoded the way serde's data model encodes its Rust counterpart: a record as a
//! struct, a tuple as a tuple, a `list` as a sequence, a `variant`, `enum` or `result` as an enum,
//! an `option` as an option, `flags` as the integer of its bits (as `bitflags` encodes it), a
//! `map` as a map, and a fixed-length list as an array. A `stream<u8>` is encoded as the unit
//! value. Its bytes are carried alongside the value, and the streams are passed to the callback
//! in the order they appear in the value's layout. A
//! `tuple<stream<u8>, future<result<_, error>>>` is a stream and the future of how it ended,
//! passed together. Any other `future`, a stream of an element type other than `u8`, a resource
//! and an `error-context` cannot be carried.

use serde::{Deserialize, Serialize};
use wasmtime::component::types::{Tuple, Type};
use wasmtime::component::{FutureAny, StreamAny, Val};

/// The result of encoding or decoding values.
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

/// The reason values were not encoded or decoded.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A type, or a type within it, cannot be carried.
    #[error("{0} is not carried")]
    Uncarried(Uncarried),
    /// A value is not of its type.
    #[error("a value is not of its type")]
    Mismatch,
    /// The bytes are not the postcard encoding of a value of its type.
    #[error("invalid postcard")]
    Postcard(#[from] postcard::Error),
    /// The bytes name a case that the type does not have.
    #[error("no case {0}")]
    Case(u32),
    /// The bytes set a bit past the type's flags.
    #[error("a bit set past the flags")]
    Flags,
    /// Bytes remain past the values.
    #[error("{0} bytes past the values")]
    Trailing(usize),
    /// A list or map claims more elements than bytes remain, while each element takes a byte.
    #[error("a length of {length} past the {left} bytes left")]
    Length {
        /// The number of elements claimed.
        length: usize,
        /// The number of bytes left.
        left: usize,
    },
    /// A stream among the values was not carried.
    #[error("failed to carry a stream")]
    Stream(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// A type that cannot be carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Uncarried {
    /// A resource, owned or borrowed.
    #[error("a resource")]
    Resource,
    /// A `future` other than the end of a stream, in `tuple<stream<u8>, future<result<_, error>>>`.
    #[error("a future other than a stream's end")]
    Future,
    /// An `error-context`.
    #[error("an `error-context`")]
    ErrorContext,
    /// A `stream` of an element type other than `u8`.
    #[error("a stream of other than `u8`")]
    Stream,
    /// `flags` of more than 64 flags, which no integer holds.
    #[error("flags of more than 64")]
    Flags,
    /// A list or map whose elements are encoded in no bytes, so its length bounds nothing.
    #[error("a list of elements encoded in no bytes")]
    Unsized,
}

impl From<Uncarried> for Error {
    fn from(uncarried: Uncarried) -> Error {
        Error::Uncarried(uncarried)
    }
}

impl Error {
    /// Returns the error of a stream that the callback given to [`encode`] or [`decode`] failed
    /// to carry with `error`.
    fn stream(error: wasmtime::Error) -> Error {
        Error::Stream(error.into_boxed_dyn_error())
    }
}

/// Appends `values`, of `types`, to `bytes` as the postcard encoding of their tuple, and passes
/// each stream they contain to `stream` in order, with the future of its end if the value pairs
/// the stream with one.
///
/// # Errors
///
/// [`Error::Mismatch`] if a value does not match its type, [`Error::Uncarried`] if a type cannot
/// be carried, and [`Error::Stream`] if `stream` fails.
pub(crate) fn encode(
    values: &[Val],
    types: &[Type],
    bytes: &mut Vec<u8>,
    stream: &mut dyn FnMut(StreamAny, Option<FutureAny>) -> wasmtime::Result<()>,
) -> Result<()> {
    if values.len() != types.len() {
        return Err(Error::Mismatch);
    }
    let mut encoder = Encoder { bytes, stream };
    for (value, ty) in values.iter().zip(types) {
        encoder.value(value, ty)?;
    }
    Ok(())
}

/// Decodes `bytes`, the postcard encoding of a tuple of values of `types`, and returns the
/// values. Each stream in them is created by `stream`, in order. `stream` receives whether the
/// value pairs the stream with the future of its end, and if so must also create that future.
///
/// # Errors
///
/// [`Error::Postcard`], [`Error::Case`], [`Error::Flags`] or [`Error::Trailing`] if `bytes` is
/// not exactly the postcard encoding of values of `types`, [`Error::Uncarried`] if a type cannot
/// be carried, and [`Error::Stream`] if `stream` fails or does not create a future when one is
/// required.
pub(crate) fn decode(
    bytes: &[u8],
    types: &[Type],
    stream: &mut dyn FnMut(bool) -> wasmtime::Result<(StreamAny, Option<FutureAny>)>,
) -> Result<Vec<Val>> {
    let mut decoder = Decoder { bytes, stream };
    let values = types
        .iter()
        .map(|ty| decoder.value(ty))
        .collect::<Result<Vec<_>>>()?;
    match decoder.bytes.len() {
        0 => Ok(values),
        past => Err(Error::Trailing(past)),
    }
}

/// Returns whether `ty` and every type within it can be carried: not a resource, a `future`
/// other than a stream's end, an `error-context`, a `stream` of an element type other than `u8`,
/// `flags` of more than 64, or a list or map whose elements are encoded in no bytes ([`sized`]).
///
/// # Errors
///
/// [`Error::Uncarried`] with the first type that cannot be carried.
pub(crate) fn carried(ty: &Type) -> Result<()> {
    match ty {
        Type::Bool
        | Type::S8
        | Type::U8
        | Type::S16
        | Type::U16
        | Type::S32
        | Type::U32
        | Type::S64
        | Type::U64
        | Type::Float32
        | Type::Float64
        | Type::Char
        | Type::String
        | Type::Enum(_) => Ok(()),
        Type::Flags(flags) if flags.names().len() > 64 => Err(Uncarried::Flags.into()),
        Type::Flags(_) => Ok(()),
        Type::List(list) if !sized(&list.ty()) => Err(Uncarried::Unsized.into()),
        Type::List(list) => carried(&list.ty()),
        Type::FixedLengthList(list) => carried(&list.ty()),
        Type::Map(map) if !(sized(&map.key()) || sized(&map.value())) => {
            Err(Uncarried::Unsized.into())
        }
        Type::Map(map) => {
            carried(&map.key())?;
            carried(&map.value())
        }
        Type::Record(record) => record.fields().try_for_each(|field| carried(&field.ty)),
        Type::Tuple(tuple) if is_ended(tuple) => Ok(()),
        Type::Tuple(tuple) => tuple.types().try_for_each(|ty| carried(&ty)),
        Type::Variant(variant) => variant
            .cases()
            .filter_map(|case| case.ty)
            .try_for_each(|ty| carried(&ty)),
        Type::Option(option) => carried(&option.ty()),
        Type::Result(result) => {
            result.ok().as_ref().map_or(Ok(()), carried)?;
            result.err().as_ref().map_or(Ok(()), carried)
        }
        Type::Stream(stream) => match stream.ty() {
            Some(Type::U8) => Ok(()),
            _ => Err(Uncarried::Stream.into()),
        },
        Type::Own(_) | Type::Borrow(_) => Err(Uncarried::Resource.into()),
        Type::Future(_) => Err(Uncarried::Future.into()),
        Type::ErrorContext => Err(Uncarried::ErrorContext.into()),
    }
}

/// Returns whether every value of `ty` is encoded in at least one byte. Only a stream, which is
/// carried apart from the values, a stream paired with its end, and a record, tuple or fixed-length
/// list of such types are encoded in none.
fn sized(ty: &Type) -> bool {
    match ty {
        Type::Stream(_) | Type::Future(_) | Type::Own(_) | Type::Borrow(_) | Type::ErrorContext => {
            false
        }
        Type::Tuple(tuple) if is_ended(tuple) => false,
        Type::Tuple(tuple) => tuple.types().any(|ty| sized(&ty)),
        Type::Record(record) => record.fields().any(|field| sized(&field.ty)),
        Type::FixedLengthList(list) => list.len() > 0 && sized(&list.ty()),
        _ => true,
    }
}

/// Returns whether `ty` is `locket:kernel/types.error`:
/// `variant { retry(string), reject(string) }`.
pub(crate) fn is_error(ty: &Type) -> bool {
    let Type::Variant(variant) = ty else {
        return false;
    };
    let cases: Vec<(&str, Option<Type>)> =
        variant.cases().map(|case| (case.name, case.ty)).collect();
    matches!(
        cases.as_slice(),
        [
            (schema::Error::RETRY, Some(Type::String)),
            (schema::Error::REJECT, Some(Type::String))
        ]
    )
}

/// Returns whether `tuple` is a stream paired with the future of its end:
/// `tuple<stream<u8>, future<result<_, error>>>`.
fn is_ended(tuple: &Tuple) -> bool {
    let types: Vec<Type> = tuple.types().collect();
    let [Type::Stream(stream), Type::Future(future)] = types.as_slice() else {
        return false;
    };
    let Some(Type::Result(end)) = future.ty() else {
        return false;
    };
    stream.ty() == Some(Type::U8) && end.ok().is_none() && end.err().as_ref().is_some_and(is_error)
}

/// Writes values to bytes.
struct Encoder<'a> {
    bytes: &'a mut Vec<u8>,
    stream: &'a mut dyn FnMut(StreamAny, Option<FutureAny>) -> wasmtime::Result<()>,
}

impl Encoder<'_> {
    /// Appends the postcard encoding of `value`.
    fn put<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let bytes = std::mem::take(self.bytes);
        *self.bytes = postcard::to_extend(value, bytes)?;
        Ok(())
    }

    /// Appends the postcard encoding of `index`, a case's index.
    fn case(&mut self, index: usize) -> Result<()> {
        self.put(&u32::try_from(index).map_err(|_| Error::Mismatch)?)
    }

    /// Appends `value`, of `ty`.
    fn value(&mut self, value: &Val, ty: &Type) -> Result<()> {
        match (ty, value) {
            (Type::Bool, Val::Bool(value)) => self.put(value),
            (Type::S8, Val::S8(value)) => self.put(value),
            (Type::U8, Val::U8(value)) => self.put(value),
            (Type::S16, Val::S16(value)) => self.put(value),
            (Type::U16, Val::U16(value)) => self.put(value),
            (Type::S32, Val::S32(value)) => self.put(value),
            (Type::U32, Val::U32(value)) => self.put(value),
            (Type::S64, Val::S64(value)) => self.put(value),
            (Type::U64, Val::U64(value)) => self.put(value),
            (Type::Float32, Val::Float32(value)) => self.put(value),
            (Type::Float64, Val::Float64(value)) => self.put(value),
            (Type::Char, Val::Char(value)) => self.put(value),
            (Type::String, Val::String(value)) => self.put(value.as_str()),
            (Type::List(list), Val::List(values)) => {
                self.put(&values.len())?;
                let ty = list.ty();
                values.iter().try_for_each(|value| self.value(value, &ty))
            }
            (Type::FixedLengthList(list), Val::FixedLengthList(values)) => {
                if values.len() != list.len() as usize {
                    return Err(Error::Mismatch);
                }
                let ty = list.ty();
                values.iter().try_for_each(|value| self.value(value, &ty))
            }
            (Type::Map(map), Val::Map(entries)) => {
                self.put(&entries.len())?;
                let (key, value) = (map.key(), map.value());
                for (k, v) in entries {
                    self.value(k, &key)?;
                    self.value(v, &value)?;
                }
                Ok(())
            }
            (Type::Record(record), Val::Record(values)) => {
                if record.fields().len() != values.len() {
                    return Err(Error::Mismatch);
                }
                for (field, (name, value)) in record.fields().zip(values) {
                    if field.name != name {
                        return Err(Error::Mismatch);
                    }
                    self.value(value, &field.ty)?;
                }
                Ok(())
            }
            (Type::Tuple(tuple), Val::Tuple(values)) if is_ended(tuple) => {
                match values.as_slice() {
                    [Val::Stream(stream), Val::Future(end)] => {
                        (self.stream)(stream.clone(), Some(end.clone())).map_err(Error::stream)
                    }
                    _ => Err(Error::Mismatch),
                }
            }
            (Type::Tuple(tuple), Val::Tuple(values)) => {
                if tuple.types().len() != values.len() {
                    return Err(Error::Mismatch);
                }
                for (ty, value) in tuple.types().zip(values) {
                    self.value(value, &ty)?;
                }
                Ok(())
            }
            (Type::Variant(variant), Val::Variant(name, payload)) => {
                let (index, case) = variant
                    .cases()
                    .enumerate()
                    .find(|(_, case)| case.name == name)
                    .ok_or(Error::Mismatch)?;
                self.case(index)?;
                self.payload(case.ty.as_ref(), payload.as_deref())
            }
            (Type::Enum(cases), Val::Enum(name)) => {
                let index = cases.names().position(|case| case == name);
                self.case(index.ok_or(Error::Mismatch)?)
            }
            (Type::Option(option), Val::Option(value)) => match value {
                None => self.put(&None::<()>),
                Some(value) => {
                    self.put(&true)?;
                    self.value(value, &option.ty())
                }
            },
            (Type::Result(result), Val::Result(value)) => {
                let (index, ty, payload) = match value {
                    Ok(payload) => (0, result.ok(), payload),
                    Err(payload) => (1, result.err(), payload),
                };
                self.case(index)?;
                self.payload(ty.as_ref(), payload.as_deref())
            }
            (Type::Flags(flags), Val::Flags(set)) => {
                let names: Vec<&str> = flags.names().collect();
                let mut bits = 0u64;
                for name in set {
                    let at = names.iter().position(|flag| flag == name);
                    bits |= 1 << at.ok_or(Error::Mismatch)?;
                }
                let narrow = |_| Error::Mismatch;
                match names.len() {
                    0..=8 => self.put(&u8::try_from(bits).map_err(narrow)?),
                    9..=16 => self.put(&u16::try_from(bits).map_err(narrow)?),
                    17..=32 => self.put(&u32::try_from(bits).map_err(narrow)?),
                    33..=64 => self.put(&bits),
                    _ => Err(Uncarried::Flags.into()),
                }
            }
            (Type::Stream(_), Val::Stream(stream)) => {
                carried(ty)?;
                (self.stream)(stream.clone(), None).map_err(Error::stream)
            }
            (ty, _) => {
                carried(ty)?;
                Err(Error::Mismatch)
            }
        }
    }

    /// Appends `payload`, of type `ty`, of a case.
    fn payload(&mut self, ty: Option<&Type>, payload: Option<&Val>) -> Result<()> {
        match (ty, payload) {
            (Some(ty), Some(payload)) => self.value(payload, ty),
            (None, None) => Ok(()),
            (Some(_), None) | (None, Some(_)) => Err(Error::Mismatch),
        }
    }
}

/// Reads values from bytes.
struct Decoder<'a, 'b> {
    bytes: &'a [u8],
    stream: &'b mut dyn FnMut(bool) -> wasmtime::Result<(StreamAny, Option<FutureAny>)>,
}

impl<'a> Decoder<'a, '_> {
    /// Reads the postcard encoding of a `T`.
    fn take<T: Deserialize<'a>>(&mut self) -> Result<T> {
        let (value, rest) = postcard::take_from_bytes(self.bytes)?;
        self.bytes = rest;
        Ok(value)
    }

    /// Reads the length of a list or map, each of whose elements takes at least a byte.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Length`] if the length is larger than the bytes left.
    fn length(&mut self) -> Result<usize> {
        let length: usize = self.take()?;
        let left = self.bytes.len();
        if length > left {
            return Err(Error::Length { length, left });
        }
        Ok(length)
    }

    /// Reads a value of `ty`.
    fn value(&mut self, ty: &Type) -> Result<Val> {
        Ok(match ty {
            Type::Bool => Val::Bool(self.take()?),
            Type::S8 => Val::S8(self.take()?),
            Type::U8 => Val::U8(self.take()?),
            Type::S16 => Val::S16(self.take()?),
            Type::U16 => Val::U16(self.take()?),
            Type::S32 => Val::S32(self.take()?),
            Type::U32 => Val::U32(self.take()?),
            Type::S64 => Val::S64(self.take()?),
            Type::U64 => Val::U64(self.take()?),
            Type::Float32 => Val::Float32(self.take()?),
            Type::Float64 => Val::Float64(self.take()?),
            Type::Char => Val::Char(self.take()?),
            Type::String => Val::String(self.take::<&str>()?.to_owned()),
            Type::List(list) => {
                let length = self.length()?;
                let ty = list.ty();
                Val::List(
                    (0..length)
                        .map(|_| self.value(&ty))
                        .collect::<Result<_>>()?,
                )
            }
            Type::FixedLengthList(list) => {
                let ty = list.ty();
                let values = (0..list.len()).map(|_| self.value(&ty));
                Val::FixedLengthList(values.collect::<Result<_>>()?)
            }
            Type::Map(map) => {
                let length = self.length()?;
                let (key, value) = (map.key(), map.value());
                let entries = (0..length).map(|_| Ok((self.value(&key)?, self.value(&value)?)));
                Val::Map(entries.collect::<Result<_>>()?)
            }
            Type::Record(record) => {
                let fields = record
                    .fields()
                    .map(|field| Ok((field.name.to_owned(), self.value(&field.ty)?)));
                Val::Record(fields.collect::<Result<_>>()?)
            }
            Type::Tuple(tuple) if is_ended(tuple) => {
                let (stream, end) = (self.stream)(true).map_err(Error::stream)?;
                let end = end.ok_or_else(|| Error::Stream("a stream lacks its end".into()))?;
                Val::Tuple(vec![Val::Stream(stream), Val::Future(end)])
            }
            Type::Tuple(tuple) => Val::Tuple(
                tuple
                    .types()
                    .map(|ty| self.value(&ty))
                    .collect::<Result<_>>()?,
            ),
            Type::Variant(variant) => {
                let index: u32 = self.take()?;
                let case = variant.cases().nth(index as usize);
                let case = case.ok_or(Error::Case(index))?;
                let payload = self.payload(case.ty.as_ref())?;
                Val::Variant(case.name.to_owned(), payload)
            }
            Type::Enum(cases) => {
                let index: u32 = self.take()?;
                let name = cases.names().nth(index as usize);
                Val::Enum(name.ok_or(Error::Case(index))?.to_owned())
            }
            Type::Option(option) => match self.take::<bool>()? {
                false => Val::Option(None),
                true => Val::Option(Some(Box::new(self.value(&option.ty())?))),
            },
            Type::Result(result) => match self.take::<u32>()? {
                0 => Val::Result(Ok(self.payload(result.ok().as_ref())?)),
                1 => Val::Result(Err(self.payload(result.err().as_ref())?)),
                index => return Err(Error::Case(index)),
            },
            Type::Flags(flags) => {
                let names: Vec<&str> = flags.names().collect();
                let bits = match names.len() {
                    0..=8 => u64::from(self.take::<u8>()?),
                    9..=16 => u64::from(self.take::<u16>()?),
                    17..=32 => u64::from(self.take::<u32>()?),
                    33..=64 => self.take::<u64>()?,
                    _ => return Err(Uncarried::Flags.into()),
                };
                let past = u32::try_from(names.len())
                    .ok()
                    .and_then(|n| bits.checked_shr(n));
                if past.unwrap_or(0) != 0 {
                    return Err(Error::Flags);
                }
                let set = names
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| bits & (1 << at) != 0)
                    .map(|(_, name)| (*name).to_owned());
                Val::Flags(set.collect())
            }
            Type::Stream(_) => {
                carried(ty)?;
                Val::Stream((self.stream)(false).map_err(Error::stream)?.0)
            }
            Type::Own(_) | Type::Borrow(_) => return Err(Uncarried::Resource.into()),
            Type::Future(_) => return Err(Uncarried::Future.into()),
            Type::ErrorContext => return Err(Uncarried::ErrorContext.into()),
        })
    }

    /// Reads the payload of a case, of type `ty`.
    fn payload(&mut self, ty: Option<&Type>) -> Result<Option<Box<Val>>> {
        ty.map(|ty| self.value(ty).map(Box::new)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeMap;
    use std::sync::LazyLock;

    use futures::stream::{self, StreamExt as _};
    use proptest::{prop_assert_eq, proptest};
    use schema::provider::machine::Provision;
    use wasmtime::component::Component;
    use wasmtime::component::types::ComponentItem;
    use wasmtime::{Config, Engine, Store};

    use super::*;

    /// A component that imports the function `zoo`, which takes one value of each type the codec
    /// carries, other than a stream; the function `apply`, which takes the `option<provision>` of
    /// `locket:infrastructure/machine`'s `apply`; and the function `uncarried`, which takes one
    /// value of each type it does not.
    const ZOO: &str = r#"
        (component
          (import "zoo" (instance
            (type $record (record (field "byte" u8) (field "text" string)))
            (export "record" (type $record' (eq $record)))
            (type $variant (variant (case "unit") (case "number" u32) (case "record" $record')))
            (export "variant" (type $variant' (eq $variant)))
            (type $enumeration (enum "first" "second" "third"))
            (export "enumeration" (type $enumeration' (eq $enumeration)))
            (type $flags (flags "a" "b" "c"))
            (export "flags" (type $flags' (eq $flags)))
            (type $wide (flags "a" "b" "c" "d" "e" "f" "g" "h" "i" "j"))
            (export "wide" (type $wide' (eq $wide)))
            (type $provision (record (field "image" (stream u8)) (field "credential" (list u8))))
            (type $error (variant (case "retry" string) (case "reject" string)))
            (export "error" (type $error' (eq $error)))
            (export "provision" (type $provision' (eq $provision)))
            (export "thing" (type $thing (sub resource)))
            (export "zoo" (func
              (param "truth" bool)
              (param "s8" s8) (param "u8" u8) (param "s16" s16) (param "u16" u16)
              (param "s32" s32) (param "u32" u32) (param "s64" s64) (param "u64" u64)
              (param "f32" f32) (param "f64" f64) (param "char" char) (param "string" string)
              (param "bytes" (list u8))
              (param "record" $record')
              (param "list" (list $record'))
              (param "tuple" (tuple u16 string))
              (param "variant" $variant')
              (param "enumeration" $enumeration')
              (param "some" (option $record'))
              (param "option" (option u8))
              (param "ok" (result u32 (error string)))
              (param "empty" (result (error $variant')))
              (param "flags" $flags')
              (param "wide" $wide')
              (param "fixed" (list u32 3))
              (param "map" (map string u8))))
            (export "apply" (func (param "provision" (option $provision'))))
            (export "uncarried" (func
              (param "thing" (own $thing))
              (param "future" (future u8))
              (param "stream" (stream u32))
              (param "ended" (list (tuple (stream u8) (future (result (error $error'))))))))))
        )
    "#;

    /// An engine that also reads maps and fixed-length lists, which the kernel's does not.
    static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
        let mut config = Config::new();
        config
            .wasm_component_model_async(true)
            .wasm_component_model_map(true)
            .wasm_component_model_fixed_length_lists(true);
        Engine::new(&config).expect("the engine is created")
    });

    /// The serde counterpart of the record of [`ZOO`].
    #[derive(Debug, Clone, Serialize, Deserialize, proptest_derive::Arbitrary)]
    struct Record {
        byte: u8,
        text: String,
    }

    /// The serde counterpart of the variant of [`ZOO`].
    #[derive(Debug, Clone, Serialize, Deserialize, proptest_derive::Arbitrary)]
    enum Variant {
        Unit,
        Number(u32),
        Record(Record),
    }

    /// The serde counterpart of the enum of [`ZOO`].
    #[derive(Debug, Clone, Copy, Serialize, Deserialize, proptest_derive::Arbitrary)]
    enum Enumeration {
        First,
        Second,
        Third,
    }

    /// The serde counterpart of the parameters of `zoo` in [`ZOO`], a field for each: flags as
    /// the integer of their bits.
    #[derive(Debug, Clone, Serialize, Deserialize, proptest_derive::Arbitrary)]
    struct Zoo {
        truth: bool,
        s8: i8,
        u8: u8,
        s16: i16,
        u16: u16,
        s32: i32,
        u32: u32,
        s64: i64,
        u64: u64,
        f32: f32,
        f64: f64,
        char: char,
        string: String,
        bytes: Vec<u8>,
        record: Record,
        list: Vec<Record>,
        tuple: (u16, String),
        variant: Variant,
        enumeration: Enumeration,
        some: Option<Record>,
        option: Option<u8>,
        ok: Result<u32, String>,
        empty: Result<(), Variant>,
        #[proptest(strategy = "0u8..1 << 3")]
        flags: u8,
        #[proptest(strategy = "0u16..1 << 10")]
        wide: u16,
        fixed: [u32; 3],
        map: BTreeMap<String, u8>,
    }

    /// Returns `record` as a value.
    fn record(record: &Record) -> Val {
        Val::Record(vec![
            ("byte".into(), Val::U8(record.byte)),
            ("text".into(), Val::String(record.text.clone())),
        ])
    }

    /// Returns `variant` as a value.
    fn variant(variant: &Variant) -> Val {
        let (case, payload) = match variant {
            Variant::Unit => ("unit", None),
            Variant::Number(number) => ("number", Some(Val::U32(*number))),
            Variant::Record(payload) => ("record", Some(record(payload))),
        };
        Val::Variant(case.into(), payload.map(Box::new))
    }

    /// Returns the flags among the first `count` of `a`, `b`, `c`, … whose bits `bits` sets.
    fn flags(bits: u16, count: u8) -> Val {
        let names = (0..count).filter(|at| bits & (1 << at) != 0);
        Val::Flags(names.map(|at| char::from(b'a' + at).to_string()).collect())
    }

    impl Zoo {
        /// Returns the zoo's values, in the order of the parameters of `zoo`.
        fn values(&self) -> Vec<Val> {
            let enumeration = match self.enumeration {
                Enumeration::First => "first",
                Enumeration::Second => "second",
                Enumeration::Third => "third",
            };
            let string = |text: &String| Box::new(Val::String(text.clone()));
            vec![
                Val::Bool(self.truth),
                Val::S8(self.s8),
                Val::U8(self.u8),
                Val::S16(self.s16),
                Val::U16(self.u16),
                Val::S32(self.s32),
                Val::U32(self.u32),
                Val::S64(self.s64),
                Val::U64(self.u64),
                Val::Float32(self.f32),
                Val::Float64(self.f64),
                Val::Char(self.char),
                Val::String(self.string.clone()),
                Val::List(self.bytes.iter().copied().map(Val::U8).collect()),
                record(&self.record),
                Val::List(self.list.iter().map(record).collect()),
                Val::Tuple(vec![
                    Val::U16(self.tuple.0),
                    Val::String(self.tuple.1.clone()),
                ]),
                variant(&self.variant),
                Val::Enum(enumeration.into()),
                Val::Option(self.some.as_ref().map(|some| Box::new(record(some)))),
                Val::Option(self.option.map(|byte| Box::new(Val::U8(byte)))),
                Val::Result(match &self.ok {
                    Ok(number) => Ok(Some(Box::new(Val::U32(*number)))),
                    Err(text) => Err(Some(string(text))),
                }),
                Val::Result(match &self.empty {
                    Ok(()) => Ok(None),
                    Err(failed) => Err(Some(Box::new(variant(failed)))),
                }),
                flags(self.flags.into(), 3),
                flags(self.wide, 10),
                Val::FixedLengthList(self.fixed.map(Val::U32).to_vec()),
                Val::Map(
                    (self.map.iter())
                        .map(|(key, value)| (Val::String(key.clone()), Val::U8(*value)))
                        .collect(),
                ),
            ]
        }
    }

    /// Returns the types of the parameters of `function` in [`ZOO`].
    fn types(function: &str) -> Vec<Type> {
        let engine = &*ENGINE;
        let component = Component::new(engine, ZOO).expect("the zoo compiles");
        let ty = component.component_type();
        let zoo = ty.get_import(engine, "zoo").map(|zoo| zoo.ty);
        let Some(ComponentItem::ComponentInstance(zoo)) = zoo else {
            panic!("the zoo imports an instance");
        };
        let func = zoo.get_export(engine, function).map(|func| func.ty);
        let Some(ComponentItem::ComponentFunc(func)) = func else {
            panic!("the zoo exports `{function}`");
        };
        func.params().map(|(_, ty)| ty).collect()
    }

    /// Returns the values of `types` that `bytes` encode, as [`decode`] returns them, for values
    /// with no stream.
    fn decoded(bytes: &[u8], types: &[Type]) -> Result<Vec<Val>> {
        decode(bytes, types, &mut |_| {
            wasmtime::bail!("the zoo has no stream")
        })
    }

    /// Returns the bytes [`encode`] writes of `values`, values with no stream.
    fn encoded(values: &[Val], types: &[Type]) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        encode(values, types, &mut bytes, &mut |_, _| {
            wasmtime::bail!("the zoo has no stream")
        })?;
        Ok(bytes)
    }

    proptest! {
        #[test]
        fn values_are_the_bytes_postcard_writes_of_their_serde_counterpart(zoo: Zoo) {
            let types = types("zoo");
            let bytes = postcard::to_allocvec(&zoo).expect("postcard encodes the zoo");
            let encoded = encoded(&zoo.values(), &types).expect("the zoo is encoded");
            prop_assert_eq!(&encoded, &bytes);
            let decoded = decoded(&bytes, &types).expect("the zoo is decoded");
            prop_assert_eq!(decoded, zoo.values());
        }
    }

    /// Returns the type of the parameter `name` of `zoo` in [`ZOO`].
    fn param(name: &str) -> Type {
        let names = [
            "truth",
            "s8",
            "u8",
            "s16",
            "u16",
            "s32",
            "u32",
            "s64",
            "u64",
            "f32",
            "f64",
            "char",
            "string",
            "bytes",
            "record",
            "list",
            "tuple",
            "variant",
            "enumeration",
            "some",
            "option",
            "ok",
            "empty",
            "flags",
            "wide",
            "fixed",
            "map",
        ];
        let at = names.iter().position(|param| *param == name);
        let at = at.unwrap_or_else(|| panic!("`zoo` has no parameter `{name}`"));
        types("zoo").swap_remove(at)
    }

    #[test]
    fn bytes_past_the_values_are_refused() {
        let types = [param("u8")];
        assert_matches!(decoded(&[7, 0], &types), Err(Error::Trailing(1)));
    }

    #[test]
    fn a_case_the_type_lacks_is_refused() {
        let types = [param("enumeration")];
        assert_matches!(decoded(&[3], &types), Err(Error::Case(3)));
    }

    #[test]
    fn a_bit_set_past_the_flags_is_refused() {
        let types = [param("flags")];
        assert_matches!(decoded(&[1 << 3], &types), Err(Error::Flags));
    }

    #[test]
    fn a_value_not_of_its_type_is_refused() {
        let types = [param("truth")];
        assert_matches!(encoded(&[Val::U8(1)], &types), Err(Error::Mismatch));
    }

    #[test]
    fn a_provision_is_the_bytes_postcard_writes_of_schemas_provision() {
        let types = types("apply");
        let mut store = Store::new(&ENGINE, ());
        for provision in [
            None,
            Some(Provision {
                credential: vec![7, 8, 9],
            }),
        ] {
            let bytes = postcard::to_allocvec(&provision).expect("postcard encodes a provision");
            let mut created = 0;
            let decoded = decode(&bytes, &types, &mut |ended| {
                created += 1;
                crate::pipe::into(&mut store, stream::empty().boxed(), ended)
            });
            let decoded = decoded.expect("a provision is decoded");
            let mut encoded = Vec::new();
            let mut carried = 0;
            encode(&decoded, &types, &mut encoded, &mut |_, _| {
                carried += 1;
                Ok(())
            })
            .expect("a provision is encoded");
            assert_eq!(encoded, bytes);
            let streams = usize::from(provision.is_some());
            assert_eq!((created, carried), (streams, streams));
        }
    }

    #[test]
    fn a_type_that_cannot_cross_a_wire_is_not_carried() {
        let uncarried: Vec<Result<()>> = types("uncarried").iter().map(carried).collect();
        assert_matches!(
            uncarried.as_slice(),
            [
                Err(Error::Uncarried(Uncarried::Resource)),
                Err(Error::Uncarried(Uncarried::Future)),
                Err(Error::Uncarried(Uncarried::Stream)),
                Err(Error::Uncarried(Uncarried::Unsized)),
            ]
        );
    }

    #[test]
    fn a_length_past_the_bytes_left_is_refused() {
        let types = [param("bytes")];
        let refused = decoded(&[0xe8, 0x07, 1, 2, 3], &types);
        assert_matches!(
            refused,
            Err(Error::Length {
                length: 1000,
                left: 3
            })
        );
    }
}
