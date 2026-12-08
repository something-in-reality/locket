//! The link: each function of an interface a component imports, defined from the component's
//! type alone as a host function that hands the request to a [`Target`]; and its export's side,
//! which calls the function the target names in the exporter's store.
//!
//! A request crosses as a [`Message`]: its values as postcard ([`codec`]), and a [`Pipe`] for
//! each `stream<u8>` among them, which carries the stream's end where the value pairs the stream
//! with its `future<result<_, error>>`. The same message carries the response back. A function of
//! a linked interface answers `result<_, error>`, where `error` is `locket:component/types`'s: a
//! request the target does not answer is answered with its [`Error`].

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use futures::Stream;
use futures::future::BoxFuture;
use locket::Error;
use wasmtime::component::types::{ComponentFunc, ComponentItem, Type};
use wasmtime::component::{Accessor, Component, Func, Linker, Val};
use wasmtime::{Engine, bail, format_err};

use crate::{codec, pipe};

/// The bytes of a `stream<u8>`, in order, and how it ended: cleanly where it yields no more, and
/// with the error it yields last otherwise.
pub type Pipe = Pin<Box<dyn Stream<Item = Result<Bytes, Error>> + Send>>;

/// A request's or a response's values: their postcard, and the bytes of each stream among them,
/// in the order the values lay them out.
#[derive(Default)]
pub struct Message {
    /// The postcard of the values' tuple.
    pub bytes: Vec<u8>,
    /// The bytes of each stream.
    pub streams: Vec<Pipe>,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("bytes", &self.bytes.len())
            .field("streams", &self.streams.len())
            .finish()
    }
}

impl Message {
    /// Returns the message of `value`'s postcard, with no stream.
    pub fn of<T: serde::Serialize>(value: &T) -> Message {
        Message {
            bytes: locket::encode(value),
            streams: Vec::new(),
        }
    }
}

/// What answers the requests of one interface: an export on this host or on another, or a native
/// component.
pub trait Target: Send + Sync + 'static {
    /// Answers `request` to the function `function`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the export is unreachable, trapped or stopped, and
    /// [`Error::Reject`] where no route allows the request, the export has no such function, or
    /// the values are not of its types.
    fn call(&self, function: &str, request: Message) -> BoxFuture<'static, Result<Message, Error>>;
}

/// Defines in `linker` each function of `interface`, which `component` imports, as a host
/// function that hands its request to `target`.
///
/// # Errors
///
/// Returns an error where `component` does not import `interface`, where the interface has a
/// resource or a value that is not carried, where a function does not answer `result<_, error>`,
/// or where `linker` defines the interface already.
pub(crate) fn link<T: Send + 'static>(
    linker: &mut Linker<T>,
    component: &Component,
    interface: &str,
    target: Arc<dyn Target>,
) -> wasmtime::Result<()> {
    let engine = component.engine();
    let ty = component.component_type();
    let import = ty
        .get_import(engine, interface)
        .ok_or_else(|| format_err!("no import `{interface}`"))?;
    let functions = functions(interface, import.ty, engine)?;
    let mut instance = linker.instance(interface)?;
    for name in functions {
        let function: Arc<str> = name.as_str().into();
        let target = target.clone();
        instance.func_new_concurrent(&name, move |accessor, ty, params, results| {
            let (function, target) = (function.clone(), target.clone());
            Box::pin(
                async move { request(accessor, &*target, &function, &ty, params, results).await },
            )
        })?;
    }
    Ok(())
}

/// Returns the names of the functions of `interface`, whose type is `item`.
///
/// # Errors
///
/// Returns an error where `item` is no interface, has a resource or a value that is not carried,
/// or has a function that does not answer `result<_, error>`.
pub(crate) fn functions(
    interface: &str,
    item: ComponentItem,
    engine: &Engine,
) -> wasmtime::Result<Vec<String>> {
    let ComponentItem::ComponentInstance(instance) = item else {
        bail!("`{interface}` is not an interface");
    };
    let mut functions = Vec::new();
    for (name, export) in instance.exports(engine) {
        let refused = |error: wasmtime::Error| format_err!("`{interface}/{name}`: {error}");
        match export.ty {
            ComponentItem::ComponentFunc(func) => {
                func.params()
                    .try_for_each(|(_, ty)| codec::carried(&ty))
                    .map_err(refused)?;
                answers(&func).map_err(refused)?;
                functions.push(name.to_owned());
            }
            ComponentItem::Type(ty) => codec::carried(&ty).map_err(refused)?,
            ComponentItem::Resource(_) => {
                bail!("`{interface}` has the resource `{name}`, which is not carried")
            }
            _ => bail!("`{interface}` exports `{name}`, which is no function or type"),
        }
    }
    Ok(functions)
}

/// Returns an error where `func` does not answer one `result<_, error>` of carried types.
fn answers(func: &ComponentFunc) -> wasmtime::Result<()> {
    let results: Vec<Type> = func.results().collect();
    let [Type::Result(result)] = results.as_slice() else {
        bail!("a linked function answers one `result`");
    };
    if !result.err().as_ref().is_some_and(codec::is_error) {
        bail!("a linked function fails with `variant {{ retry(string), reject(string) }}`");
    }
    codec::carried(&results[0])
}

/// Hands the request of `params`, to `function`, to `target`, and writes its response, or the
/// error it was not answered with, to `results`.
///
/// # Errors
///
/// Returns an error, which traps the importer, where a value is not of its type.
async fn request<T: Send + 'static>(
    accessor: &Accessor<T>,
    target: &dyn Target,
    function: &str,
    ty: &ComponentFunc,
    params: &[Val],
    results: &mut [Val],
) -> wasmtime::Result<()> {
    let types: Vec<Type> = ty.params().map(|(_, ty)| ty).collect();
    let mut request = Message::default();
    accessor.with(|mut store| {
        codec::encode(params, &types, &mut request.bytes, &mut |stream, end| {
            request.streams.push(pipe::out_of(&mut store, stream, end)?);
            Ok(())
        })
    })?;
    let types: Vec<Type> = ty.results().collect();
    let error = match target.call(function, request).await {
        Ok(response) => {
            let mut pipes = response.streams.into_iter();
            let decoded = accessor.with(|mut store| {
                codec::decode(&response.bytes, &types, &mut |ended| {
                    let pipe = pipes
                        .next()
                        .ok_or_else(|| format_err!("a stream lacks its bytes"))?;
                    pipe::into(&mut store, pipe, ended)
                })
            });
            match decoded {
                Ok(values) => {
                    for (result, value) in results.iter_mut().zip(values) {
                        *result = value;
                    }
                    return Ok(());
                }
                Err(error) => Error::Reject(format!("the response does not decode: {error}")),
            }
        }
        Err(error) => error,
    };
    results[0] = refused(error);
    Ok(())
}

/// Returns `error` as the failure of a linked function's `result`.
fn refused(error: Error) -> Val {
    let (case, reason) = match error {
        Error::Retry(reason) => ("retry", reason),
        Error::Reject(reason) => ("reject", reason),
    };
    let error = Val::Variant(case.to_owned(), Some(Box::new(Val::String(reason))));
    Val::Result(Err(Some(Box::new(error))))
}

/// Calls `func`, an export of the store of `accessor`, with the values of `request`, and returns
/// the message of its results.
///
/// # Errors
///
/// Returns the trap where the call traps. A request whose values do not decode is answered with
/// [`Error::Reject`].
pub(crate) async fn serve<T: Send + 'static>(
    accessor: &Accessor<T>,
    func: Func,
    request: Message,
) -> wasmtime::Result<Result<Message, Error>> {
    let ty = accessor.with(|store| func.ty(&store));
    let types: Vec<Type> = ty.params().map(|(_, ty)| ty).collect();
    let mut pipes = request.streams.into_iter();
    let params = accessor.with(|mut store| {
        codec::decode(&request.bytes, &types, &mut |ended| {
            let pipe = pipes
                .next()
                .ok_or_else(|| format_err!("a stream lacks its bytes"))?;
            pipe::into(&mut store, pipe, ended)
        })
    });
    let params = match params {
        Ok(params) => params,
        Err(error) => {
            let error = Error::Reject(format!("the request does not decode: {error}"));
            return Ok(Err(error));
        }
    };
    let mut results = vec![Val::Bool(false); ty.results().len()];
    func.call_concurrent(accessor, &params, &mut results)
        .await?;
    let types: Vec<Type> = ty.results().collect();
    let mut response = Message::default();
    accessor.with(|mut store| {
        codec::encode(&results, &types, &mut response.bytes, &mut |stream, end| {
            response
                .streams
                .push(pipe::out_of(&mut store, stream, end)?);
            Ok(())
        })
    })?;
    Ok(Ok(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A target that answers no request.
    struct Refusing;

    impl Target for Refusing {
        fn call(&self, _: &str, _: Message) -> BoxFuture<'static, Result<Message, Error>> {
            Box::pin(async { Err(Error::Reject("refused".into())) })
        }
    }

    #[test]
    fn an_interface_with_a_resource_is_refused_when_it_is_linked() {
        let engine = crate::runtime::engine();
        let keys = Component::new(
            engine,
            r#"
            (component
              (import "verify:keys/keys@1.0.0" (instance
                (export "key" (type (sub resource)))
              ))
            )
            "#,
        )
        .expect("the component compiles");
        let mut linker = Linker::<()>::new(engine);
        let linked = link(
            &mut linker,
            &keys,
            "verify:keys/keys@1.0.0",
            Arc::new(Refusing),
        );
        let error = linked.expect_err("a resource is refused");
        assert!(error.to_string().contains("resource"), "{error}");
    }
}
