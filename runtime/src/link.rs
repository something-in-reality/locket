//! The link: each function of an interface a component imports, defined from the component's
//! type alone as a host function that hands the request to a [`Target`]; and its export's side,
//! which calls the function the target names in the exporter's store.
//!
//! A request crosses as a [`Message`](crate::Message): its values as postcard ([`codec`]), and a
//! [`Pipe`](crate::Pipe) for each `stream<u8>` among them, which carries the stream's end where
//! the value pairs the stream with its `future<result<_, error>>`. A function of a linked
//! interface answers `result<_, error>`, where `error` is `locket:component/types`'s: the response
//! carries its `ok` back as a message, and its `error`, or the [`Error`] of a request the target
//! does not answer, as the request's error.

use std::sync::Arc;

use futures::future::BoxFuture;
use schema::Error;
use wasmtime::component::types::{ComponentFunc, ComponentItem, Type};
use wasmtime::component::{Accessor, Component, Func, Linker, Val};
use wasmtime::{Engine, bail, format_err};

use crate::{codec, pipe};

/// A message whose value is the postcard of its values' tuple.
type Message = crate::Message<Vec<u8>>;

/// What answers the requests of one interface a component imports: an export on this host or on
/// another, or a native component.
pub(crate) trait Target: Send + Sync + 'static {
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

/// Returns whether `item` is an interface of types alone: one with no function, which reaches
/// nothing and is linked as an empty instance.
pub(crate) fn types_only(item: &ComponentItem, engine: &Engine) -> bool {
    match item {
        ComponentItem::ComponentInstance(instance) => instance
            .exports(engine)
            .all(|(_, export)| matches!(export.ty, ComponentItem::Type(_))),
        _ => false,
    }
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
    let mut request = Message::from(Vec::new());
    accessor.with(|mut store| {
        codec::encode(params, &types, &mut request.value, &mut |stream, end| {
            request.streams.push(pipe::out_of(&mut store, stream, end)?);
            Ok(())
        })
    })?;
    let Some(Type::Result(answer)) = ty.results().next() else {
        bail!("a linked function answers one `result`");
    };
    let types: Vec<Type> = answer.ok().into_iter().collect();
    let error = match target.call(function, request).await {
        Ok(response) => {
            let mut pipes = response.streams.into_iter();
            let decoded = accessor.with(|mut store| {
                codec::decode(&response.value, &types, &mut |ended| {
                    let pipe = pipes
                        .next()
                        .ok_or_else(|| format_err!("a stream lacks its bytes"))?;
                    pipe::into(&mut store, pipe, ended)
                })
            });
            match decoded {
                Ok(values) => {
                    let ok = values.into_iter().next().map(Box::new);
                    results[0] = Val::Result(Ok(ok));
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
/// the message of the `ok` of its `result<_, error>`, or its `error`.
///
/// # Errors
///
/// Returns the trap where the call traps. A request whose values do not decode, or to a function
/// that answers other than one `result<_, error>`, is answered with [`Error::Reject`].
pub(crate) async fn serve<T: Send + 'static>(
    accessor: &Accessor<T>,
    func: Func,
    request: Message,
) -> wasmtime::Result<Result<Message, Error>> {
    let ty = accessor.with(|store| func.ty(&store));
    let types: Vec<Type> = ty.params().map(|(_, ty)| ty).collect();
    let mut pipes = request.streams.into_iter();
    let params = accessor.with(|mut store| {
        codec::decode(&request.value, &types, &mut |ended| {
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
    let results: Vec<Type> = ty.results().collect();
    let [Type::Result(answer)] = results.as_slice() else {
        let refused = Error::Reject("the function answers other than one `result`".into());
        return Ok(Err(refused));
    };
    let mut values = vec![Val::Bool(false)];
    func.call_concurrent(accessor, &params, &mut values).await?;
    let ok = match values.pop() {
        Some(Val::Result(Ok(ok))) => ok,
        Some(Val::Result(Err(error))) => return Ok(Err(failed(error.as_deref()))),
        _ => bail!("a function's `result` is no result"),
    };
    let types: Vec<Type> = answer.ok().into_iter().collect();
    let values: Vec<Val> = ok.map(|ok| *ok).into_iter().collect();
    let mut response = Message::from(Vec::new());
    accessor.with(|mut store| {
        codec::encode(&values, &types, &mut response.value, &mut |stream, end| {
            response
                .streams
                .push(pipe::out_of(&mut store, stream, end)?);
            Ok(())
        })
    })?;
    Ok(Ok(response))
}

/// Returns the [`Error`] the `error` of a function's `result` is: `retry` or `reject`, with its
/// reason.
fn failed(error: Option<&Val>) -> Error {
    match error {
        Some(Val::Variant(case, Some(reason))) => {
            let reason = match &**reason {
                Val::String(reason) => reason.clone(),
                other => format!("{other:?}"),
            };
            match case.as_str() {
                "retry" => Error::Retry(reason),
                _ => Error::Reject(reason),
            }
        }
        other => Error::Reject(format!("the function failed: {other:?}")),
    }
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
