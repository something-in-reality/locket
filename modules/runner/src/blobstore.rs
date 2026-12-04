//! `wasi:blobstore` over the log's tables and the blob store: container `c` of app `a` is the
//! table of topic `a/blobs/c`, each key an object's name and each value its content
//! ([`blob::Content`]), which the store hosts keep while the entry names it.
//!
//! - A container exists while it holds an object; `create-container` refuses one that does.
//! - A write adds the content to the runner's blob store and has each store host keep it before
//!   the entry names it; a removed object's content is kept until its entry is gone. Each returns
//!   once the log holds the entry.
//! - A value an app writes is at most its memory's size. `get-data`'s range is inclusive.
//! - An object's size is its blob's; its time of writing is not kept, and reads as 0.

use std::sync::Arc;

use client::Bytes;
use client::blob::Content;
use client::identity::{Format as _, Report};
use client::log::Topic;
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

impl Container {
    /// Returns the content of object `name`, or the app's error if the container holds none.
    fn object(&self, name: &str) -> Result<Content, String> {
        let value = self.shared.table.get(name);
        value
            .and_then(|value| Content::decode(&value).ok())
            .ok_or_else(|| format!("no object `{name}` in container `{}`", self.name))
    }

    /// Returns each object of the container by its name, with its content.
    fn objects(&self) -> impl Iterator<Item = (String, Content)> {
        let table = &self.shared.table;
        let objects = table.keys().into_iter().filter_map(move |name| {
            let content = Content::decode(&table.get(&name)?).ok()?;
            Some((name, content))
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

    /// Sets each object of `changes` in `container` to its content, added from its bytes where
    /// they are given, or removes it where `None`. The store hosts keep what the entries name
    /// and fetch it from the runner, which holds what it added for [`client::blob::UNNAMED`].
    async fn change(
        &self,
        container: &Container,
        changes: Vec<(String, Option<Content>, Option<Bytes>)>,
    ) -> Result<(), String> {
        let _lock = container.shared.lock.lock().await;
        let blobs = self.tables.client().blobs();
        let mut added = Vec::new();
        for bytes in changes.iter().filter_map(|(_, _, bytes)| bytes.clone()) {
            let held = blobs.add_bytes(bytes).temp_tag().await;
            added.push(held.map_err(|error| failed(&error))?);
        }
        let table = &container.shared.table;
        for (name, content, _) in changes {
            let written = match content {
                Some(content) => table.set(&name, content.encode().into()).await,
                None => table.delete(&name).await,
            };
            written.map_err(|error| failed(&error))?;
        }
        for held in added {
            blobs.keep_unnamed(held);
        }
        Ok(())
    }

    /// Returns `object`'s bytes from `start` to `end`, inclusive, fetched from the store hosts
    /// as the runner's own store lacks them.
    async fn read(&self, object: Content, start: u64, end: u64) -> Result<Bytes, String> {
        let blobs = self.tables.client().blobs();
        let providers = self.tables.client().topology().borrow().providers();
        let held = blobs.hold(object, providers).await;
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
            context
                .change(&container, vec![(to.object, Some(object), None)])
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
        Ok(Ok(types::ContainerMetadata {
            name: container.name.clone(),
            created_at: 0,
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
        let object = Content::from(iroh_blobs::Hash::new(&content));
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
        let container = self.opened(&container)?.clone();
        let object = match container.object(&name) {
            Ok(object) => object,
            Err(error) => return Ok(Err(error)),
        };
        let size = self.shared().read(object, 0, u64::MAX).await;
        Ok(size.map(|bytes| types::ObjectMetadata {
            name,
            container: container.name,
            created_at: 0,
            size: bytes.len() as u64,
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
        let object = Content::decode(&table.get("one").expect("the entry")).expect("an object");
        let held = client.blobs().await_completion(object, locket.host().id());
        let held = tokio::time::timeout(std::time::Duration::from_secs(30), held).await;
        held.expect("held in time")
            .expect("the store host holds the object");
        let providers = reader.topology().borrow().providers();
        let fetched = reader.blobs().fetch(object, providers).await;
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
