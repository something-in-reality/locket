//! `locket:keyvalue` over the log, as bindgen links it for one importer: a bucket is a topic,
//! read as each key's newest event. `set` and `delete` append an event, `swap` appends one only
//! while the key's newest event is the one its CAS read, and `increment` holds postcard of an
//! `s64`.

use runtime::bindings::Bucket;
use runtime::bindings::keyvalue::store::{self, KeyResponse};
use schema::Topic;
use schema::declaration::Use;
use wasmtime::component::{Accessor, Resource};

use super::bindings::locket::keyvalue::{atomics, batch};
use super::{Access, PAGE, Served, View};
use crate::{Error, Event, Put, When};

/// A CAS: its key, the key's topic, and the key's newest event as it was read.
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Cas {
    topic: Topic,
    key: String,
    read: Option<Event>,
}

/// What a function of `locket:keyvalue` answers: a value, or the package's `error`.
type Answer<T> = wasmtime::Result<Result<T, store::Error>>;

impl store::Host for View<'_> {}

impl store::HostBucket for View<'_> {
    fn drop(&mut self, bucket: Resource<Bucket>) -> wasmtime::Result<()> {
        self.table.delete(bucket)?;
        Ok(())
    }
}

impl<T> store::HostWithStore<T> for Served {
    async fn open(accessor: &Accessor<T, Self>, identifier: String) -> Answer<Resource<Bucket>> {
        let Ok(topic) = identifier.parse::<Topic>() else {
            return Ok(Err(store::Error::NoSuchStore));
        };
        let bucket = accessor.with(|mut access| access.get().table.push(Bucket { topic }))?;
        Ok(Ok(bucket))
    }
}

impl<T> store::HostBucketWithStore<T> for Served {
    async fn get(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> Answer<Option<Vec<u8>>> {
        let (access, topic) = match reach(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        Ok(value(&access, &topic, &key).await.map_err(refused))
    }

    async fn set(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        key: String,
        value: Vec<u8>,
    ) -> Answer<()> {
        let (access, topic) = match reach(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let puts = vec![put(&topic, key, Some(value), None)];
        Ok(access.append(puts).await.map(drop).map_err(refused))
    }

    async fn delete(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> Answer<()> {
        let (access, topic) = match reach(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        Ok(remove(&access, &topic, vec![key]).await.map_err(refused))
    }

    async fn exists(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> Answer<bool> {
        let (access, topic) = match reach(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let value = value(&access, &topic, &key).await;
        Ok(value.map(|value| value.is_some()).map_err(refused))
    }

    /// A page of the keys that hold a value, after the cursor: the last key of a full page is
    /// the next page's cursor.
    async fn list_keys(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        cursor: Option<String>,
    ) -> Answer<KeyResponse> {
        let (access, topic) = match reach(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let keys = access
            .log
            .keys(&access.author, &topic, cursor.as_deref(), PAGE)
            .await;
        Ok(keys.map_err(refused).map(|keys| KeyResponse {
            cursor: keys.last().filter(|_| keys.len() == PAGE).cloned(),
            keys,
        }))
    }
}

impl atomics::Host for View<'_> {}

impl atomics::HostCas for View<'_> {
    fn drop(&mut self, cas: Resource<Cas>) -> wasmtime::Result<()> {
        self.table.delete(cas)?;
        Ok(())
    }
}

impl<T> atomics::HostCasWithStore<T> for Served {
    async fn new(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> Answer<Resource<Cas>> {
        let (access, topic) = match reach(accessor, &bucket, Use::Read)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let read = match access.newest(&topic, &key).await {
            Ok(read) => read,
            Err(error) => return Ok(Err(refused(error))),
        };
        let cas = Cas { topic, key, read };
        let cas = accessor.with(|mut access| access.get().table.push(cas))?;
        Ok(Ok(cas))
    }

    async fn current(accessor: &Accessor<T, Self>, cas: Resource<Cas>) -> Answer<Option<Vec<u8>>> {
        accessor.with(|mut access| {
            let cas = access.get().table.get(&cas)?;
            Ok(Ok(cas.read.as_ref().and_then(|event| event.value.clone())))
        })
    }
}

impl<T> atomics::HostWithStore<T> for Served {
    async fn increment(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        key: String,
        delta: i64,
    ) -> Answer<i64> {
        let (access, topic) = match reach(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        Ok(increment(&access, &topic, key, delta).await)
    }

    async fn swap(
        accessor: &Accessor<T, Self>,
        cas: Resource<Cas>,
        value: Vec<u8>,
    ) -> wasmtime::Result<Result<(), atomics::CasError>> {
        let (access, cas) = accessor.with(|mut access| -> wasmtime::Result<_> {
            let view = access.get();
            Ok((view.access.clone(), view.table.delete(cas)?))
        })?;
        match swap(&access, cas, value).await {
            Ok(()) => Ok(Ok(())),
            Err(Swapped::Store(error)) => Ok(Err(atomics::CasError::StoreError(error))),
            Err(Swapped::Changed(cas)) => {
                let cas = accessor.with(|mut access| access.get().table.push(*cas))?;
                Ok(Err(atomics::CasError::CasFailed(cas)))
            }
        }
    }
}

impl batch::Host for View<'_> {}

impl<T> batch::HostWithStore<T> for Served {
    async fn get_many(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        keys: Vec<String>,
    ) -> Answer<Vec<(String, Option<Vec<u8>>)>> {
        let (access, topic) = match reach(accessor, &bucket, Use::Read)? {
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
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        key_values: Vec<(String, Vec<u8>)>,
    ) -> Answer<()> {
        let (access, topic) = match reach(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        let puts = key_values.into_iter();
        let puts = puts.map(|(key, value)| put(&topic, key, Some(value), None));
        let appended = access.append(puts.collect()).await;
        Ok(appended.map(drop).map_err(refused))
    }

    async fn delete_many(
        accessor: &Accessor<T, Self>,
        bucket: Resource<Bucket>,
        keys: Vec<String>,
    ) -> Answer<()> {
        let (access, topic) = match reach(accessor, &bucket, Use::Produce)? {
            Ok(reached) => reached,
            Err(error) => return Ok(Err(error)),
        };
        Ok(remove(&access, &topic, keys).await.map_err(refused))
    }
}

/// Returns what the importer reaches and the topic of `bucket`, where the importer's grant lets
/// it use the topic as `how`.
fn reach<T>(
    accessor: &Accessor<T, Served>,
    bucket: &Resource<Bucket>,
    how: Use,
) -> wasmtime::Result<Result<(Access, Topic), store::Error>> {
    let (access, topic) = accessor.with(|mut access| -> wasmtime::Result<_> {
        let view = access.get();
        Ok((view.access.clone(), view.table.get(bucket)?.topic.clone()))
    })?;
    if access.uses(&topic, how) {
        Ok(Ok((access, topic)))
    } else {
        Ok(Err(store::Error::AccessDenied))
    }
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
        key,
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

/// Appends the sum of `key`'s value and `delta`, conditional on the value read, until the
/// condition holds, and returns the sum.
async fn increment(
    access: &Access,
    topic: &Topic,
    key: String,
    delta: i64,
) -> Result<i64, store::Error> {
    loop {
        let read = access.newest(topic, &key).await.map_err(refused)?;
        let value = read.as_ref().and_then(|event| event.value.as_deref());
        let held = value.map(postcard::from_bytes::<i64>).transpose();
        let held = held.map_err(|_| store::Error::Other("the value is no s64".into()))?;
        let sum = held.unwrap_or(0).checked_add(delta);
        let sum = sum.ok_or_else(|| store::Error::Other("the sum overflows an s64".into()))?;
        let when = unchanged(read.as_ref());
        let puts = vec![put(
            topic,
            key.clone(),
            Some(schema::encode(&sum)),
            Some(when),
        )];
        match access.append(puts).await {
            Ok(_) => return Ok(sum),
            Err(Error::Conflict { .. }) => {}
            Err(error) => return Err(refused(error)),
        }
    }
}

/// Why a swap did not take place.
enum Swapped {
    /// The store refused it, or failed.
    Store(store::Error),
    /// The key changed since the CAS read it: a CAS of its newest event.
    Changed(Box<Cas>),
}

/// Appends `value` at the CAS's key, conditional on the event it read.
async fn swap(access: &Access, cas: Cas, value: Vec<u8>) -> Result<(), Swapped> {
    let Cas { topic, key, read } = cas;
    if !access.uses(&topic, Use::Produce) {
        return Err(Swapped::Store(store::Error::AccessDenied));
    }
    let when = unchanged(read.as_ref());
    let puts = vec![put(&topic, key.clone(), Some(value), Some(when))];
    match access.append(puts).await {
        Ok(_) => Ok(()),
        Err(Error::Conflict { .. }) => {
            let read = access.newest(&topic, &key).await;
            let read = read.map_err(|error| Swapped::Store(refused(error)))?;
            Err(Swapped::Changed(Box::new(Cas { topic, key, read })))
        }
        Err(error) => Err(Swapped::Store(refused(error))),
    }
}
