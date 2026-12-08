//! A [`Val`] as postcard, laid out by its [`Type`], so that a serde type of the same shape reads
//! and writes the same bytes.
//!
//! Each type is written as serde's data model writes its Rust counterpart: a record as a struct,
//! a tuple as a tuple, a `list` as a sequence, a `variant`, `enum` and `result` as an enum, an
//! `option` as an option, `flags` as the integer of its bits (as `bitflags` writes it), a `map`
//! as a map, a fixed-length list as an array. A `stream<u8>` is written as the unit: its bytes
//! are carried beside the value, and each is handed out in the order the type lays the value
//! out. A `tuple<stream<u8>, future<result<_, error>>>` is a stream and the future of how it
//! ended, handed out together. Any other `future`, a stream of other than `u8`, a resource and an
//! `error-context` are not carried.

use serde::{Deserialize, Serialize};
use wasmtime::component::types::{Tuple, Type};
use wasmtime::component::{FutureAny, StreamAny, Val};
use wasmtime::{Result, bail, ensure, format_err};

/// Appends `values`, of `types`, to `bytes` as the postcard of their tuple, and hands each stream
/// in them to `stream`, in order, with the future of its end where the value pairs it with one.
///
/// # Errors
///
/// Returns an error where a value is not of its type, where a type is not carried, or where
/// `stream` fails.
pub(crate) fn encode(
    values: &[Val],
    types: &[Type],
    bytes: &mut Vec<u8>,
    stream: &mut dyn FnMut(StreamAny, Option<FutureAny>) -> Result<()>,
) -> Result<()> {
    ensure!(
        values.len() == types.len(),
        "{} values of {} types",
        values.len(),
        types.len()
    );
    let mut encoder = Encoder { bytes, stream };
    for (value, ty) in values.iter().zip(types) {
        encoder.value(value, ty)?;
    }
    Ok(())
}

/// Returns the values of `types` that `bytes` holds, the postcard of their tuple, each stream in
/// them made by `stream`, in order. `stream` is told whether the value pairs the stream with the
/// future of its end, and makes that future where it does.
///
/// # Errors
///
/// Returns an error where `bytes` is not the postcard of the values of `types`, whole, where a
/// type is not carried, or where `stream` fails or makes no future where one is asked for.
pub(crate) fn decode(
    bytes: &[u8],
    types: &[Type],
    stream: &mut dyn FnMut(bool) -> Result<(StreamAny, Option<FutureAny>)>,
) -> Result<Vec<Val>> {
    let mut decoder = Decoder { bytes, stream };
    let values = types
        .iter()
        .map(|ty| decoder.value(ty))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        decoder.bytes.is_empty(),
        "{} bytes past the values",
        decoder.bytes.len()
    );
    Ok(values)
}

/// Returns an error where `ty` or a type within it is not carried: a resource, a `future` other
/// than a stream's end, an `error-context`, or a `stream` of other than `u8`.
///
/// # Errors
///
/// Returns the type that is not carried.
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
        | Type::Enum(_)
        | Type::Flags(_) => Ok(()),
        Type::List(list) => carried(&list.ty()),
        Type::FixedLengthList(list) => carried(&list.ty()),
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
            _ => bail!("a stream of other than `u8` is not carried"),
        },
        Type::Own(_) | Type::Borrow(_) => bail!("a resource is not carried"),
        Type::Future(_) => bail!(
            "a future is carried only as a stream's end, in \
             `tuple<stream<u8>, future<result<_, error>>>`"
        ),
        Type::ErrorContext => bail!("an `error-context` is not carried"),
    }
}

/// Returns whether `ty` is `locket:component/types.error`:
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
            ("retry", Some(Type::String)),
            ("reject", Some(Type::String))
        ]
    )
}

/// Returns whether `tuple` is a stream and the future of its end:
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
    stream: &'a mut dyn FnMut(StreamAny, Option<FutureAny>) -> Result<()>,
}

impl Encoder<'_> {
    /// Appends the postcard of `value`.
    fn put<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let bytes = std::mem::take(self.bytes);
        *self.bytes = postcard::to_extend(value, bytes)?;
        Ok(())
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
                ensure!(
                    values.len() == list.len() as usize,
                    "{} values of a list of {}",
                    values.len(),
                    list.len()
                );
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
                ensure!(
                    record.fields().len() == values.len(),
                    "{} fields of a record of {}",
                    values.len(),
                    record.fields().len()
                );
                for (field, (name, value)) in record.fields().zip(values) {
                    ensure!(
                        field.name == name,
                        "field `{name}` where `{}` is",
                        field.name
                    );
                    self.value(value, &field.ty)?;
                }
                Ok(())
            }
            (Type::Tuple(tuple), Val::Tuple(values)) if is_ended(tuple) => {
                match values.as_slice() {
                    [Val::Stream(stream), Val::Future(end)] => {
                        (self.stream)(stream.clone(), Some(end.clone()))
                    }
                    _ => bail!("a value is not of its type"),
                }
            }
            (Type::Tuple(tuple), Val::Tuple(values)) => {
                ensure!(
                    tuple.types().len() == values.len(),
                    "{} values of a tuple of {}",
                    values.len(),
                    tuple.types().len()
                );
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
                    .ok_or_else(|| format_err!("no case `{name}`"))?;
                self.put(&u32::try_from(index)?)?;
                self.payload(case.ty.as_ref(), payload.as_deref())
            }
            (Type::Enum(cases), Val::Enum(name)) => {
                let index = cases
                    .names()
                    .position(|case| case == name)
                    .ok_or_else(|| format_err!("no case `{name}`"))?;
                self.put(&u32::try_from(index)?)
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
                    Ok(payload) => (0u32, result.ok(), payload),
                    Err(payload) => (1, result.err(), payload),
                };
                self.put(&index)?;
                self.payload(ty.as_ref(), payload.as_deref())
            }
            (Type::Flags(flags), Val::Flags(set)) => {
                let names: Vec<&str> = flags.names().collect();
                let mut bits = 0u64;
                for name in set {
                    let at = names
                        .iter()
                        .position(|flag| flag == name)
                        .ok_or_else(|| format_err!("no flag `{name}`"))?;
                    bits |= 1 << at;
                }
                match names.len() {
                    0..=8 => self.put(&u8::try_from(bits)?),
                    9..=16 => self.put(&u16::try_from(bits)?),
                    17..=32 => self.put(&u32::try_from(bits)?),
                    33..=64 => self.put(&bits),
                    more => bail!("flags of {more} are not carried"),
                }
            }
            (Type::Stream(_), Val::Stream(stream)) => {
                carried(ty)?;
                (self.stream)(stream.clone(), None)
            }
            (ty, _) => {
                carried(ty)?;
                bail!("a value is not of its type")
            }
        }
    }

    /// Appends `payload`, of `ty`, of a case.
    fn payload(&mut self, ty: Option<&Type>, payload: Option<&Val>) -> Result<()> {
        match (ty, payload) {
            (Some(ty), Some(payload)) => self.value(payload, ty),
            (None, None) => Ok(()),
            (Some(_), None) => bail!("a case lacks its payload"),
            (None, Some(_)) => bail!("a case of no payload has one"),
        }
    }
}

/// Reads values from bytes.
struct Decoder<'a, 'b> {
    bytes: &'a [u8],
    stream: &'b mut dyn FnMut(bool) -> Result<(StreamAny, Option<FutureAny>)>,
}

impl<'a> Decoder<'a, '_> {
    /// Reads the postcard of a `T`.
    fn take<T: Deserialize<'a>>(&mut self) -> Result<T> {
        let (value, rest) = postcard::take_from_bytes(self.bytes)?;
        self.bytes = rest;
        Ok(value)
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
                let length: usize = self.take()?;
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
                let length: usize = self.take()?;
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
                let (stream, end) = (self.stream)(true)?;
                let end = end.ok_or_else(|| format_err!("a stream lacks its end"))?;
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
                let case = variant
                    .cases()
                    .nth(index as usize)
                    .ok_or_else(|| format_err!("no case {index}"))?;
                let payload = self.payload(case.ty.as_ref())?;
                Val::Variant(case.name.to_owned(), payload)
            }
            Type::Enum(cases) => {
                let index: u32 = self.take()?;
                let name = cases
                    .names()
                    .nth(index as usize)
                    .ok_or_else(|| format_err!("no case {index}"))?;
                Val::Enum(name.to_owned())
            }
            Type::Option(option) => match self.take::<bool>()? {
                false => Val::Option(None),
                true => Val::Option(Some(Box::new(self.value(&option.ty())?))),
            },
            Type::Result(result) => match self.take::<u32>()? {
                0 => Val::Result(Ok(self.payload(result.ok().as_ref())?)),
                1 => Val::Result(Err(self.payload(result.err().as_ref())?)),
                index => bail!("no case {index} of a result"),
            },
            Type::Flags(flags) => {
                let names: Vec<&str> = flags.names().collect();
                let bits = match names.len() {
                    0..=8 => u64::from(self.take::<u8>()?),
                    9..=16 => u64::from(self.take::<u16>()?),
                    17..=32 => u64::from(self.take::<u32>()?),
                    33..=64 => self.take::<u64>()?,
                    more => bail!("flags of {more} are not carried"),
                };
                let past = u32::try_from(names.len())
                    .ok()
                    .and_then(|n| bits.checked_shr(n));
                ensure!(past.unwrap_or(0) == 0, "bits past the flags");
                let set = names
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| bits & (1 << at) != 0)
                    .map(|(_, name)| (*name).to_owned());
                Val::Flags(set.collect())
            }
            Type::Stream(_) => {
                carried(ty)?;
                Val::Stream((self.stream)(false)?.0)
            }
            Type::Own(_) | Type::Borrow(_) | Type::Future(_) | Type::ErrorContext => {
                carried(ty)?;
                bail!("a type is not carried")
            }
        })
    }

    /// Reads the payload of a case, of `ty`.
    fn payload(&mut self, ty: Option<&Type>) -> Result<Option<Box<Val>>> {
        ty.map(|ty| self.value(ty).map(Box::new)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use wasmtime::component::Component;
    use wasmtime::component::types::ComponentItem;

    use super::*;

    /// The record a test encodes, as serde lays it out.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct Workload {
        name: String,
        steps: u32,
        tags: Vec<String>,
        seed: Option<u64>,
    }

    #[test]
    fn values_cross_as_postcard_of_their_type() {
        let engine = crate::runtime::engine();
        let component = Component::new(
            engine,
            r#"
            (component
              (import "verify:prover/prover@1.0.0" (instance
                (type $workload (record
                  (field "name" string)
                  (field "steps" u32)
                  (field "tags" (list string))
                  (field "seed" (option u64))))
                (export "workload" (type (eq $workload)))
              ))
            )
            "#,
        )
        .expect("the component compiles");
        let types = component.component_type();
        let import = types.get_import(engine, "verify:prover/prover@1.0.0");
        let Some(ComponentItem::ComponentInstance(interface)) = import.map(|import| import.ty)
        else {
            panic!("the component imports the interface");
        };
        let Some(ComponentItem::Type(ty)) = interface.get_export(engine, "workload").map(|e| e.ty)
        else {
            panic!("the interface has the record `workload`");
        };
        for seed in [Some(u64::MAX - 1), None] {
            let workload = Workload {
                name: "fold".into(),
                steps: 7,
                tags: vec!["a".into(), String::new(), "ü".into()],
                seed,
            };
            let tags = workload.tags.iter().cloned().map(Val::String).collect();
            let value = Val::Record(vec![
                ("name".into(), Val::String(workload.name.clone())),
                ("steps".into(), Val::U32(workload.steps)),
                ("tags".into(), Val::List(tags)),
                (
                    "seed".into(),
                    Val::Option(seed.map(|seed| Box::new(Val::U64(seed)))),
                ),
            ]);
            let mut bytes = Vec::new();
            let no_stream = &mut |_, _| panic!("a workload has no stream");
            encode(
                std::slice::from_ref(&value),
                std::slice::from_ref(&ty),
                &mut bytes,
                no_stream,
            )
            .expect("a workload encodes");
            assert_eq!(
                bytes,
                postcard::to_allocvec(&workload).expect("a workload encodes")
            );
            let decoded = decode(&bytes, std::slice::from_ref(&ty), &mut |_| {
                panic!("a workload has no stream")
            });
            assert_eq!(decoded.expect("a workload decodes"), vec![value]);
        }
    }
}
