//! `wasi:keyvalue`'s store, atomics and batch over the log's tables, and the watcher an app
//! exports.
//!
//! - The empty identifier names the bucket `default`, the one `wasmtime serve` opens.
//! - A bucket named with a `/` is another prefix's topic: opened read-only where the app's
//!   [`App::read`](crate::App::read) holds it, and refused otherwise.
//! - `set` returns once the log holds the entry, and `get` reads the app's own writes. A value
//!   `increment` keeps is its decimal text, as `wasmtime serve`'s store keeps it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use client::identity::Report;
use client::log::{self, Batch, Entry, Log, Offset, Table, Topic};
use client::{Bytes, Client};
use tokio::sync::{OnceCell, OwnedMutexGuard};
use wasmtime::component::Resource;

use self::bindings::wasi::keyvalue::{atomics, batch, store};
use crate::config::Access;
use crate::state::State;

pub(crate) use self::bindings::WatchServicePre;

/// The bindings of `wasi:keyvalue/watch-service@0.2.0-draft`.
mod bindings {
    wasmtime::component::bindgen!({
        path: "wit/keyvalue",
        world: "wasi:keyvalue/watch-service",
        imports: { default: async | trappable },
        exports: { default: async },
        with: { "wasi:keyvalue/store.bucket": super::Bucket },
        trappable_error_type: { "wasi:keyvalue/store.error" => super::Refusal },
    });
}

/// The keys `list-keys` answers at a time.
const PAGE: usize = 1024;

/// Adds `wasi:keyvalue`'s store, atomics and batch to `linker`.
pub(crate) fn add_to_linker(
    linker: &mut wasmtime::component::Linker<State>,
) -> wasmtime::Result<()> {
    use wasmtime::component::HasSelf;
    store::add_to_linker::<_, HasSelf<State>>(linker, |state| state)?;
    atomics::add_to_linker::<_, HasSelf<State>>(linker, |state| state)?;
    batch::add_to_linker::<_, HasSelf<State>>(linker, |state| state)
}

/// The tables of the topics the runner's apps open, each folded once and shared.
#[derive(Debug, Clone)]
pub(crate) struct Tables {
    client: Client,
    opened: Arc<Mutex<BTreeMap<Topic, Arc<OnceCell<Shared>>>>>,
}

/// A topic's table, and the lock its read-modify-writes hold.
#[derive(Debug, Clone)]
pub(crate) struct Shared {
    pub(crate) table: Table,
    pub(crate) lock: Arc<tokio::sync::Mutex<()>>,
}

impl Tables {
    /// Returns no table of `client`'s log opened.
    pub(crate) fn new(client: Client) -> Tables {
        Tables {
            client,
            opened: Arc::default(),
        }
    }

    /// Returns the client whose log the tables are folded from.
    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    /// Returns the log the tables are folded from.
    pub(crate) fn log(&self) -> &Log {
        self.client.log()
    }

    /// Returns the table of `topic`, folding it the first time it is opened.
    pub(crate) async fn open(&self, topic: Topic) -> log::Result<Shared> {
        let cell = {
            let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(opened.entry(topic.clone()).or_default())
        };
        let folded = cell.get_or_try_init(|| async {
            Ok::<_, log::Error>(Shared {
                table: self.client.log().table(topic).await?,
                lock: Arc::default(),
            })
        });
        folded.await.cloned()
    }
}

/// A bucket an instance opened: its topic's table, and whether the app writes it.
#[derive(Debug)]
#[expect(unreachable_pub, reason = "the bindings re-export the resource's type")]
pub struct Bucket {
    topic: Topic,
    shared: Shared,
    access: Access,
}

/// Why a `wasi:keyvalue` call fails, as its `error` states it.
#[derive(Debug)]
#[expect(unreachable_pub, reason = "the bindings name the error type")]
pub enum Refusal {
    /// The bucket's identifier names no bucket.
    NoSuchStore,
    /// The app does not read or write the bucket so.
    AccessDenied,
    /// The log failed, or the value is no number to increment.
    Other(String),
}

impl From<log::Error> for Refusal {
    fn from(error: log::Error) -> Refusal {
        if error.is_refused() {
            Refusal::AccessDenied
        } else {
            Refusal::Other(Report::new(&error).to_string())
        }
    }
}

impl From<wasmtime::component::ResourceTableError> for Refusal {
    fn from(error: wasmtime::component::ResourceTableError) -> Refusal {
        Refusal::Other(error.to_string())
    }
}

/// The entries a watcher writes while it handles an entry, held until they are committed with
/// its position, and the values its `increment`s read from the tables.
#[derive(Debug, Default)]
pub(crate) struct Pending {
    writes: BTreeMap<(Topic, String), Option<Bytes>>,
    reads: BTreeMap<(Topic, String), Option<Bytes>>,
    tables: BTreeMap<Topic, Shared>,
}

/// Why a watcher's writes were not committed.
#[derive(Debug)]
pub(crate) enum Uncommitted {
    /// A value an `increment` read has changed since: the entry is handled again.
    Stale,
    /// The log refused the batch or did not answer.
    Log(log::Error),
}

impl Pending {
    /// Commits the writes and `position`, the entry of `key` in `positions`, in one batch, once
    /// each value an `increment` read is still its table's, and returns once each table holds
    /// them.
    pub(crate) async fn commit(
        mut self,
        log: &Log,
        positions: Shared,
        position: Entry,
    ) -> Result<(), Uncommitted> {
        let topic = positions.table.topic().clone();
        self.tables.insert(topic.clone(), positions);
        let mut locks: Vec<OwnedMutexGuard<()>> = Vec::new();
        for shared in self.tables.values() {
            locks.push(Arc::clone(&shared.lock).lock_owned().await);
        }
        let stale = self
            .reads
            .iter()
            .any(|((topic, key), read)| self.tables[topic].table.get(key) != *read);
        if stale {
            return Err(Uncommitted::Stale);
        }
        let mut batch = Batch::new();
        let mut last = BTreeMap::new();
        let writes = self
            .writes
            .into_iter()
            .map(|((topic, key), value)| (topic, Entry { key, value }));
        for (index, (topic, entry)) in writes.chain([(topic, position)]).enumerate() {
            batch.put_on(topic.clone(), &entry);
            last.insert(topic, index as u64);
        }
        let offsets = log
            .writer()
            .commit(&batch)
            .await
            .map_err(Uncommitted::Log)?;
        for (topic, index) in last {
            let offset = Offset::from(u64::from(offsets.start) + index);
            let held = self.tables[&topic].table.held(offset).await;
            held.map_err(Uncommitted::Log)?;
        }
        drop(locks);
        Ok(())
    }
}

impl State {
    /// Returns the bucket `resource` names.
    fn bucket(&self, resource: &Resource<Bucket>) -> Result<&Bucket, Refusal> {
        Ok(self.table.get(resource)?)
    }

    /// Returns `key`'s value in `bucket`: the instance's own pending write, or its table's.
    fn value(&self, bucket: &Bucket, key: &str) -> Option<Bytes> {
        let pending = self.pending.as_ref();
        let written =
            pending.and_then(|pending| pending.writes.get(&(bucket.topic.clone(), key.to_owned())));
        written
            .cloned()
            .unwrap_or_else(|| bucket.shared.table.get(key))
    }

    /// Writes `entries` to the bucket `resource` names: held while a watcher handles an entry,
    /// and otherwise committed in one batch, returning once the table holds them.
    async fn write(
        &mut self,
        resource: &Resource<Bucket>,
        entries: impl IntoIterator<Item = (String, Option<Bytes>)>,
    ) -> Result<(), Refusal> {
        let bucket = self.bucket(resource)?;
        if bucket.access != Access::Write {
            return Err(Refusal::AccessDenied);
        }
        let (topic, shared) = (bucket.topic.clone(), bucket.shared.clone());
        if let Some(pending) = &mut self.pending {
            pending.tables.insert(topic.clone(), shared);
            for (key, value) in entries {
                pending.writes.insert((topic.clone(), key), value);
            }
            return Ok(());
        }
        let mut batch = Batch::new();
        for (key, value) in entries {
            batch.put_on(topic.clone(), &Entry { key, value });
        }
        if batch.is_empty() {
            return Ok(());
        }
        let length = batch.len() as u64;
        let offsets = self.context.tables.log().writer().commit(&batch).await?;
        let last = Offset::from(u64::from(offsets.start) + length - 1);
        Ok(shared.table.held(last).await?)
    }
}

impl store::Host for State {
    async fn open(&mut self, identifier: String) -> Result<Resource<Bucket>, Refusal> {
        let context = &self.context;
        let Some((topic, access)) = context.app.bucket(&context.name, &identifier) else {
            return Err(match identifier.contains('/') {
                true => Refusal::AccessDenied,
                false => Refusal::NoSuchStore,
            });
        };
        let shared = context.tables.open(topic.clone()).await?;
        let bucket = Bucket {
            topic,
            shared,
            access,
        };
        Ok(self.table.push(bucket)?)
    }

    fn convert_error(&mut self, refusal: Refusal) -> wasmtime::Result<store::Error> {
        Ok(match refusal {
            Refusal::NoSuchStore => store::Error::NoSuchStore,
            Refusal::AccessDenied => store::Error::AccessDenied,
            Refusal::Other(reason) => store::Error::Other(reason),
        })
    }
}

impl store::HostBucket for State {
    async fn get(
        &mut self,
        bucket: Resource<Bucket>,
        key: String,
    ) -> Result<Option<Vec<u8>>, Refusal> {
        let value = self.value(self.bucket(&bucket)?, &key);
        Ok(value.map(Vec::from))
    }

    async fn set(
        &mut self,
        bucket: Resource<Bucket>,
        key: String,
        value: Vec<u8>,
    ) -> Result<(), Refusal> {
        self.write(&bucket, [(key, Some(Bytes::from(value)))]).await
    }

    async fn delete(&mut self, bucket: Resource<Bucket>, key: String) -> Result<(), Refusal> {
        self.write(&bucket, [(key, None)]).await
    }

    async fn exists(&mut self, bucket: Resource<Bucket>, key: String) -> Result<bool, Refusal> {
        Ok(self.value(self.bucket(&bucket)?, &key).is_some())
    }

    async fn list_keys(
        &mut self,
        resource: Resource<Bucket>,
        cursor: Option<u64>,
    ) -> Result<store::KeyResponse, Refusal> {
        let bucket = self.bucket(&resource)?;
        let mut keys: std::collections::BTreeSet<String> =
            bucket.shared.table.keys().into_iter().collect();
        if let Some(pending) = &self.pending {
            let written = pending
                .writes
                .iter()
                .filter(|((topic, _), _)| *topic == bucket.topic);
            for ((_, key), value) in written {
                match value {
                    Some(_) => keys.insert(key.clone()),
                    None => keys.remove(key),
                };
            }
        }
        let start = usize::try_from(cursor.unwrap_or(0)).unwrap_or(usize::MAX);
        let page: Vec<String> = keys.into_iter().skip(start).take(PAGE + 1).collect();
        let more = page.len() > PAGE;
        let keys: Vec<String> = page.into_iter().take(PAGE).collect();
        let cursor = more.then(|| (start + keys.len()) as u64);
        Ok(store::KeyResponse { keys, cursor })
    }

    async fn drop(&mut self, bucket: Resource<Bucket>) -> wasmtime::Result<()> {
        self.table.delete(bucket)?;
        Ok(())
    }
}

impl atomics::Host for State {
    async fn increment(
        &mut self,
        resource: Resource<Bucket>,
        key: String,
        delta: u64,
    ) -> Result<u64, Refusal> {
        let bucket = self.bucket(&resource)?;
        if bucket.access != Access::Write {
            return Err(Refusal::AccessDenied);
        }
        let shared = bucket.shared.clone();
        let topic = bucket.topic.clone();
        let _lock = match &mut self.pending {
            Some(pending) => {
                let read = shared.table.get(&key);
                pending
                    .reads
                    .entry((topic.clone(), key.clone()))
                    .or_insert(read);
                None
            }
            None => Some(Arc::clone(&shared.lock).lock_owned().await),
        };
        let current = self.value(self.bucket(&resource)?, &key);
        let current = match current {
            None => 0,
            Some(text) => std::str::from_utf8(&text)
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
                .ok_or_else(|| Refusal::Other(format!("value of `{key}` is no number")))?,
        };
        let value = current
            .checked_add(delta)
            .ok_or_else(|| Refusal::Other(format!("value of `{key}` overflows")))?;
        self.write(&resource, [(key, Some(Bytes::from(value.to_string())))])
            .await?;
        Ok(value)
    }
}

impl batch::Host for State {
    async fn get_many(
        &mut self,
        resource: Resource<Bucket>,
        keys: Vec<String>,
    ) -> Result<Vec<Option<(String, Vec<u8>)>>, Refusal> {
        let bucket = self.bucket(&resource)?;
        let values = keys.into_iter().map(|key| {
            let value = self.value(bucket, &key);
            value.map(|value| (key, Vec::from(value)))
        });
        Ok(values.collect())
    }

    async fn set_many(
        &mut self,
        bucket: Resource<Bucket>,
        entries: Vec<(String, Vec<u8>)>,
    ) -> Result<(), Refusal> {
        let entries = entries
            .into_iter()
            .map(|(key, value)| (key, Some(Bytes::from(value))));
        self.write(&bucket, entries).await
    }

    async fn delete_many(
        &mut self,
        bucket: Resource<Bucket>,
        keys: Vec<String>,
    ) -> Result<(), Refusal> {
        self.write(&bucket, keys.into_iter().map(|key| (key, None)))
            .await
    }
}

impl State {
    /// Opens the bucket of `topic` for a watcher's call: written where the app owns it.
    pub(crate) async fn watched(&mut self, topic: &Topic) -> log::Result<Resource<Bucket>> {
        let shared = self.context.tables.open(topic.clone()).await?;
        let own = topic.names().next() == Some(self.context.name.as_str());
        let access = if own { Access::Write } else { Access::Read };
        let bucket = Bucket {
            topic: topic.clone(),
            shared,
            access,
        };
        Ok(self
            .table
            .push(bucket)
            .expect("the instance's table has room for its bucket"))
    }
}

#[cfg(test)]
mod tests {
    use client::Client;
    use client::control::{Grant, Prefix};
    use client::test_utils::Locket;

    use super::store::{Host as _, HostBucket as _};
    use super::*;
    use crate::config::Config;
    use crate::engine::Engine;
    use crate::state::Context;

    // An app writes its own buckets and reads its own writes; it opens another app's bucket
    // where its `read` holds it and never writes it, and opens no bucket of a prefix it does not
    // read.
    #[tokio::test]
    async fn a_second_app_reads_and_never_writes_the_firsts_bucket() {
        let locket = Locket::new().await;
        let prefixes = vec![Prefix::from_static("one"), Prefix::from_static("two")];
        let grant = Grant {
            append: prefixes,
            read: Vec::new(),
            serves: Vec::new(),
        };
        let (unit, credential) = locket.unit("runner", grant);
        locket.declare([unit]).await;
        let client = Client::builder(credential).loopback(locket.network());
        let client = client.connect().await.expect("the runner's client");
        let config: Config = "[apps.two]\ncomponent = \"/c.wasm\"\nread = [\"one\"]\n"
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

        let own = state.open("notes".into()).await.expect("its own bucket");
        state
            .set(
                Resource::new_borrow(own.rep()),
                "page".into(),
                b"one".to_vec(),
            )
            .await
            .expect("set");
        let read = state.get(own, "page".into()).await.expect("get");
        assert_eq!(read.as_deref(), Some(&b"one"[..]));

        let first = state
            .open("one/default".into())
            .await
            .expect("the first app's bucket");
        let refused = state
            .set(
                Resource::new_borrow(first.rep()),
                "page".into(),
                b"two".to_vec(),
            )
            .await;
        assert!(matches!(refused, Err(Refusal::AccessDenied)), "{refused:?}");
        let refused = atomics::Host::increment(state, first, "count".into(), 1).await;
        assert!(matches!(refused, Err(Refusal::AccessDenied)), "{refused:?}");
        let refused = state.open("three/default".into()).await;
        assert!(matches!(refused, Err(Refusal::AccessDenied)), "{refused:?}");
    }
}
