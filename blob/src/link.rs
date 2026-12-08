//! `locket:blobstore` in an importer's linker: `types`, `container` and `blobstore` as host
//! functions over the importer's [`Objects`].

use std::sync::Arc;

use kernel::State;
use locket::declaration::Mode;
use locket::interface::{BLOBSTORE, BLOBSTORE_CONTAINER, BLOBSTORE_TYPES};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, ComponentType, FutureReader, Lift, Linker, Lower, Resource, ResourceType,
    StreamReader,
};

use crate::objects::Objects;
use crate::streams::{self, CHUNK, End, ReadProducer, Received, WriteConsumer};

/// A container a component holds: its name.
pub(crate) struct Container {
    name: String,
}

/// An object's value as it is read or written: its bytes, and the future of how they end.
type Value = (StreamReader<u8>, FutureReader<End>);

/// The names of a container's objects, and the future of how they end.
type Names = (StreamReader<String>, FutureReader<End>);

/// `types.container-metadata`: a container is stated by the declaration and has no time of
/// creation, so its `created-at` is 0.
#[derive(ComponentType, Lower)]
#[component(record)]
struct ContainerMetadata {
    name: String,
    #[component(name = "created-at")]
    created_at: u64,
}

/// `types.object-metadata`.
#[derive(ComponentType, Lower)]
#[component(record)]
struct ObjectMetadata {
    name: String,
    container: String,
    #[component(name = "created-at")]
    created_at: u64,
    size: u64,
}

/// `types.object-id`.
#[derive(ComponentType, Lift)]
#[component(record)]
struct ObjectId {
    container: String,
    object: String,
}

/// What a function of `locket:blobstore` answers: a value, or the package's `error`.
type Answer<T> = wasmtime::Result<(Result<T, String>,)>;

/// Returns `answer` as a function of `locket:blobstore` answers it.
fn answer<T>(answer: Result<T, String>) -> Answer<T> {
    Ok((answer,))
}

/// Defines `locket:blobstore`'s three interfaces in `linker`, over `objects`.
///
/// # Errors
///
/// Returns wasmtime's error where an interface is defined already.
pub(crate) fn define(linker: &mut Linker<State>, objects: &Arc<Objects>) -> wasmtime::Result<()> {
    linker.instance(BLOBSTORE_TYPES)?;
    container(linker, objects)?;
    blobstore(linker, objects)
}

/// Returns the name of `container`, which the instance holds.
fn name(accessor: &Accessor<State>, container: &Resource<Container>) -> wasmtime::Result<String> {
    accessor.with(|mut access| -> wasmtime::Result<String> {
        Ok(access.get().table().get(container)?.name.clone())
    })
}

/// Defines `blobstore`: containers by name, and objects copied and moved between them.
fn blobstore(linker: &mut Linker<State>, objects: &Arc<Objects>) -> wasmtime::Result<()> {
    let mut instance = linker.instance(BLOBSTORE)?;
    for function in ["create-container", "get-container"] {
        let objects = objects.clone();
        instance.func_wrap_concurrent(
            function,
            move |accessor: &Accessor<State>, (name,): (String,)| {
                let granted = objects.granted(&name, Mode::Read).map(drop);
                Box::pin(async move {
                    if let Err(error) = granted {
                        return answer(Err(error));
                    }
                    let container = Container { name };
                    let held = accessor.with(|mut access| access.get().table().push(container))?;
                    answer(Ok(held))
                })
            },
        )?;
    }
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "container-exists",
        move |_: &Accessor<State>, (name,): (String,)| {
            let granted = held.granted(&name, Mode::Read).is_ok();
            Box::pin(async move { answer(Ok(granted)) })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "delete-container",
        move |_: &Accessor<State>, (name,): (String,)| {
            let objects = held.clone();
            Box::pin(async move { answer(objects.clear(&name).await) })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "copy-object",
        move |_: &Accessor<State>, (from, to): (ObjectId, ObjectId)| {
            let objects = held.clone();
            Box::pin(async move {
                let source = (from.container.as_str(), from.object.as_str());
                answer(objects.copy(source, (&to.container, to.object)).await)
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "move-object",
        move |_: &Accessor<State>, (from, to): (ObjectId, ObjectId)| {
            let objects = held.clone();
            Box::pin(async move {
                let source = (from.container.as_str(), from.object.as_str());
                answer(objects.rename(source, (&to.container, to.object)).await)
            })
        },
    )
}

/// Defines `container`: the resource, and its methods.
fn container(linker: &mut Linker<State>, objects: &Arc<Objects>) -> wasmtime::Result<()> {
    let mut instance = linker.instance(BLOBSTORE_CONTAINER)?;
    instance.resource(
        "container",
        ResourceType::host::<Container>(),
        |mut store: StoreContextMut<'_, State>, held: u32| {
            let held = Resource::<Container>::new_own(held);
            store.data_mut().table().delete(held)?;
            Ok(())
        },
    )?;
    instance.func_wrap(
        "[method]container.name",
        |mut store: StoreContextMut<'_, State>, (this,): (Resource<Container>,)| {
            let name = store.data_mut().table().get(&this)?.name.clone();
            answer(Ok(name))
        },
    )?;
    instance.func_wrap_concurrent(
        "[method]container.info",
        move |accessor: &Accessor<State>, (this,): (Resource<Container>,)| {
            Box::pin(async move {
                let name = name(accessor, &this)?;
                answer(Ok(ContainerMetadata {
                    name,
                    created_at: 0,
                }))
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.get-data",
        move |accessor: &Accessor<State>,
              (this, object, start, end): (Resource<Container>, String, u64, u64)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                let reader = match objects.read(&container, &object, start, end).await {
                    Ok(reader) => reader,
                    Err(error) => return answer(Err(error)),
                };
                let (producer, ended) = ReadProducer::new(reader);
                let value = accessor.with(|mut store| -> wasmtime::Result<Value> {
                    let stream = StreamReader::new(&mut store, producer)?;
                    let end = FutureReader::new(&mut store, async move {
                        let dropped = || Err("the stream was dropped before its end".to_owned());
                        Ok::<End, wasmtime::Error>(ended.await.unwrap_or_else(|_| dropped()))
                    })?;
                    Ok((stream, end))
                })?;
                answer(Ok(value))
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.write-data",
        move |accessor: &Accessor<State>,
              (this, object, (stream, end)): (Resource<Container>, String, Value)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                let (writer, reader) = tokio::io::duplex(CHUNK);
                let (received, ended) = Received::new();
                accessor.with(|mut store| {
                    stream.pipe(&mut store, WriteConsumer::new(writer))?;
                    end.pipe(&mut store, received)
                })?;
                let (content, failed) = streams::content(reader, ended);
                answer(objects.write(&container, object, content, failed).await)
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.list-objects",
        move |accessor: &Accessor<State>, (this,): (Resource<Container>,)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                let names = match objects.names(&container).await {
                    Ok(names) => names,
                    Err(error) => return answer(Err(error)),
                };
                let value = accessor.with(|mut store| -> wasmtime::Result<Names> {
                    let stream = StreamReader::new(&mut store, names)?;
                    let ended = async { Ok::<End, wasmtime::Error>(Ok(())) };
                    let end = FutureReader::new(&mut store, ended)?;
                    Ok((stream, end))
                })?;
                answer(Ok(value))
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.delete-object",
        move |accessor: &Accessor<State>, (this, object): (Resource<Container>, String)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                answer(objects.delete(&container, vec![object]).await)
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.delete-objects",
        move |accessor: &Accessor<State>, (this, names): (Resource<Container>, Vec<String>)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                answer(objects.delete(&container, names).await)
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.has-object",
        move |accessor: &Accessor<State>, (this, object): (Resource<Container>, String)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                answer(objects.has(&container, &object).await)
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.object-info",
        move |accessor: &Accessor<State>, (this, object): (Resource<Container>, String)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                let info = objects.info(&container, &object).await;
                answer(info.map(|(created_at, size)| ObjectMetadata {
                    name: object,
                    container,
                    created_at,
                    size,
                }))
            })
        },
    )?;
    let held = objects.clone();
    instance.func_wrap_concurrent(
        "[method]container.clear",
        move |accessor: &Accessor<State>, (this,): (Resource<Container>,)| {
            let objects = held.clone();
            Box::pin(async move {
                let container = name(accessor, &this)?;
                answer(objects.clear(&container).await)
            })
        },
    )
}
