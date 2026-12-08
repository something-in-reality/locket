//! `locket:keyvalue` over the log: a bucket is a topic, read as each key's newest event. `set`
//! and `delete` append an event, `swap` appends one only while the key's newest event is the one
//! its CAS read, and `increment` holds postcard of an `s64`.

use kernel::State;
use locket::declaration::Use;
use locket::interface::KEYVALUE_STORE;
use wasmtime::component::{Accessor, Linker, Resource, ResourceTable};

use super::bindings::locket::keyvalue::{atomics, batch, store};
use super::{Access, PAGE, Table};
use crate::{Error, Event, Put, Topic, When};

/// A bucket: the topic it is, and what its importer reaches.
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Bucket {
    access: Access,
    topic: Topic,
}

impl Bucket {
    /// Returns the bucket of `topic`, as `access` reaches it.
    pub(crate) fn new(access: Access, topic: Topic) -> Bucket {
        Bucket { access, topic }
    }
}

/// A CAS: its key, the key's topic, and the key's newest event as it was read.
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Cas {
    access: Access,
    topic: Topic,
    key: String,
    read: Option<Event>,
}

/// Defines `open` for the importer `access` names: a bucket of any topic, each use of which its
/// grant decides.
pub(crate) fn open(linker: &mut Linker<State>, access: Access) -> wasmtime::Result<()> {
    linker.instance(KEYVALUE_STORE)?.func_wrap_concurrent(
        "open",
        move |accessor: &Accessor<State>, (identifier,): (String,)| {
            let access = access.clone();
            Box::pin(async move {
                let Ok(topic) = identifier.parse::<Topic>() else {
                    return Ok((Err(store::Error::NoSuchStore),));
                };
                let bucket = Bucket { access, topic };
                let bucket = accessor.with(|mut store| store.get().table().push(bucket))?;
                Ok((Ok(bucket),))
            })
        },
    )
}

/// Returns what `bucket` reaches, and its topic, where the importer may use it so.
fn bucket(
    accessor: &Accessor<State, Table>,
    bucket: &Resource<Bucket>,
    how: Use,
) -> wasmtime::Result<Result<(Access, Topic), store::Error>> {
    accessor.with(|mut table| {
        let bucket = table.get().get(bucket)?;
        if !bucket.access.uses(&bucket.topic, how) {
            return Ok(Err(store::Error::AccessDenied));
        }
        Ok(Ok((bucket.access.clone(), bucket.topic.clone())))
    })
}

/// Returns `error` as `locket:keyvalue`'s.
fn refused(error: Error) -> store::Error {
    match error {
        Error::Refused { .. } => store::Error::AccessDenied,
        error => store::Error::Other(error.to_string()),
    }
}

/// Returns the condition that holds while `key`'s newest event is still `read`.
fn unchanged(read: Option<&Event>) -> When {
    read.map_or(When::Absent, |event| When::At(event.offset))
}

/// Returns a put of `value` at `key` of `topic`.
fn put(topic: &Topic, key: String, value: Option<Vec<u8>>, when: Option<When>) -> Put {
    Put {
        topic: topic.clone(),
        key: Some(key),
        value,
        when,
    }
}

/// Returns the value of `key` as `access` reads it.
async fn value(access: &Access, topic: &Topic, key: &str) -> Result<Option<Vec<u8>>, Error> {
    Ok(access
        .newest(topic, key)
        .await?
        .and_then(|event| event.value))
}

impl store::Host for ResourceTable {}

impl store::HostBucket for ResourceTable {
    fn drop(&mut self, bucket: Resource<Bucket>) -> wasmtime::Result<()> {
        self.delete(bucket)?;
        Ok(())
    }
}

impl store::HostWithStore<State> for Table {
    /// Is defined again for each importer ([`open`]).
    async fn open(
        _: &Accessor<State, Self>,
        _: String,
    ) -> wasmtime::Result<Result<Resource<Bucket>, store::Error>> {
        Ok(Err(store::Error::Other(
            "not linked for an importer".into(),
        )))
    }
}

impl store::HostBucketWithStore<State> for Table {
    async fn get(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<Option<Vec<u8>>, store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        Ok(value(&access, &topic, &key).await.map_err(refused))
    }

    async fn set(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
        value: Vec<u8>,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let puts = vec![put(&topic, key, Some(value), None)];
        Ok(access.append(puts).await.map(drop).map_err(refused))
    }

    /// Appends the key's removal, where it holds a value.
    async fn delete(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        Ok(remove(&access, &topic, vec![key]).await.map_err(refused))
    }

    async fn exists(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<bool, store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let value = value(&access, &topic, &key).await;
        Ok(value.map(|value| value.is_some()).map_err(refused))
    }

    /// Returns a page of the keys that hold a value, after `cursor`: the last key of a full page
    /// is the next page's cursor.
    async fn list_keys(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        cursor: Option<String>,
    ) -> wasmtime::Result<Result<store::KeyResponse, store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let keys = access
            .log
            .keys(&access.author, &topic, cursor.as_deref(), PAGE);
        let keys = keys.await;
        Ok(keys.map_err(refused).map(|keys| store::KeyResponse {
            cursor: keys.last().filter(|_| keys.len() == PAGE).cloned(),
            keys,
        }))
    }
}

/// Appends the removal of each of `keys` that holds a value.
async fn remove(access: &Access, topic: &Topic, keys: Vec<String>) -> Result<(), Error> {
    let mut puts = Vec::new();
    for key in keys {
        if value(access, topic, &key).await?.is_some() {
            puts.push(put(topic, key, None, None));
        }
    }
    if !puts.is_empty() {
        access.append(puts).await?;
    }
    Ok(())
}

impl atomics::Host for ResourceTable {}

impl atomics::HostCas for ResourceTable {
    fn drop(&mut self, cas: Resource<Cas>) -> wasmtime::Result<()> {
        self.delete(cas)?;
        Ok(())
    }
}

impl atomics::HostCasWithStore<State> for Table {
    async fn new(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<Resource<Cas>, store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let read = match access.newest(&topic, &key).await {
            Ok(read) => read,
            Err(error) => return Ok(Err(refused(error))),
        };
        let cas = Cas {
            access,
            topic,
            key,
            read,
        };
        Ok(Ok(accessor.with(|mut table| table.get().push(cas))?))
    }

    async fn current(
        accessor: &Accessor<State, Self>,
        cas: Resource<Cas>,
    ) -> wasmtime::Result<Result<Option<Vec<u8>>, store::Error>> {
        accessor.with(|mut table| {
            let cas = table.get().get(&cas)?;
            Ok(Ok(cas.read.as_ref().and_then(|event| event.value.clone())))
        })
    }
}

impl atomics::HostWithStore<State> for Table {
    /// Appends the sum of the key's value and `delta`, conditional on the value read, until the
    /// condition holds.
    async fn increment(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
        delta: i64,
    ) -> wasmtime::Result<Result<i64, store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        loop {
            let read = match access.newest(&topic, &key).await {
                Ok(read) => read,
                Err(error) => return Ok(Err(refused(error))),
            };
            let value = read.as_ref().and_then(|event| event.value.as_deref());
            let held = match value.map(postcard::from_bytes::<i64>).transpose() {
                Ok(held) => held.unwrap_or(0),
                Err(_) => return Ok(Err(store::Error::Other("the value is no s64".into()))),
            };
            let Some(sum) = held.checked_add(delta) else {
                return Ok(Err(store::Error::Other("the sum overflows an s64".into())));
            };
            let when = unchanged(read.as_ref());
            let puts = vec![put(
                &topic,
                key.clone(),
                Some(locket::encode(&sum)),
                Some(when),
            )];
            match access.append(puts).await {
                Ok(_) => return Ok(Ok(sum)),
                Err(Error::Conflict { .. }) => {}
                Err(error) => return Ok(Err(refused(error))),
            }
        }
    }

    async fn swap(
        accessor: &Accessor<State, Self>,
        cas: Resource<Cas>,
        value: Vec<u8>,
    ) -> wasmtime::Result<Result<(), atomics::CasError>> {
        let Cas {
            access,
            topic,
            key,
            read,
        } = accessor.with(|mut table| table.get().delete(cas))?;
        if !access.uses(&topic, Use::Produce) {
            return Ok(Err(atomics::CasError::StoreError(
                store::Error::AccessDenied,
            )));
        }
        let when = unchanged(read.as_ref());
        let puts = vec![put(&topic, key.clone(), Some(value), Some(when))];
        match access.append(puts).await {
            Ok(_) => Ok(Ok(())),
            Err(Error::Conflict { .. }) => {
                let read = match access.newest(&topic, &key).await {
                    Ok(read) => read,
                    Err(error) => return Ok(Err(atomics::CasError::StoreError(refused(error)))),
                };
                let cas = Cas {
                    access,
                    topic,
                    key,
                    read,
                };
                let cas = accessor.with(|mut table| table.get().push(cas))?;
                Ok(Err(atomics::CasError::CasFailed(cas)))
            }
            Err(error) => Ok(Err(atomics::CasError::StoreError(refused(error)))),
        }
    }
}

impl batch::Host for ResourceTable {}

impl batch::HostWithStore<State> for Table {
    async fn get_many(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        keys: Vec<String>,
    ) -> wasmtime::Result<Result<Vec<(String, Option<Vec<u8>>)>, store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let mut values = Vec::with_capacity(keys.len());
        for key in keys {
            match value(&access, &topic, &key).await {
                Ok(value) => values.push((key, value)),
                Err(error) => return Ok(Err(refused(error))),
            }
        }
        Ok(Ok(values))
    }

    /// Appends every value in one batch.
    async fn set_many(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key_values: Vec<(String, Vec<u8>)>,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let puts = key_values.into_iter();
        let puts = puts.map(|(key, value)| put(&topic, key, Some(value), None));
        Ok(access
            .append(puts.collect())
            .await
            .map(drop)
            .map_err(refused))
    }

    async fn delete_many(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        keys: Vec<String>,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (access, topic) = match self::bucket(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        Ok(remove(&access, &topic, keys).await.map_err(refused))
    }
}
