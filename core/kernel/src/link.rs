//! Linking: each function of an interface a component imports is defined, using only the
//! component's type, as a host function that sends the request to the component that
//! answers the import ([`Imported`]). On the export side, the named function is called in the
//! exporter's store.
//!
//! A request is sent as a [`Message`]: its values encoded as postcard ([`codec`]), and a `BoxStream`
//! for each stream among them ([`pipe::Kind`](crate::pipe::Kind)). A function of a linked interface
//! returns `result<_, error>`, where `error` is the type from `locket:kernel/types`. Its `ok` value is
//! returned as the response message, and its `error`, or the [`Error`] of a request the target does not
//! answer, is returned as the request's error.
//!
//! A component is loaded only if every function it imports or exports for other components is one that
//! a request can call ([`functions`]).

use std::sync::Arc;

use schema::{Error, Interface};
use wasmtime::component::types::{ComponentFunc, ComponentItem, ResultType, Type};
use wasmtime::component::{Accessor, Func, Linker, Val};
use wasmtime::{Engine, bail, format_err};

use crate::inner::Imported;
use crate::{Message, codec};

/// Defines in `linker` each function of `interface`, an import whose type is `item`, as a host
/// function that sends its request to `target`.
///
/// # Errors
///
/// Returns the errors of [`functions`], and an error if `linker` already defines the interface.
pub(crate) fn link<T: Send + 'static>(
    linker: &mut Linker<T>,
    interface: &Interface,
    item: ComponentItem,
    target: Imported,
) -> wasmtime::Result<()> {
    let functions = functions(interface, item, linker.engine())?;
    let mut instance = linker.instance(interface)?;
    let target = Arc::new(target);
    for name in functions {
        let function: Arc<str> = name.as_str().into();
        let target = target.clone();
        instance.func_new_concurrent(&name, move |accessor, ty, params, results| {
            let (function, target) = (function.clone(), target.clone());
            Box::pin(
                async move { request(accessor, &target, &function, &ty, params, results).await },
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

/// Returns the names of the functions of `interface`, whose type is `item`, each of which a request can
/// call.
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
                codec::carried(func.params().map(|(_, ty)| ty)).map_err(refused)?;
                codec::carried(func.results()).map_err(refused)?;
                answer(&func).map_err(refused)?;
                functions.push(name.to_owned());
            }
            ComponentItem::Type(ty) => {
                codec::carried([ty]).map_err(refused)?;
            }
            ComponentItem::Resource(_) => {
                return Err(refused(format_err!("a resource is not carried")));
            }
            _ => bail!("`{interface}` exports `{name}`, which is no function or type"),
        }
    }
    Ok(functions)
}

/// Returns the `result<_, error>` that `func` returns.
///
/// # Errors
///
/// Returns an error if it returns anything else.
fn answer(func: &ComponentFunc) -> wasmtime::Result<ResultType> {
    let results: Vec<Type> = func.results().collect();
    match results.as_slice() {
        [Type::Result(answer)] if answer.err().as_ref().is_some_and(codec::is_error) => {
            Ok(answer.clone())
        }
        _ => bail!("a function returns `result<_, variant {{ retry(string), reject(string) }}>`"),
    }
}

/// Sends the request built from `params`, to `function`, to `target`, and writes the response, or
/// the error returned instead, to `results`.
///
/// # Errors
///
/// Returns an error, which traps the importer, if a value does not match its type.
async fn request<T: Send + 'static>(
    accessor: &Accessor<T>,
    target: &Imported,
    function: &str,
    ty: &ComponentFunc,
    params: &[Val],
    results: &mut [Val],
) -> wasmtime::Result<()> {
    let answer = answer(ty)?;
    let types: Vec<Type> = ty.params().map(|(_, ty)| ty).collect();
    let request = accessor.with(|store| codec::encode(store, params, &types))?;
    let response = target.call(function, request).await;
    let answered = accessor.with(|mut store| {
        let ok = response.and_then(|response| {
            let ok = codec::decode(&mut store, response, answer.ok().as_slice());
            ok.map_err(|error| Error::Reject(format!("failed to decode response: {error}")))
        });
        match ok {
            Ok(ok) => Ok(Ok(ok)),
            Err(error) => {
                let error = Message::from(schema::encode(&error));
                codec::decode(&mut store, error, answer.err().as_slice()).map(Err)
            }
        }
    })?;
    let payload = |values: Vec<Val>| values.into_iter().next().map(Box::new);
    results[0] = Val::Result(answered.map(payload).map_err(payload));
    Ok(())
}

/// Calls `func`, an export of the store of `accessor`, with the values of `request`, and returns
/// the `ok` value of its `result<_, error>` as a message, or its `error`.
///
/// # Errors
///
/// Returns the trap if the call traps. If the request's values do not decode, the response is
/// [`Error::Reject`].
pub(crate) async fn serve<T: Send + 'static>(
    accessor: &Accessor<T>,
    func: Func,
    request: Message,
) -> wasmtime::Result<Result<Message, Error>> {
    let ty = accessor.with(|store| func.ty(&store));
    let answer = answer(&ty)?;
    let types: Vec<Type> = ty.params().map(|(_, ty)| ty).collect();
    let params = match accessor.with(|store| codec::decode(store, request, &types)) {
        Ok(params) => params,
        Err(error) => {
            let error = Error::Reject(format!("failed to decode request: {error}"));
            return Ok(Err(error));
        }
    };
    let mut results = [Val::Bool(false)];
    func.call_concurrent(accessor, &params, &mut results)
        .await?;
    let [Val::Result(answered)] = results else {
        bail!("a function's `result` is no result");
    };
    accessor.with(|store| match answered {
        Ok(ok) => {
            let ok = ok.map(|ok| *ok);
            codec::encode(store, ok.as_slice(), answer.ok().as_slice()).map(Ok)
        }
        Err(error) => {
            let error = error.map(|error| *error);
            let error = codec::encode(store, error.as_slice(), answer.err().as_slice())?;
            Ok(Err(schema::decode(&error.value)?))
        }
    })
}

#[cfg(test)]
mod tests {
    use wasmtime::component::Component;

    use super::*;
    use crate::engine::engine;

    /// Returns the functions of an interface of `exports`, which may name `$error`, or why it is refused.
    fn linked(exports: &str) -> Result<Vec<String>, String> {
        let text = format!(
            r#"(component (import "test:a/b" (instance
                (type $error' (variant (case "retry" string) (case "reject" string)))
                (export "error" (type $error (eq $error')))
                {exports})))"#
        );
        let component = Component::new(engine(), text).expect("the component compiles");
        let ty = component.component_type();
        let (name, import) = ty.imports(engine()).next().expect("an import");
        functions(name, import.ty, engine()).map_err(|error| error.to_string())
    }

    #[test]
    fn a_request_can_call_a_function_of_carried_values_that_returns_a_result_with_an_error() {
        let exports = r#"
            (export "none" (func (result (result (error $error)))))
            (export "ended" (func
              (param "contents" (tuple (stream u8) (future (result (error $error)))))
              (result (result u8 (error $error)))))
        "#;
        let named = ["none", "ended"].map(str::to_owned);
        assert_eq!(linked(exports), Ok(named.to_vec()));
    }

    #[test]
    fn an_interface_with_a_function_that_no_request_can_call_is_refused() {
        let returns = "a function returns `result<_, variant { retry(string), reject(string) }>`";
        let takes = |ty: &str| {
            format!(r#"(export "f" (func (param "x" {ty}) (result (result (error $error)))))"#)
        };
        let gives = |ty: &str| format!(r#"(export "f" (func {ty}))"#);
        let resource = r#"(export "r" (type (sub resource)))"#;
        let table = [
            (gives(""), returns),
            (gives("(result u8)"), returns),
            (gives("(result (result u8))"), returns),
            (gives("(result (result (error string)))"), returns),
            (
                gives("(result (result (list (stream u32)) (error $error)))"),
                "a stream of other than `u8` is not carried",
            ),
            (
                takes("(stream u32)"),
                "a stream of other than `u8` is not carried",
            ),
            (
                takes("(future u8)"),
                "a future other than the end of a stream or a program is not carried",
            ),
            (
                takes("(list (tuple (stream u8) (future (result (error $error)))))"),
                "a list of elements encoded in no bytes is not carried",
            ),
            (resource.to_owned(), "a resource is not carried"),
        ];
        for (exports, reason) in table {
            let refused = linked(&exports).expect_err(&exports);
            assert!(refused.ends_with(reason), "{exports}: {refused}");
        }
    }
}
