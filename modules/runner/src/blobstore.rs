//! `wasi:blobstore` over the log's tables and the blob store: container `c` of app `a` is the
//! table of topic `a/blobs/c`, each key an object's name and each value its content's hash, size
//! and time of writing, and the store hosts keep each container's contents under its topic.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use client::Bytes;
use client::identity::{EndpointId, Report};
use client::log::{Prefix, Topic};
use iroh_blobs::Hash;
use wasmtime::component::Resource;
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi_io::IoView;
use wasmtime_wasi_io::streams::{DynInputStream, DynOutputStream};

use self::bindings::wasi::blobstore::{blobstore, container, types};
use crate::keyvalue::Shared;
use crate::state::{Context, State};

/// The bindings of `wasi:blobstore/imports@0.2.0-draft`.
mod bindings {
    wasmtime::component::bindgen!({
        path: "wit/blobstore",
        world: "wasi:blobstore/imports",
        imports: { default: async | trappable },
        with: {
            "wasi:io": wasmtime_wasi_io::bindings::wasi::io,
            "wasi:blobstore/container.container": super::Container,
            "wasi:blobstore/container.stream-object-names": super::Names,
            "wasi:blobstore/types.outgoing-value": super::Outgoing,
            "wasi:blobstore/types.incoming-value": super::Incoming,
        },
    });
}

/// Adds `wasi:blobstore` and the `wasi:io` 0.2 its values are streamed through to `linker`.
pub(crate) fn add_to_linker(
    linker: &mut wasmtime::component::Linker<State>,
) -> wasmtime::Result<()> {
    use wasmtime::component::HasSelf;
    wasmtime_wasi_io::add_to_linker_async(linker)?;
    blobstore::add_to_linker::<_, HasSelf<State>>(linker, |state| state)?;
    container::add_to_linker::<_, HasSelf<State>>(linker, |state| state)?;
    types::add_to_linker::<_, HasSelf<State>>(linker, |state| state)
}

/// A wasmtime call's answer: an app's error, a message, inside the trap.
type Answer<T> = wasmtime::Result<Result<T, String>>;

/// A container of the app: the table of its topic.
#[derive(Clone)]
#[expect(unreachable_pub, reason = "named by the bindings, which re-export it")]
pub struct Container {
    name: String,
    shared: Shared,
}

/// The names of a container's objects, as `list-objects` streams them.
#[expect(unreachable_pub, reason = "named by the bindings, which re-export it")]
pub struct Names(std::vec::IntoIter<String>);

/// An object's bytes as the app writes them, at most its memory's size.
#[expect(unreachable_pub, reason = "named by the bindings, which re-export it")]
pub struct Outgoing(MemoryOutputPipe);

/// An object's bytes, or the range of them the app asked for, as it reads them.
#[expect(unreachable_pub, reason = "named by the bindings, which re-export it")]
pub struct Incoming(Bytes);

/// An object: its content's hash, its size in bytes, and when it was written, in seconds since
/// the Unix epoch; a value of its container's table, the three in order, the numbers big-endian.
#[derive(Debug, Clone, Copy)]
struct Object {
    hash: Hash,
    size: u64,
    created: u64,
}

impl Object {
    /// Returns the object of `content`, written now.
    fn new(content: &[u8]) -> Object {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        Object {
            hash: Hash::new(content),
            size: content.len() as u64,
            created: now.map_or(0, |since| since.as_secs()),
        }
    }

    /// Returns the table's value of the object.
    fn encode(self) -> Bytes {
        let mut value = Vec::with_capacity(48);
        value.extend_from_slice(self.hash.as_bytes());
        value.extend_from_slice(&self.size.to_be_bytes());
        value.extend_from_slice(&self.created.to_be_bytes());
        value.into()
    }

    /// Returns the object `value` encodes, or `None` if it encodes none.
    fn decode(value: &[u8]) -> Option<Object> {
        let (hash, rest) = value.split_first_chunk::<32>()?;
        let (size, created) = rest.split_first_chunk::<8>()?;
        Some(Object {
            hash: Hash::from_bytes(*hash),
            size: u64::from_be_bytes(*size),
            created: u64::from_be_bytes(<[u8; 8]>::try_from(created).ok()?),
        })
    }
}

impl Container {
    /// Returns the object `name`, or the app's error if the container holds none.
    fn object(&self, name: &str) -> Result<Object, String> {
        let value = self.shared.table.get(name);
        value
            .and_then(|value| Object::decode(&value))
            .ok_or_else(|| format!("no object `{name}` in container `{}`", self.name))
    }

    /// Returns each object of the container by its name.
    fn objects(&self) -> impl Iterator<Item = (String, Object)> {
        let table = &self.shared.table;
        let objects = table.keys().into_iter().filter_map(move |name| {
            let object = Object::decode(&table.get(&name)?)?;
            Some((name, object))
        });
        objects.collect::<Vec<_>>().into_iter()
    }
}

/// Returns `error` as an app reads it: its chain on one line.
fn failed(error: &(dyn std::error::Error + 'static)) -> String {
    Report::new(error).to_string()
}

impl Context {
    /// Returns the app's container `name`, its table opened.
    async fn container(&self, name: &str) -> Result<Container, String> {
        let topic = format!("{}/blobs/{name}", self.name);
        let topic: Topic = topic
            .parse()
            .map_err(|_| format!("`{name}` is not a container's name"))?;
        let shared = self.tables.open(topic).await;
        Ok(Container {
            name: name.to_owned(),
            shared: shared.map_err(|error| failed(&error))?,
        })
    }

    /// Sets each object of `changes` in `container`, or removes it where `None`, and has the
    /// store hosts keep exactly the contents the container then names: added contents are kept
    /// before the table names them, and removed ones until it no longer does.
    async fn change(
        &self,
        container: &Container,
        changes: Vec<(String, Option<Object>, Option<Bytes>)>,
    ) -> Result<(), String> {
        let _lock = container.shared.lock.lock().await;
        let client = self.tables.client();
        let mut held = Vec::new();
        for content in changes.iter().filter_map(|(_, _, content)| content.clone()) {
            let added = client.blobs().add_bytes(content).temp_tag().await;
            held.push(added.map_err(|error| failed(&error))?);
        }
        let before: BTreeSet<Hash> = container.objects().map(|(_, object)| object.hash).collect();
        let added = changes
            .iter()
            .filter_map(|(_, object, _)| object.map(|o| o.hash));
        self.keep(container, before.iter().copied().chain(added).collect())
            .await?;
        let table = &container.shared.table;
        for (name, object) in changes.into_iter().map(|(name, object, _)| (name, object)) {
            let written = match object {
                Some(object) => table.set(&name, object.encode()).await,
                None => table.delete(&name).await,
            };
            written.map_err(|error| failed(&error))?;
        }
        let after: BTreeSet<Hash> = container.objects().map(|(_, object)| object.hash).collect();
        if !after.is_superset(&before) {
            self.keep(container, after).await?;
        }
        Ok(())
    }

    /// Has each store host keep exactly `contents` under `container`'s topic.
    async fn keep(&self, container: &Container, contents: BTreeSet<Hash>) -> Result<(), String> {
        let client = self.tables.client();
        let stores: Vec<EndpointId> = {
            let topology = client.topology();
            let topology = topology.borrow();
            let store = topology.roles().store().iter();
            store
                .map(|name| EndpointId::from(topology.hosts()[name]))
                .collect()
        };
        let prefix = Prefix::from(container.shared.table.topic().clone());
        for store in stores {
            let kept = client
                .blobs()
                .tag_at(store, &prefix, contents.iter().copied());
            kept.await.map_err(|error| failed(&error))?;
        }
        Ok(())
    }

    /// Returns `object`'s bytes from `start` to `end`, inclusive, fetched from the store hosts
    /// as the runner's own store lacks them.
    async fn read(&self, object: Object, start: u64, end: u64) -> Result<Bytes, String> {
        let blobs = self.tables.client().blobs();
        let providers = self.tables.client().topology().borrow().providers();
        let held = blobs.hold(object.hash, providers).await;
        let _held = held.map_err(|error| failed(&error))?;
        let bytes = blobs.get_bytes(object.hash).await;
        let bytes = bytes.map_err(|error| failed(&error))?;
        let end = usize::try_from(end.saturating_add(1)).unwrap_or(usize::MAX);
        let end = end.min(bytes.len());
        let start = usize::try_from(start).unwrap_or(usize::MAX).min(end);
        Ok(bytes.slice(start..end))
    }
}

impl State {
    /// Returns what every instance of the app shares, the [`Context`] the containers are of.
    fn shared(&self) -> Arc<Context> {
        Arc::clone(&self.context)
    }

    /// Returns the container `resource` names.
    fn opened(&self, resource: &Resource<Container>) -> wasmtime::Result<&Container> {
        Ok(self.table.get(resource)?)
    }
}

impl IoView for State {
    fn table(&mut self) -> &mut wasmtime::component::ResourceTable {
        &mut self.table
    }
}

impl blobstore::Host for State {
    async fn create_container(&mut self, name: String) -> Answer<Resource<Container>> {
        let container = match self.shared().container(&name).await {
            Ok(container) if container.objects().next().is_some() => {
                return Ok(Err(format!("container `{name}` exists")));
            }
            Ok(container) => container,
            Err(error) => return Ok(Err(error)),
        };
        Ok(Ok(self.table.push(container)?))
    }

    async fn get_container(&mut self, name: String) -> Answer<Resource<Container>> {
        match self.shared().container(&name).await {
            Ok(container) => Ok(Ok(self.table.push(container)?)),
            Err(error) => Ok(Err(error)),
        }
    }

    async fn delete_container(&mut self, name: String) -> Answer<()> {
        let container = match self.shared().container(&name).await {
            Ok(container) => container,
            Err(error) => return Ok(Err(error)),
        };
        let changes = container.objects().map(|(name, _)| (name, None, None));
        Ok(self.shared().change(&container, changes.collect()).await)
    }

    async fn container_exists(&mut self, name: String) -> Answer<bool> {
        let container = self.shared().container(&name).await;
        Ok(container.map(|container| container.objects().next().is_some()))
    }

    async fn copy_object(&mut self, source: types::ObjectId, to: types::ObjectId) -> Answer<()> {
        let context = self.shared();
        let copied = async {
            let object = context.container(&source.container).await?;
            let object = object.object(&source.object)?;
            let container = context.container(&to.container).await?;
            let copy = Object {
                created: Object::new(&[]).created,
                ..object
            };
            context
                .change(&container, vec![(to.object, Some(copy), None)])
                .await
        };
        Ok(copied.await)
    }

    async fn move_object(&mut self, source: types::ObjectId, to: types::ObjectId) -> Answer<()> {
        if let Err(error) = self.copy_object(source.clone(), to).await? {
            return Ok(Err(error));
        }
        let context = self.shared();
        let moved = async {
            let container = context.container(&source.container).await?;
            context
                .change(&container, vec![(source.object, None, None)])
                .await
        };
        Ok(moved.await)
    }
}

impl container::Host for State {}

impl container::HostContainer for State {
    async fn name(&mut self, container: Resource<Container>) -> Answer<String> {
        Ok(Ok(self.opened(&container)?.name.clone()))
    }

    async fn info(&mut self, container: Resource<Container>) -> Answer<types::ContainerMetadata> {
        let container = self.opened(&container)?;
        let created = container.objects().map(|(_, object)| object.created).min();
        Ok(Ok(types::ContainerMetadata {
            name: container.name.clone(),
            created_at: created.unwrap_or(0),
        }))
    }

    async fn get_data(
        &mut self,
        container: Resource<Container>,
        name: String,
        start: u64,
        end: u64,
    ) -> Answer<Resource<Incoming>> {
        let object = match self.opened(&container)?.object(&name) {
            Ok(object) => object,
            Err(error) => return Ok(Err(error)),
        };
        match self.shared().read(object, start, end).await {
            Ok(bytes) => Ok(Ok(self.table.push(Incoming(bytes))?)),
            Err(error) => Ok(Err(error)),
        }
    }

    async fn write_data(
        &mut self,
        container: Resource<Container>,
        name: String,
        data: Resource<Outgoing>,
    ) -> Answer<()> {
        let content = self.table.get(&data)?.0.contents();
        let container = self.opened(&container)?.clone();
        let object = Object::new(&content);
        let change = vec![(name, Some(object), Some(content))];
        Ok(self.shared().change(&container, change).await)
    }

    async fn list_objects(&mut self, container: Resource<Container>) -> Answer<Resource<Names>> {
        let container = self.opened(&container)?;
        let names: Vec<String> = container.objects().map(|(name, _)| name).collect();
        Ok(Ok(self.table.push(Names(names.into_iter()))?))
    }

    async fn delete_object(&mut self, container: Resource<Container>, name: String) -> Answer<()> {
        self.delete_objects(container, vec![name]).await
    }

    async fn delete_objects(
        &mut self,
        container: Resource<Container>,
        names: Vec<String>,
    ) -> Answer<()> {
        let container = self.opened(&container)?.clone();
        let changes = names.into_iter().map(|name| (name, None, None));
        Ok(self.shared().change(&container, changes.collect()).await)
    }

    async fn has_object(&mut self, container: Resource<Container>, name: String) -> Answer<bool> {
        Ok(Ok(self.opened(&container)?.object(&name).is_ok()))
    }

    async fn object_info(
        &mut self,
        container: Resource<Container>,
        name: String,
    ) -> Answer<types::ObjectMetadata> {
        let container = self.opened(&container)?;
        Ok(container.object(&name).map(|object| types::ObjectMetadata {
            name,
            container: container.name.clone(),
            created_at: object.created,
            size: object.size,
        }))
    }

    async fn clear(&mut self, container: Resource<Container>) -> Answer<()> {
        let names = self.opened(&container)?.objects().map(|(name, _)| name);
        let names = names.collect();
        self.delete_objects(container, names).await
    }

    async fn drop(&mut self, container: Resource<Container>) -> wasmtime::Result<()> {
        self.table.delete(container)?;
        Ok(())
    }
}

impl container::HostStreamObjectNames for State {
    async fn read_stream_object_names(
        &mut self,
        names: Resource<Names>,
        length: u64,
    ) -> Answer<(Vec<String>, bool)> {
        let names = &mut self.table.get_mut(&names)?.0;
        let read = names.take(usize::try_from(length).unwrap_or(usize::MAX));
        let read = read.collect();
        Ok(Ok((read, names.len() == 0)))
    }

    async fn skip_stream_object_names(
        &mut self,
        names: Resource<Names>,
        count: u64,
    ) -> Answer<(u64, bool)> {
        let names = &mut self.table.get_mut(&names)?.0;
        let skipped = names.take(usize::try_from(count).unwrap_or(usize::MAX));
        let skipped = skipped.count() as u64;
        Ok(Ok((skipped, names.len() == 0)))
    }

    async fn drop(&mut self, names: Resource<Names>) -> wasmtime::Result<()> {
        self.table.delete(names)?;
        Ok(())
    }
}

impl types::Host for State {}

impl types::HostOutgoingValue for State {
    async fn new_outgoing_value(&mut self) -> wasmtime::Result<Resource<Outgoing>> {
        let pipe = MemoryOutputPipe::new(self.context.app.memory);
        Ok(self.table.push(Outgoing(pipe))?)
    }

    async fn outgoing_value_write_body(
        &mut self,
        value: Resource<Outgoing>,
    ) -> wasmtime::Result<Result<Resource<DynOutputStream>, ()>> {
        let pipe = self.table.get(&value)?.0.clone();
        let stream: DynOutputStream = Box::new(pipe);
        Ok(Ok(self.table.push(stream)?))
    }

    async fn finish(&mut self, value: Resource<Outgoing>) -> Answer<()> {
        self.table.delete(value)?;
        Ok(Ok(()))
    }

    async fn drop(&mut self, value: Resource<Outgoing>) -> wasmtime::Result<()> {
        self.table.delete(value)?;
        Ok(())
    }
}

impl types::HostIncomingValue for State {
    async fn incoming_value_consume_sync(&mut self, value: Resource<Incoming>) -> Answer<Vec<u8>> {
        Ok(Ok(self.table.delete(value)?.0.into()))
    }

    async fn incoming_value_consume_async(
        &mut self,
        value: Resource<Incoming>,
    ) -> Answer<Resource<DynInputStream>> {
        let bytes = self.table.delete(value)?.0;
        let stream: DynInputStream = Box::new(MemoryInputPipe::new(bytes));
        Ok(Ok(self.table.push(stream)?))
    }

    async fn size(&mut self, value: Resource<Incoming>) -> wasmtime::Result<u64> {
        Ok(self.table.get(&value)?.0.len() as u64)
    }

    async fn drop(&mut self, value: Resource<Incoming>) -> wasmtime::Result<()> {
        self.table.delete(value)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use client::Client;
    use client::control::{Grant, Prefix};
    use client::test_utils::Locket;

    use super::blobstore::Host as _;
    use super::container::HostContainer as _;
    use super::types::{HostIncomingValue as _, HostOutgoingValue as _};
    use super::*;
    use crate::config::Config;
    use crate::engine::Engine;
    use crate::keyvalue::Tables;

    /// Returns a borrow of `resource`, as a call lends it.
    fn borrow<T: 'static>(resource: &Resource<T>) -> Resource<T> {
        Resource::new_borrow(resource.rep())
    }

    // An object an app writes is an entry of its container's table, kept by the store host, from
    // which another principal fetches it; deleting it removes the entry.
    #[tokio::test]
    async fn an_object_is_an_entry_kept_by_the_store_host() {
        let locket = Locket::new().await;
        let grant = Grant {
            append: vec![Prefix::from_static("site")],
            read: Vec::new(),
            serves: Vec::new(),
        };
        let (unit, credential) = locket.unit("runner", grant);
        let (reader, reader_credential) = locket.unit("reader", Grant::default());
        locket.declare([unit, reader]).await;
        let connect = |credential| {
            let builder = Client::builder(credential).loopback(locket.network());
            builder.connect()
        };
        let client = connect(credential).await.expect("the runner's client");
        let reader = connect(reader_credential)
            .await
            .expect("the reader's client");
        let config: Config = "[apps.site]\ncomponent = \"/c.wasm\"\n"
            .parse()
            .expect("a configuration");
        let (name, app) = config.apps.into_iter().next().expect("an app");
        let context = Context {
            name,
            app,
            config: Default::default(),
            tables: Tables::new(client.clone()),
        };
        let engine = Engine::new().expect("the engine");
        let mut store = State::store(&engine.engine, Arc::new(context), None);
        let state = store.data_mut();

        let value = state.new_outgoing_value().await.expect("a value");
        let body = state.outgoing_value_write_body(borrow(&value)).await;
        let body = body.expect("a call").expect("the body");
        let written = state.table.get_mut(&body).expect("the stream");
        written
            .write(Bytes::from_static(b"a photo"))
            .expect("written");
        let photos = state.create_container("photos".into()).await;
        let photos = photos.expect("a call").expect("the container");
        let written = state
            .write_data(borrow(&photos), "one".into(), borrow(&value))
            .await;
        written.expect("a call").expect("the object written");

        let read = state.get_data(borrow(&photos), "one".into(), 2, 4).await;
        let read = read.expect("a call").expect("the object");
        let read = state.incoming_value_consume_sync(read).await;
        assert_eq!(read.expect("a call").expect("its bytes"), b"pho");

        let topic = "site/blobs/photos".parse().expect("a topic");
        let table = client
            .log()
            .table(topic)
            .await
            .expect("the container's table");
        let object = Object::decode(&table.get("one").expect("the entry")).expect("an object");
        let providers = reader.topology().borrow().providers();
        let fetched = reader.blobs().fetch(object.hash, providers).await;
        fetched.expect("the object fetched from the store host");
        let bytes = reader
            .blobs()
            .get_bytes(object.hash)
            .await
            .expect("its bytes");
        assert_eq!(bytes.as_ref(), b"a photo");

        let deleted = state.delete_object(borrow(&photos), "one".into()).await;
        deleted.expect("a call").expect("the object deleted");
        let exists = state.container_exists("photos".into()).await;
        assert!(!exists.expect("a call").expect("an answer"));
    }
}
