//! The bindgen linking of `locket:blobstore` for one importer: the interfaces `types`,
//! `container` and `blobstore`, implemented over the importer's [`Objects`].

use schema::declaration::Mode;
use wasmtime::component::{
    Accessor, FutureReader, HasData, Linker, Resource, ResourceTable, StreamReader,
};

use crate::objects::Objects;
use crate::streams::{self, CHUNK, End, ReadProducer, Received, WriteConsumer};
use crate::{Context, Error};

#[allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    clippy::all,
    reason = "bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wasmtime::component::bindgen!({
        path: ["../locket/wit/component.wit", "../locket/wit/blobstore"],
        world: "locket:blobstore/imports",
        imports: { default: trappable },
        with: {
            "locket:blobstore/container.container": crate::link::Container,
        },
    });
}

use bindings::locket::blobstore::types::{
    ContainerMetadata, IncomingValue, ObjectId, ObjectMetadata, OutgoingValue,
};
use bindings::locket::blobstore::{blobstore, container, types};
pub(crate) use bindings::locket::component::types::Error as Refusal;

/// A container opened by a component, identified by its name.
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Container {
    name: String,
}

/// The return value of a function of `locket:blobstore`: a value, or `locket:component`'s
/// `error`.
type Answer<T> = wasmtime::Result<Result<T, Refusal>>;

/// Converts `answer` to the return value of a function of `locket:blobstore`. An error becomes
/// `retry` if it is transient and `reject` otherwise, with its causes as text.
fn answer<T>(answer: Result<T, Error>) -> Answer<T> {
    Ok(answer.map_err(|error| match schema::Error::from(error) {
        schema::Error::Retry(reason) => Refusal::Retry(reason),
        schema::Error::Reject(reason) => Refusal::Reject(reason),
    }))
}

/// Defines the three interfaces of `locket:blobstore` in `linker`, over the [`View`] that `get`
/// returns for an importer's store.
///
/// # Errors
///
/// Returns wasmtime's error if an interface is already defined.
pub fn add_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> View<'_>,
) -> wasmtime::Result<()> {
    types::add_to_linker::<T, Served>(linker, get)?;
    container::add_to_linker::<T, Served>(linker, get)?;
    blobstore::add_to_linker::<T, Served>(linker, get)
}

/// The bindgen data marker for `locket:blobstore`, whose data is an importer's [`View`].
struct Served;

impl HasData for Served {
    type Data<'a> = View<'a>;
}

/// The parts of an importer's store that a host function of `object` uses: its resources and its
/// [`Context`].
#[derive(Debug)]
pub struct View<'a> {
    table: &'a mut ResourceTable,
    objects: &'a Objects,
}

impl<'a> View<'a> {
    /// Returns a view of an importer's store with the resources `table` and the context
    /// `context`.
    pub fn new(table: &'a mut ResourceTable, context: &'a Context) -> View<'a> {
        View {
            table,
            objects: &context.0,
        }
    }
}

/// Returns the importer's objects and the name of `container`, a resource of the instance.
fn held<T>(
    accessor: &Accessor<T, Served>,
    container: &Resource<Container>,
) -> wasmtime::Result<(Objects, String)> {
    accessor.with(|mut access| {
        let view = access.get();
        let name = view.table.get(container)?.name.clone();
        Ok((view.objects.clone(), name))
    })
}

/// Returns the importer's objects.
fn objects<T>(accessor: &Accessor<T, Served>) -> Objects {
    accessor.with(|mut access| access.get().objects.clone())
}

impl types::Host for View<'_> {}

impl blobstore::Host for View<'_> {}

impl<T> blobstore::HostWithStore<T> for Served {
    async fn create_container(
        accessor: &Accessor<T, Self>,
        name: String,
    ) -> Answer<Resource<Container>> {
        open(accessor, name)
    }

    async fn get_container(
        accessor: &Accessor<T, Self>,
        name: String,
    ) -> Answer<Resource<Container>> {
        open(accessor, name)
    }

    async fn delete_container(accessor: &Accessor<T, Self>, name: String) -> Answer<()> {
        answer(objects(accessor).clear(&name).await)
    }

    async fn container_exists(accessor: &Accessor<T, Self>, name: String) -> Answer<bool> {
        Ok(Ok(objects(accessor).granted(&name, Mode::Read).is_ok()))
    }

    async fn copy_object(accessor: &Accessor<T, Self>, from: ObjectId, to: ObjectId) -> Answer<()> {
        let source = (from.container.as_str(), from.object.as_str());
        answer(
            objects(accessor)
                .copy(source, (&to.container, to.object))
                .await,
        )
    }

    async fn move_object(accessor: &Accessor<T, Self>, from: ObjectId, to: ObjectId) -> Answer<()> {
        let source = (from.container.as_str(), from.object.as_str());
        answer(
            objects(accessor)
                .rename(source, (&to.container, to.object))
                .await,
        )
    }
}

/// Returns the container `name`, if the importer is granted it.
fn open<T>(accessor: &Accessor<T, Served>, name: String) -> Answer<Resource<Container>> {
    accessor.with(|mut access| {
        let view = access.get();
        if let Err(error) = view.objects.granted(&name, Mode::Read) {
            return answer(Err(error));
        }
        Ok(Ok(view.table.push(Container { name })?))
    })
}

impl container::HostContainer for View<'_> {
    fn name(&mut self, this: Resource<Container>) -> Answer<String> {
        Ok(Ok(self.table.get(&this)?.name.clone()))
    }

    fn drop(&mut self, this: Resource<Container>) -> wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

impl container::Host for View<'_> {}

impl<T> container::HostContainerWithStore<T> for Served {
    /// A container is declared by the declaration and has no creation time, so its `created-at`
    /// is 0.
    async fn info(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
    ) -> Answer<ContainerMetadata> {
        let (_, name) = held(accessor, &this)?;
        Ok(Ok(ContainerMetadata {
            name,
            created_at: 0,
        }))
    }

    async fn get_data(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
        object: String,
        start: u64,
        end: u64,
    ) -> Answer<IncomingValue> {
        let (objects, container) = held(accessor, &this)?;
        let reader = match objects.read(&container, &object, start, end).await {
            Ok(reader) => reader,
            Err(error) => return answer(Err(error)),
        };
        let (producer, ended) = ReadProducer::new(reader);
        let value = accessor.with(|mut store| -> wasmtime::Result<IncomingValue> {
            let stream = StreamReader::new(&mut store, producer)?;
            let end = FutureReader::new(&mut store, async move {
                let dropped = || {
                    Err(Refusal::Retry(
                        "the stream was dropped before its end".into(),
                    ))
                };
                Ok::<End, wasmtime::Error>(ended.await.unwrap_or_else(|_| dropped()))
            })?;
            Ok((stream, end))
        })?;
        Ok(Ok(value))
    }

    async fn write_data(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
        object: String,
        (stream, end): OutgoingValue,
    ) -> Answer<()> {
        let (objects, container) = held(accessor, &this)?;
        let (writer, reader) = tokio::io::duplex(CHUNK);
        let (received, ended) = Received::new();
        accessor.with(|mut store| {
            stream.pipe(&mut store, WriteConsumer::new(writer))?;
            end.pipe(&mut store, received)
        })?;
        let (content, failed) = streams::content(reader, ended);
        answer(objects.write(&container, object, content, failed).await)
    }

    async fn list_objects(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
    ) -> Answer<container::StreamObjectNames> {
        let (objects, container) = held(accessor, &this)?;
        let names = match objects.names(&container).await {
            Ok(names) => names,
            Err(error) => return answer(Err(error)),
        };
        let value = accessor.with(|mut store| -> wasmtime::Result<_> {
            let stream = StreamReader::new(&mut store, names)?;
            let ended = async { Ok::<End, wasmtime::Error>(Ok(())) };
            let end = FutureReader::new(&mut store, ended)?;
            Ok((stream, end))
        })?;
        Ok(Ok(value))
    }

    async fn delete_object(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
        object: String,
    ) -> Answer<()> {
        let (objects, container) = held(accessor, &this)?;
        answer(objects.delete(&container, vec![object]).await)
    }

    async fn delete_objects(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
        names: Vec<String>,
    ) -> Answer<()> {
        let (objects, container) = held(accessor, &this)?;
        answer(objects.delete(&container, names).await)
    }

    async fn has_object(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
        object: String,
    ) -> Answer<bool> {
        let (objects, container) = held(accessor, &this)?;
        answer(objects.has(&container, &object).await)
    }

    async fn object_info(
        accessor: &Accessor<T, Self>,
        this: Resource<Container>,
        object: String,
    ) -> Answer<ObjectMetadata> {
        let (objects, container) = held(accessor, &this)?;
        let info = objects.info(&container, &object).await;
        answer(info.map(|(created_at, size)| ObjectMetadata {
            name: object,
            container,
            created_at,
            size,
        }))
    }

    async fn clear(accessor: &Accessor<T, Self>, this: Resource<Container>) -> Answer<()> {
        let (objects, container) = held(accessor, &this)?;
        answer(objects.clear(&container).await)
    }
}
