//! A component's typed values as a [`Message`], and back.
//!
//! Each type is encoded as serde encodes its Rust counterpart in postcard: a record as a struct, a
//! `variant`, `enum` or `result` as an enum, `flags` as the integer of its bits. The one value that
//! is a stream ([`Kind`]), if any, is no bytes: it is the message's body.

use std::borrow::Borrow;
use std::iter;

use net::Body;
use serde::{Deserialize, Serialize};
use wasmtime::component::Val;
use wasmtime::component::types::{StreamType, Tuple, Type};
use wasmtime::error::Context as _;
use wasmtime::{AsContextMut, Result, bail, ensure, format_err};

use crate::Message;
use crate::pipe::{self, Kind};

pub(crate) fn encode(store: impl AsContextMut, values: &[Val], types: &[Type]) -> Result<Message> {
    let message = Message::from(Vec::new());
    let mut encoder = Encoder { store, message };
    encoder.all(values, types)?;
    Ok(encoder.message)
}

pub(crate) fn decode(
    store: impl AsContextMut,
    message: Message,
    types: &[Type],
) -> Result<Vec<Val>> {
    let mut decoder = Decoder {
        store,
        bytes: &message.value,
        body: Some(message.body),
    };
    let values = decoder.all(types)?;
    let past = decoder.bytes.len();
    ensure!(past == 0, "{past} bytes past the values");
    Ok(values)
}

/// Checks that a message carries every value of each of `types`, of which at most one is a stream.
pub(crate) fn carried(types: impl IntoIterator<Item = Type>) -> Result<()> {
    let types: Vec<Type> = types.into_iter().collect();
    are_sized(types.iter().cloned())?;
    ensure!(
        types.iter().map(streams).sum::<usize>() <= 1,
        "more than one stream one way is not carried"
    );
    Ok(())
}

/// Returns how many streams a value of `ty` has. A list that has one may have any number.
fn streams(ty: &Type) -> usize {
    match ty {
        ty if kind(ty).is_some() => 1,
        Type::List(list) => 2 * streams(&list.ty()),
        Type::Tuple(tuple) => tuple.types().map(|ty| streams(&ty)).sum(),
        Type::Record(record) => record.fields().map(|field| streams(&field.ty)).sum(),
        Type::Variant(variant) => {
            let cases = variant.cases().filter_map(|case| case.ty);
            cases.map(|ty| streams(&ty)).sum()
        }
        Type::Option(option) => streams(&option.ty()),
        Type::Result(result) => {
            let types = result.ok().into_iter().chain(result.err());
            types.map(|ty| streams(&ty)).sum()
        }
        _ => 0,
    }
}

/// Checks that a message carries every value of each of `types`, and returns whether the values of
/// one of them are each encoded in at least one byte. A list whose elements are not is refused, as
/// its length would bound nothing.
fn are_sized(types: impl IntoIterator<Item = Type>) -> Result<bool> {
    let mut types = types.into_iter();
    types.try_fold(false, |any, ty| Ok(is_sized(&ty)? || any))
}

fn is_sized(ty: &Type) -> Result<bool> {
    if kind(ty).is_some() {
        return Ok(false);
    }
    match ty {
        Type::Own(_) | Type::Borrow(_) => bail!("a resource is not carried"),
        Type::ErrorContext => bail!("an `error-context` is not carried"),
        Type::Future(_) => {
            bail!("a future other than the end of a stream is not carried")
        }
        Type::Stream(_) => {
            bail!("a stream of other than `u8` or a program's output is not carried")
        }
        Type::Map(_) | Type::FixedLengthList(_) => {
            bail!("a map or a list of a fixed length is not carried")
        }
        Type::Flags(flags) => {
            let count = flags.names().len();
            ensure!(count <= 64, "flags of more than 64 are not carried");
            Ok(true)
        }
        Type::List(list) => {
            let sized = is_sized(&list.ty())?;
            ensure!(
                sized,
                "a list of elements encoded in no bytes is not carried"
            );
            Ok(true)
        }
        Type::Tuple(tuple) => are_sized(tuple.types()),
        Type::Record(record) => are_sized(record.fields().map(|field| field.ty)),
        Type::Variant(variant) => {
            are_sized(variant.cases().filter_map(|case| case.ty)).and(Ok(true))
        }
        Type::Option(option) => is_sized(&option.ty()).and(Ok(true)),
        Type::Result(result) => {
            are_sized(result.ok().into_iter().chain(result.err())).and(Ok(true))
        }
        _ => Ok(true),
    }
}

/// Returns whether `ty` is `locket:kernel/types.error`, `variant { retry(string), reject(string)
/// }`.
pub(crate) fn is_error(ty: &Type) -> bool {
    let Type::Variant(variant) = ty else {
        return false;
    };
    let error = [schema::Error::RETRY, schema::Error::REJECT];
    let error = error.map(|case| (case, Some(Type::String)));
    variant.cases().map(|case| (case.name, case.ty)).eq(error)
}

fn kind(ty: &Type) -> Option<Kind> {
    match ty {
        Type::Stream(stream) if stream.ty() == Some(Type::U8) => Some(Kind::Bytes),
        Type::Stream(stream) if is_output(stream) => Some(Kind::Output),
        Type::Tuple(tuple) if is_ended(tuple) => Some(Kind::Contents),
        _ => None,
    }
}

/// Returns whether `tuple` is a stream and how it ended, `tuple<stream<u8>, future<result<_,
/// error>>>`.
fn is_ended(tuple: &Tuple) -> bool {
    let types: Vec<Type> = tuple.types().collect();
    let [stream, Type::Future(future)] = types.as_slice() else {
        return false;
    };
    let Some(Type::Result(end)) = future.ty() else {
        return false;
    };
    kind(stream) == Some(Kind::Bytes)
        && end.ok().is_none()
        && end.err().as_ref().is_some_and(is_error)
}

/// Returns whether `stream` is one of `locket:programs/types.output`, `variant { stdout(list<u8>),
/// stderr(list<u8>), ended(exit) }`, whose `exit` is `variant { exited(u8), signaled(u8) }`.
fn is_output(stream: &StreamType) -> bool {
    let Some(Type::Variant(output)) = stream.ty() else {
        return false;
    };
    let cases: Vec<_> = output.cases().map(|case| (case.name, case.ty)).collect();
    let [
        ("stdout", Some(Type::List(stdout))),
        ("stderr", Some(Type::List(stderr))),
        ("ended", Some(Type::Variant(exit))),
    ] = cases.as_slice()
    else {
        return false;
    };
    let exits = ["exited", "signaled"].map(|case| (case, Some(Type::U8)));
    stdout.ty() == Type::U8
        && stderr.ty() == Type::U8
        && exit.cases().map(|case| (case.name, case.ty)).eq(exits)
}

struct Encoder<S> {
    store: S,
    message: Message,
}

impl<S: AsContextMut> Encoder<S> {
    fn put(&mut self, value: &(impl Serialize + ?Sized)) -> Result<()> {
        let bytes = std::mem::take(&mut self.message.value);
        self.message.value = postcard::to_extend(value, bytes)?;
        Ok(())
    }

    fn all<'a>(
        &mut self,
        values: impl IntoIterator<Item = &'a Val>,
        types: impl IntoIterator<Item: Borrow<Type>>,
    ) -> Result<()> {
        let mut values = values.into_iter().zip(types);
        values.try_for_each(|(value, ty)| self.value(value, ty.borrow()))
    }

    fn case(&mut self, index: usize, payload: Option<&Val>, ty: Option<Type>) -> Result<()> {
        self.put(&index)?;
        self.all(payload, ty)
    }

    fn value(&mut self, value: &Val, ty: &Type) -> Result<()> {
        if let Some(kind) = kind(ty) {
            self.message.body = pipe::out_of(&mut self.store, kind, value)?;
            return Ok(());
        }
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
            (Type::String, Val::String(value)) => self.put(value),
            (Type::List(list), Val::List(values)) => {
                self.put(&values.len())?;
                self.all(values, iter::repeat(&list.ty()))
            }
            (Type::Record(record), Val::Record(fields)) => {
                let types = record.fields().map(|field| field.ty);
                self.all(fields.iter().map(|(_, value)| value), types)
            }
            (Type::Tuple(tuple), Val::Tuple(values)) => self.all(values, tuple.types()),
            (Type::Variant(variant), Val::Variant(name, payload)) => {
                let mut cases = variant.cases().enumerate();
                let case = cases.find(|(_, case)| case.name == name);
                let (index, case) = case.ok_or_else(mismatch)?;
                self.case(index, payload.as_deref(), case.ty)
            }
            (Type::Enum(cases), Val::Enum(name)) => {
                let index = cases.names().position(|case| case == name);
                self.put(&index.ok_or_else(mismatch)?)
            }
            (Type::Option(option), Val::Option(value)) => {
                self.case(value.is_some().into(), value.as_deref(), Some(option.ty()))
            }
            (Type::Result(result), Val::Result(Ok(value))) => {
                self.case(0, value.as_deref(), result.ok())
            }
            (Type::Result(result), Val::Result(Err(value))) => {
                self.case(1, value.as_deref(), result.err())
            }
            (Type::Flags(flags), Val::Flags(set)) => {
                let bits = flags.names().enumerate();
                let bits = bits.filter(|(_, flag)| set.iter().any(|name| name == flag));
                let bits = bits.fold(0u64, |bits, (at, _)| bits | (1 << at));
                match flags.names().len() {
                    0..=8 => self.put(&u8::try_from(bits)?),
                    _ => self.put(&bits),
                }
            }
            _ => Err(mismatch()),
        }
    }
}

fn mismatch() -> wasmtime::Error {
    format_err!("a value is not of its type")
}

struct Decoder<'a, S> {
    store: S,
    bytes: &'a [u8],
    body: Option<Body>,
}

impl<'a, S: AsContextMut> Decoder<'a, S> {
    fn take<T: Deserialize<'a>>(&mut self) -> Result<T> {
        let (value, rest) = postcard::take_from_bytes(self.bytes)?;
        self.bytes = rest;
        Ok(value)
    }

    fn all(&mut self, types: impl IntoIterator<Item: Borrow<Type>>) -> Result<Vec<Val>> {
        let types = types.into_iter();
        types.map(|ty| self.value(ty.borrow())).collect()
    }

    /// Reads the length of a list. Each element takes at least a byte, so one larger than the bytes
    /// left is refused.
    fn length(&mut self) -> Result<usize> {
        let (length, left) = (self.take()?, self.bytes.len());
        ensure!(
            length <= left,
            "a length of {length} past the {left} bytes left"
        );
        Ok(length)
    }

    fn case<T>(&mut self, mut cases: impl Iterator<Item = T>) -> Result<T> {
        let index: u32 = self.take()?;
        let case = cases.nth(index.try_into()?);
        case.with_context(|| format!("no case {index}"))
    }

    fn payload(&mut self, ty: Option<Type>) -> Result<Option<Box<Val>>> {
        ty.map(|ty| self.value(&ty).map(Box::new)).transpose()
    }

    fn value(&mut self, ty: &Type) -> Result<Val> {
        if let Some(kind) = kind(ty) {
            let body = self.body.take().context("a second stream")?;
            return pipe::into(&mut self.store, body, kind);
        }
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
            Type::String => Val::String(self.take()?),
            Type::List(list) => {
                let length = self.length()?;
                Val::List(self.all(iter::repeat_n(&list.ty(), length))?)
            }
            Type::Record(record) => {
                let fields = (record.fields())
                    .map(|field| Ok((field.name.to_owned(), self.value(&field.ty)?)));
                Val::Record(fields.collect::<Result<_>>()?)
            }
            Type::Tuple(tuple) => Val::Tuple(self.all(tuple.types())?),
            Type::Variant(variant) => {
                let case = self.case(variant.cases())?;
                Val::Variant(case.name.to_owned(), self.payload(case.ty)?)
            }
            Type::Enum(cases) => Val::Enum(self.case(cases.names())?.to_owned()),
            Type::Option(option) => {
                let ty = self.case([None, Some(option.ty())].into_iter())?;
                Val::Option(self.payload(ty)?)
            }
            Type::Result(result) => Val::Result(match self.case([true, false].into_iter())? {
                true => Ok(self.payload(result.ok())?),
                false => Err(self.payload(result.err())?),
            }),
            Type::Flags(flags) => {
                let bits = match flags.names().len() {
                    0..=8 => self.take::<u8>()?.into(),
                    _ => self.take::<u64>()?,
                };
                let set = flags.names().enumerate();
                let set = set.filter(|(at, _)| bits & (1 << at) != 0);
                let set: Vec<String> = set.map(|(_, name)| name.to_owned()).collect();
                ensure!(
                    set.len() == bits.count_ones() as usize,
                    "a bit set past the flags"
                );
                Val::Flags(set)
            }
            _ => return Err(mismatch()),
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::sample::Index;
    use proptest::{prop_assert_eq, proptest};
    use wasmtime::Store;
    use wasmtime::component::Component;
    use wasmtime::component::types::ComponentItem;

    use super::*;
    use crate::engine::engine;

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
              (param "wide" $wide'))))))
    "#;

    #[derive(Debug, Clone, Serialize, Deserialize, proptest_derive::Arbitrary)]
    struct Record {
        byte: u8,
        text: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, proptest_derive::Arbitrary)]
    enum Variant {
        Unit,
        Number(u32),
        Record(Record),
    }

    #[derive(Debug, Clone, Copy, Serialize, Deserialize, proptest_derive::Arbitrary)]
    enum Enumeration {
        First,
        Second,
        Third,
    }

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
    }

    fn record(record: &Record) -> Val {
        Val::Record(vec![
            ("byte".into(), Val::U8(record.byte)),
            ("text".into(), Val::String(record.text.clone())),
        ])
    }

    fn variant(variant: &Variant) -> Val {
        let (case, payload) = match variant {
            Variant::Unit => ("unit", None),
            Variant::Number(number) => ("number", Some(Val::U32(*number))),
            Variant::Record(payload) => ("record", Some(record(payload))),
        };
        Val::Variant(case.into(), payload.map(Box::new))
    }

    fn flags(bits: u16, count: u8) -> Val {
        let names = (0..count).filter(|at| bits & (1 << at) != 0);
        Val::Flags(names.map(|at| char::from(b'a' + at).to_string()).collect())
    }

    impl Zoo {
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
            ]
        }
    }

    fn params() -> Vec<(String, Type)> {
        let engine = engine();
        let component = Component::new(engine, ZOO).expect("the zoo compiles");
        let ty = component.component_type();
        let zoo = ty.get_import(engine, "zoo").map(|zoo| zoo.ty);
        let Some(ComponentItem::ComponentInstance(zoo)) = zoo else {
            panic!("the zoo imports an instance");
        };
        let func = zoo.get_export(engine, "zoo").map(|func| func.ty);
        let Some(ComponentItem::ComponentFunc(func)) = func else {
            panic!("the zoo has one function");
        };
        func.params()
            .map(|(name, ty)| (name.to_owned(), ty))
            .collect()
    }

    fn decoded(bytes: &[u8], types: &[Type]) -> Result<Vec<Val>, String> {
        let message = Message::from(bytes.to_vec());
        let decoded = decode(Store::new(engine(), ()), message, types);
        decoded.map_err(|error| error.to_string())
    }

    proptest! {
        #[test]
        fn values_are_the_bytes_postcard_writes_of_their_serde_counterpart(zoo: Zoo) {
            let types: Vec<Type> = params().into_iter().map(|(_, ty)| ty).collect();
            let bytes = postcard::to_allocvec(&zoo).expect("postcard encodes the zoo");
            let encoded = encode(Store::new(engine(), ()), &zoo.values(), &types);
            prop_assert_eq!(&encoded.expect("the zoo is encoded").value, &bytes);
            prop_assert_eq!(decoded(&bytes, &types), Ok(zoo.values()));
        }

        #[test]
        fn any_bytes_are_refused_or_are_values(at: Index, bytes: Vec<u8>) {
            let types = [at.get(&params()).1.clone()];
            if let Ok(values) = decoded(&bytes, &types) {
                let encoded = encode(Store::new(engine(), ()), &values, &types);
                let bytes = encoded.expect("a value is encoded").value;
                prop_assert_eq!(decoded(&bytes, &types), Ok(values));
            }
        }
    }

    #[test]
    fn bytes_that_encode_no_value_of_the_type_are_refused() {
        let table: [(&str, &[u8], &str); 5] = [
            ("u8", &[7, 0], "1 bytes past the values"),
            ("u8", &[], "Hit the end of buffer, expected more data"),
            ("enumeration", &[3], "no case 3"),
            ("flags", &[1 << 3], "a bit set past the flags"),
            (
                "bytes",
                &[0xe8, 0x07, 1, 2, 3],
                "a length of 1000 past the 3 bytes left",
            ),
        ];
        let params = params();
        for (name, bytes, reason) in table {
            let param = params.iter().find(|(param, _)| param == name);
            let (_, ty) = param.expect("a parameter of `zoo`").clone();
            assert_eq!(decoded(bytes, &[ty]), Err(reason.to_owned()), "{name}");
        }
    }
}
