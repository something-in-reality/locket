//! Linking: each function of an interface that a component imports is a host function that sends
//! the request to the component that answers the import, by the importer's types alone. It returns
//! `result<_, error>`, whose `ok` is the response and whose `error` is the request's.

use std::sync::Arc;

use schema::{Error, Interface};
use wasmtime::component::types::{ComponentFunc, ComponentItem, ResultType, Type};
use wasmtime::component::{Accessor, Func, Linker, Val};
use wasmtime::{Engine, bail, format_err};

use crate::inner::Imported;
use crate::{Message, codec};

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

/// Returns whether `item` is an interface of types alone, which gives access to nothing and is
/// linked as an empty instance.
pub(crate) fn types_only(item: &ComponentItem, engine: &Engine) -> bool {
    match item {
        ComponentItem::ComponentInstance(instance) => instance
            .exports(engine)
            .all(|(_, export)| matches!(export.ty, ComponentItem::Type(_))),
        _ => false,
    }
}

/// Returns the names of the functions of `interface`, or an error if a request cannot call one of
/// them: it has a resource or a value that is not carried, or does not return `result<_, error>`.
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

fn answer(func: &ComponentFunc) -> wasmtime::Result<ResultType> {
    let results: Vec<Type> = func.results().collect();
    match results.as_slice() {
        [Type::Result(answer)] if answer.err().as_ref().is_some_and(codec::is_error) => {
            Ok(answer.clone())
        }
        _ => bail!("a function returns `result<_, variant {{ retry(string), reject(string) }}>`"),
    }
}

/// Sends the request to `target`, and writes the answer to `results`. An error traps the importer.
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

/// Calls `func`, an export, with the values of `request`. An error is the trap of the call.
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
    fn an_interface_with_a_function_that_no_request_can_call_is_refused() {
        let returns = "a function returns `result<_, variant { retry(string), reject(string) }>`";
        let takes = |ty: &str| {
            format!(r#"(export "f" (func (param "x" {ty}) (result (result (error $error)))))"#)
        };
        let gives = |ty: &str| format!(r#"(export "f" (func {ty}))"#);
        let other = "a stream other than `contents` or a program's output is not carried";
        let streams = "more than one stream one way is not carried";
        let contents = "(tuple (stream u8) (future (result (error $error))))";
        let resource = r#"(export "r" (type (sub resource)))"#;
        let table = [
            (gives(""), returns),
            (gives("(result u8)"), returns),
            (gives("(result (result u8))"), returns),
            (gives("(result (result (error string)))"), returns),
            (
                gives("(result (result (list (stream u32)) (error $error)))"),
                other,
            ),
            (takes("(stream u32)"), other),
            (takes("(stream u8)"), other),
            (
                takes("(future u8)"),
                "a future other than the end of a stream is not carried",
            ),
            (
                takes(&format!("(tuple {contents} (option {contents}))")),
                streams,
            ),
            (takes(&format!("(list (tuple u8 {contents}))")), streams),
            (
                takes(&format!("(list {contents})")),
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
