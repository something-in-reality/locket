//! Linking: each function of an interface a component imports is defined, using only the
//! component's type, as a host function that sends the request to a [`Target`]. On the export
//! side, the named function is called in the exporter's store.
//!
//! A request is sent as a [`Message`](crate::Message): its values encoded as postcard
//! ([`codec`]), and a `BoxStream` for each `stream<u8>` among them, which also carries the
//! stream's end if the value pairs the stream with a `future<result<_, error>>`. A function of a
//! linked interface returns `result<_, error>`, where `error` is the type from
//! `locket:kernel/types`. Its `ok` value is returned as the response message, and its `error`,
//! or the [`Error`] of a request the target does not answer, is returned as the request's error.

use std::sync::Arc;

use futures::future::BoxFuture;
use schema::Error;
use wasmtime::component::types::{ComponentFunc, ComponentItem, Type};
use wasmtime::component::{Accessor, Component, Func, Linker, Val};
use wasmtime::{Engine, bail, format_err};

use crate::{Message, codec, pipe};

/// The handler of the requests of one interface a component imports: an export on this host or
/// another host, or a native component.
pub(crate) trait Target: Send + Sync + 'static {
    /// Handles `request` to the function `function` and returns the response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the export is unreachable, trapped or stopped, and
    /// [`Error::Reject`] if no route allows the request, the export has no such function, or the
    /// values do not match its types.
    fn call(&self, function: &str, request: Message) -> BoxFuture<'static, Result<Message, Error>>;
}

/// Defines in `linker` each function of `interface`, which `component` imports, as a host
/// function that sends its request to `target`.
///
/// # Errors
///
/// Returns an error if `component` does not import `interface`, if the interface has a resource
/// or a value that cannot be carried, if a function does not return `result<_, error>`, or if
/// `linker` already defines the interface.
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

/// Returns whether `item` is an interface that contains only types. Such an interface has no
/// functions, gives access to nothing, and is linked as an empty instance.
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
/// Returns an error if `item` is not an interface, has a resource or a value that cannot be
/// carried, or has a function that does not return `result<_, error>`.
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
                    .map_err(wasmtime::Error::from)
                    .map_err(refused)?;
                answers(&func).map_err(refused)?;
                functions.push(name.to_owned());
            }
            ComponentItem::Type(ty) => (codec::carried(&ty))
                .map_err(wasmtime::Error::from)
                .map_err(refused)?,
            ComponentItem::Resource(_) => {
                bail!("`{interface}` has the resource `{name}`, which is not carried")
            }
            _ => bail!("`{interface}` exports `{name}`, which is no function or type"),
        }
    }
    Ok(functions)
}

/// Returns an error if `func` does not return exactly one `result<_, error>` of carried types.
fn answers(func: &ComponentFunc) -> wasmtime::Result<()> {
    let results: Vec<Type> = func.results().collect();
    let [Type::Result(result)] = results.as_slice() else {
        bail!("a linked function answers one `result`");
    };
    if !result.err().as_ref().is_some_and(codec::is_error) {
        bail!("a linked function fails with `variant {{ retry(string), reject(string) }}`");
    }
    Ok(codec::carried(&results[0])?)
}

/// Sends the request made of `params`, to `function`, to `target`, and writes the response, or
/// the error returned instead, to `results`.
///
/// # Errors
///
/// Returns an error, which traps the importer, if a value does not match its type.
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
                Err(error) => Error::Reject(format!("failed to decode response: {error}")),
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
        Error::Retry(reason) => (Error::RETRY, reason),
        Error::Reject(reason) => (Error::REJECT, reason),
    };
    let error = Val::Variant(case.to_owned(), Some(Box::new(Val::String(reason))));
    Val::Result(Err(Some(Box::new(error))))
}

/// Calls `func`, an export of the store of `accessor`, with the values of `request`, and returns
/// the `ok` value of its `result<_, error>` as a message, or its `error`.
///
/// # Errors
///
/// Returns the trap if the call traps. If the request's values do not decode, or the function
/// does not return exactly one `result<_, error>`, the response is [`Error::Reject`].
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
            let error = Error::Reject(format!("failed to decode request: {error}"));
            return Ok(Err(error));
        }
    };
    let results: Vec<Type> = ty.results().collect();
    let [Type::Result(answer)] = results.as_slice() else {
        let refused = Error::Reject("expected the function to return one `result`".into());
        return Ok(Err(refused));
    };
    let mut values = vec![Val::Bool(false)];
    func.call_concurrent(accessor, &params, &mut values).await?;
    let ok = match values.pop() {
        Some(Val::Result(Ok(ok))) => ok,
        Some(Val::Result(Err(error))) => return Ok(Err(failed(error.as_deref())?)),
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

/// Returns the [`Error`] for the `error` value of a function's `result`: `retry` or `reject`,
/// with its reason.
///
/// # Errors
///
/// Returns an error, which traps the caller, if the value is not a case of `error`: the function's
/// type was checked to return `locket:kernel/types`' `error`, so the component broke its type.
fn failed(error: Option<&Val>) -> wasmtime::Result<Error> {
    match error {
        Some(Val::Variant(case, Some(reason))) => {
            let Val::String(reason) = &**reason else {
                bail!("the reason of an `error` is no string: {reason:?}");
            };
            match case.as_str() {
                case if case == Error::RETRY => Ok(Error::Retry(reason.clone())),
                case if case == Error::REJECT => Ok(Error::Reject(reason.clone())),
                case => bail!("`error` has no case `{case}`"),
            }
        }
        other => bail!("a function's `error` is no case of `error`: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::Error;
    use wasmtime::component::Val;

    use super::{failed, refused};

    /// Returns the `error` value of `case` with `reason`.
    fn error(case: &str, reason: &str) -> Val {
        Val::Variant(
            case.to_owned(),
            Some(Box::new(Val::String(reason.to_owned()))),
        )
    }

    #[test]
    fn an_error_is_its_case_of_the_wit_error_both_ways() {
        for refusal in [Error::Retry("busy".into()), Error::Reject("refused".into())] {
            let Val::Result(Err(Some(value))) = refused(refusal.clone()) else {
                panic!("a refusal is the `error` of a `result`");
            };
            assert_eq!(failed(Some(&value)).ok(), Some(refusal));
        }
    }

    #[test]
    fn an_error_of_no_case_of_the_wit_error_traps() {
        assert_matches!(failed(Some(&error("later", "soon"))), Err(_));
        assert_matches!(failed(None), Err(_));
    }
}
