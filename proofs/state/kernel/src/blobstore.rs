//! `locket:blobstore` over files in a directory: a container is a map of object names to files,
//! each written whole before it is named, and read through a handle opened when the read begins.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use tokio::io::{AsyncSeekExt as _, AsyncWriteExt as _};
use wasmtime::component::{Accessor, FutureReader, Resource, StreamReader};

use crate::bindings::locket::blobstore::{blobstore, container, types};
use crate::streams::{End, ReadProducer, Received, WriteConsumer};
use crate::{Kernel, State};

/// The bytes the pipe from a guest's stream into a file holds at most.
const PIPE: usize = 64 * 1024;

/// A blobstore in a directory, shared by every clone.
#[derive(Clone)]
pub struct Blobstore(Arc<Shared>);

struct Shared {
    directory: PathBuf,
    containers: Mutex<BTreeMap<String, Contents>>,
    /// Names the files of writes.
    written: AtomicU64,
}

/// A container's objects, and when it was created.
struct Contents {
    created_at: u64,
    objects: BTreeMap<String, Object>,
}

/// An object: its file, its size, and when it was created.
#[derive(Clone)]
struct Object {
    path: PathBuf,
    size: u64,
    created_at: u64,
}

/// A container: its name.
pub struct Container {
    name: String,
}

/// Returns the seconds since the Unix epoch.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Blobstore {
    /// Returns an empty blobstore whose files are in `directory`.
    pub fn new(directory: PathBuf) -> Blobstore {
        Blobstore(Arc::new(Shared {
            directory,
            containers: Mutex::default(),
            written: AtomicU64::new(0),
        }))
    }

    fn containers(&self) -> MutexGuard<'_, BTreeMap<String, Contents>> {
        self.0
            .containers
            .lock()
            .expect("the containers' lock is not poisoned")
    }

    /// Runs `f` on the container `name`.
    fn with<R>(
        &self,
        name: &str,
        f: impl FnOnce(&mut Contents) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut containers = self.containers();
        let contents = containers
            .get_mut(name)
            .ok_or_else(|| format!("no container `{name}`"))?;
        f(contents)
    }

    /// Returns the path of a new file.
    fn file(&self) -> PathBuf {
        let written = self.0.written.fetch_add(1, Ordering::Relaxed);
        self.0.directory.join(written.to_string())
    }

    /// Returns the object `name` of `container`.
    fn object(&self, container: &str, name: &str) -> Result<Object, String> {
        self.with(container, |contents| {
            contents
                .objects
                .get(name)
                .cloned()
                .ok_or_else(|| format!("no object `{name}` in `{container}`"))
        })
    }

    /// Names `object` `name` in `container`, and removes the file it replaces.
    async fn put(&self, container: &str, name: String, object: Object) -> Result<(), String> {
        let path = object.path.clone();
        let replaced = self.with(container, |contents| {
            Ok(contents.objects.insert(name, object))
        });
        match replaced {
            Ok(replaced) => remove(replaced.map(|object| object.path)).await,
            Err(error) => {
                let _ = remove([path]).await;
                Err(error)
            }
        }
    }

    /// Removes the objects `names` of `container`, and their files.
    async fn delete(&self, container: &str, names: &[String]) -> Result<(), String> {
        let removed = self.with(container, |contents| {
            Ok(names
                .iter()
                .filter_map(|name| contents.objects.remove(name))
                .map(|object| object.path)
                .collect::<Vec<_>>())
        })?;
        remove(removed).await
    }
}

/// Removes the files at `paths`, those already gone too.
async fn remove(paths: impl IntoIterator<Item = PathBuf>) -> Result<(), String> {
    for path in paths {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("removing an object's file: {error}")),
        }
    }
    Ok(())
}

/// Returns the blobstore, and the name of `container`.
fn container(
    accessor: &Accessor<State, Kernel>,
    container: &Resource<Container>,
) -> wasmtime::Result<(Blobstore, String)> {
    accessor.with(|mut access| {
        let state = access.get();
        let name = state.table.get(container)?.name.clone();
        Ok((state.blobstore.clone(), name))
    })
}

/// Returns the blobstore.
fn blobstore(accessor: &Accessor<State, Kernel>) -> Blobstore {
    accessor.with(|mut access| access.get().blobstore.clone())
}

impl types::Host for State {}

impl blobstore::Host for State {}

impl blobstore::HostWithStore<State> for Kernel {
    async fn create_container(
        accessor: &Accessor<State, Self>,
        name: String,
    ) -> wasmtime::Result<Result<Resource<Container>, String>> {
        let blobstore = blobstore(accessor);
        match blobstore.containers().entry(name.clone()) {
            Entry::Occupied(_) => return Ok(Err(format!("container `{name}` exists"))),
            Entry::Vacant(vacant) => {
                vacant.insert(Contents {
                    created_at: now(),
                    objects: BTreeMap::new(),
                });
            }
        }
        let container = Container { name };
        Ok(Ok(
            accessor.with(|mut access| access.get().table.push(container))?
        ))
    }

    async fn get_container(
        accessor: &Accessor<State, Self>,
        name: String,
    ) -> wasmtime::Result<Result<Resource<Container>, String>> {
        if let Err(error) = blobstore(accessor).with(&name, |_| Ok(())) {
            return Ok(Err(error));
        }
        let container = Container { name };
        Ok(Ok(
            accessor.with(|mut access| access.get().table.push(container))?
        ))
    }

    async fn delete_container(
        accessor: &Accessor<State, Self>,
        name: String,
    ) -> wasmtime::Result<Result<(), String>> {
        let removed = blobstore(accessor).containers().remove(&name);
        let paths = removed
            .into_iter()
            .flat_map(|contents| contents.objects.into_values())
            .map(|object| object.path);
        Ok(remove(paths).await)
    }

    async fn container_exists(
        accessor: &Accessor<State, Self>,
        name: String,
    ) -> wasmtime::Result<Result<bool, String>> {
        Ok(Ok(blobstore(accessor).containers().contains_key(&name)))
    }

    async fn copy_object(
        accessor: &Accessor<State, Self>,
        src: types::ObjectId,
        dest: types::ObjectId,
    ) -> wasmtime::Result<Result<(), String>> {
        let blobstore = blobstore(accessor);
        let copied = async {
            let source = blobstore.object(&src.container, &src.object)?;
            let path = blobstore.file();
            tokio::fs::copy(&source.path, &path)
                .await
                .map_err(|error| format!("copying an object: {error}"))?;
            let object = Object {
                path,
                created_at: now(),
                ..source
            };
            blobstore.put(&dest.container, dest.object, object).await
        };
        Ok(copied.await)
    }

    async fn move_object(
        accessor: &Accessor<State, Self>,
        src: types::ObjectId,
        dest: types::ObjectId,
    ) -> wasmtime::Result<Result<(), String>> {
        let blobstore = blobstore(accessor);
        let moved = async {
            blobstore.with(&dest.container, |_| Ok(()))?;
            let object = blobstore.with(&src.container, |contents| {
                contents
                    .objects
                    .remove(&src.object)
                    .ok_or_else(|| format!("no object `{}` in `{}`", src.object, src.container))
            })?;
            blobstore.put(&dest.container, dest.object, object).await
        };
        Ok(moved.await)
    }
}

impl container::Host for State {}

impl container::HostContainer for State {
    fn name(&mut self, container: Resource<Container>) -> wasmtime::Result<Result<String, String>> {
        Ok(Ok(self.table.get(&container)?.name.clone()))
    }

    fn drop(&mut self, container: Resource<Container>) -> wasmtime::Result<()> {
        self.table.delete(container)?;
        Ok(())
    }
}

impl container::HostContainerWithStore<State> for Kernel {
    async fn info(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
    ) -> wasmtime::Result<Result<types::ContainerMetadata, String>> {
        let (blobstore, name) = container(accessor, &this)?;
        let created_at = blobstore.with(&name, |contents| Ok(contents.created_at));
        Ok(created_at.map(|created_at| types::ContainerMetadata { name, created_at }))
    }

    async fn get_data(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
        name: String,
        start: u64,
        end: u64,
    ) -> wasmtime::Result<Result<types::IncomingValue, String>> {
        let (blobstore, container) = container(accessor, &this)?;
        let opened = async {
            let object = blobstore.object(&container, &name)?;
            let mut file = tokio::fs::File::open(&object.path)
                .await
                .map_err(|error| format!("opening an object: {error}"))?;
            file.seek(SeekFrom::Start(start))
                .await
                .map_err(|error| format!("seeking in an object: {error}"))?;
            let length = end.saturating_add(1).min(object.size).saturating_sub(start);
            Ok(tokio::io::AsyncReadExt::take(file, length))
        };
        let reader = match opened.await {
            Ok(reader) => reader,
            Err(error) => return Ok(Err(error)),
        };
        let (producer, ended) = ReadProducer::new(reader);
        let value = accessor.with(|mut store| {
            let stream = StreamReader::new(&mut store, producer)?;
            let end = FutureReader::new(&mut store, async move {
                let end: End = ended
                    .await
                    .unwrap_or_else(|_| Err("the stream was dropped before its end".to_owned()));
                wasmtime::Result::<_>::Ok(end)
            })?;
            wasmtime::Result::<_>::Ok((stream, end))
        })?;
        Ok(Ok(value))
    }

    async fn write_data(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
        name: String,
        data: types::OutgoingValue,
    ) -> wasmtime::Result<Result<(), String>> {
        let (blobstore, container) = container(accessor, &this)?;
        let (stream, end) = data;
        let (writer, mut reader) = tokio::io::duplex(PIPE);
        let (received, ended) = Received::<End>::new();
        accessor.with(|mut store| {
            stream.pipe(&mut store, WriteConsumer::new(writer))?;
            end.pipe(&mut store, received)
        })?;
        let path = blobstore.file();
        let written = async {
            let mut file = tokio::fs::File::create(&path)
                .await
                .map_err(|error| format!("creating an object: {error}"))?;
            let size = tokio::io::copy(&mut reader, &mut file)
                .await
                .map_err(|error| format!("writing an object: {error}"))?;
            file.flush()
                .await
                .map_err(|error| format!("writing an object: {error}"))?;
            ended
                .await
                .unwrap_or_else(|_| Err("the value's future was dropped".to_owned()))?;
            Ok(size)
        };
        let size = match written.await {
            Ok(size) => size,
            Err(error) => {
                let _ = remove([path]).await;
                return Ok(Err(error));
            }
        };
        let object = Object {
            path,
            size,
            created_at: now(),
        };
        Ok(blobstore.put(&container, name, object).await)
    }

    async fn list_objects(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
    ) -> wasmtime::Result<Result<container::StreamObjectNames, String>> {
        let (blobstore, container) = container(accessor, &this)?;
        let names = blobstore.with(&container, |contents| {
            Ok(contents.objects.keys().cloned().collect::<Vec<_>>())
        });
        let names = match names {
            Ok(names) => names,
            Err(error) => return Ok(Err(error)),
        };
        let value = accessor.with(|mut store| {
            let stream = StreamReader::new(&mut store, names)?;
            let end = FutureReader::new(&mut store, async { wasmtime::Result::<End>::Ok(Ok(())) })?;
            wasmtime::Result::<_>::Ok((stream, end))
        })?;
        Ok(Ok(value))
    }

    async fn delete_object(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
        name: String,
    ) -> wasmtime::Result<Result<(), String>> {
        let (blobstore, container) = container(accessor, &this)?;
        Ok(blobstore.delete(&container, &[name]).await)
    }

    async fn delete_objects(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
        names: Vec<String>,
    ) -> wasmtime::Result<Result<(), String>> {
        let (blobstore, container) = container(accessor, &this)?;
        Ok(blobstore.delete(&container, &names).await)
    }

    async fn has_object(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
        name: String,
    ) -> wasmtime::Result<Result<bool, String>> {
        let (blobstore, container) = container(accessor, &this)?;
        Ok(blobstore.with(&container, |contents| {
            Ok(contents.objects.contains_key(&name))
        }))
    }

    async fn object_info(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
        name: String,
    ) -> wasmtime::Result<Result<types::ObjectMetadata, String>> {
        let (blobstore, container) = container(accessor, &this)?;
        Ok(blobstore
            .object(&container, &name)
            .map(|object| types::ObjectMetadata {
                name,
                container,
                created_at: object.created_at,
                size: object.size,
            }))
    }

    async fn clear(
        accessor: &Accessor<State, Self>,
        this: Resource<Container>,
    ) -> wasmtime::Result<Result<(), String>> {
        let (blobstore, container) = container(accessor, &this)?;
        let names = blobstore.with(&container, |contents| {
            Ok(contents.objects.keys().cloned().collect::<Vec<_>>())
        });
        match names {
            Ok(names) => Ok(blobstore.delete(&container, &names).await),
            Err(error) => Ok(Err(error)),
        }
    }
}
