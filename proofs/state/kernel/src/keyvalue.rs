//! `locket:keyvalue` over the [`Log`]: a bucket is a topic, read as each key's newest event; a
//! set and a delete append an event, and a swap appends one only where the key's newest event is
//! still the one its CAS read.

use wasmtime::component::{Accessor, Resource};

use crate::bindings::locket::keyvalue::{atomics, batch, store};
use crate::log::{self, Condition, Entry, Event, Log};
use crate::{Kernel, State};

/// A bucket: the topic it reads.
pub struct Bucket {
    topic: String,
}

impl Bucket {
    /// Returns the bucket that reads `topic`.
    pub fn new(topic: String) -> Bucket {
        Bucket { topic }
    }
}

/// A CAS: its key, the key's topic, and the key's newest event when it was read.
pub struct Cas {
    topic: String,
    key: String,
    read: Option<Entry>,
}

impl From<log::Error> for store::Error {
    fn from(error: log::Error) -> store::Error {
        match error {
            log::Error::NoSuchTopic(_) => store::Error::NoSuchStore,
            log::Error::Conflict(_) => store::Error::Other(error.to_string()),
        }
    }
}

/// Returns the log, and the topic `bucket` reads.
fn topic(
    accessor: &Accessor<State, Kernel>,
    bucket: &Resource<Bucket>,
) -> wasmtime::Result<(Log, String)> {
    accessor.with(|mut access| {
        let state = access.get();
        let topic = state.table.get(bucket)?.topic.clone();
        Ok((state.log.clone(), topic))
    })
}

impl store::Host for State {}

impl store::HostBucket for State {
    fn drop(&mut self, bucket: Resource<Bucket>) -> wasmtime::Result<()> {
        self.table.delete(bucket)?;
        Ok(())
    }
}

impl store::HostWithStore<State> for Kernel {
    async fn open(
        accessor: &Accessor<State, Self>,
        identifier: String,
    ) -> wasmtime::Result<Result<Resource<Bucket>, store::Error>> {
        let log = accessor.with(|mut access| access.get().log.clone());
        if let Err(error) = log.open(&identifier).await {
            return Ok(Err(error.into()));
        }
        let bucket = Bucket { topic: identifier };
        Ok(Ok(
            accessor.with(|mut access| access.get().table.push(bucket))?
        ))
    }
}

impl store::HostBucketWithStore<State> for Kernel {
    async fn get(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<Option<Vec<u8>>, store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let newest = log.newest(&topic, &key).await;
        Ok(newest
            .map(|entry| entry.and_then(|entry| entry.value))
            .map_err(Into::into))
    }

    async fn set(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
        value: Vec<u8>,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let appended = log.append(&topic, Event::set(key, value), None).await;
        Ok(appended.map(drop).map_err(Into::into))
    }

    async fn delete(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let appended = log.append(&topic, Event::remove(key), None).await;
        Ok(appended.map(drop).map_err(Into::into))
    }

    async fn exists(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<bool, store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let newest = log.newest(&topic, &key).await;
        Ok(newest
            .map(|entry| entry.is_some_and(|entry| entry.value.is_some()))
            .map_err(Into::into))
    }

    async fn list_keys(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        cursor: Option<String>,
    ) -> wasmtime::Result<Result<store::KeyResponse, store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let keys = log.keys(&topic, cursor.as_deref()).await;
        Ok(keys
            .map(|keys| store::KeyResponse { keys, cursor: None })
            .map_err(Into::into))
    }
}

impl atomics::Host for State {}

impl atomics::HostCas for State {
    fn drop(&mut self, cas: Resource<Cas>) -> wasmtime::Result<()> {
        self.table.delete(cas)?;
        Ok(())
    }
}

impl atomics::HostCasWithStore<State> for Kernel {
    async fn new(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
    ) -> wasmtime::Result<Result<Resource<Cas>, store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let read = match log.newest(&topic, &key).await {
            Ok(read) => read,
            Err(error) => return Ok(Err(error.into())),
        };
        let cas = Cas { topic, key, read };
        Ok(Ok(accessor.with(|mut access| access.get().table.push(cas))?))
    }

    async fn current(
        accessor: &Accessor<State, Self>,
        cas: Resource<Cas>,
    ) -> wasmtime::Result<Result<Option<Vec<u8>>, store::Error>> {
        accessor.with(|mut access| {
            let cas = access.get().table.get(&cas)?;
            Ok(Ok(cas.read.as_ref().and_then(|entry| entry.value.clone())))
        })
    }
}

impl atomics::HostWithStore<State> for Kernel {
    async fn increment(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key: String,
        delta: i64,
    ) -> wasmtime::Result<Result<i64, store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        loop {
            let read = match log.newest(&topic, &key).await {
                Ok(read) => read,
                Err(error) => return Ok(Err(error.into())),
            };
            let sum = match sum(read.as_ref(), delta) {
                Ok(sum) => sum,
                Err(error) => return Ok(Err(error)),
            };
            let event = Event::set(key.clone(), sum.to_le_bytes().to_vec());
            match log
                .append(&topic, event, Some(Condition::of(read.as_ref())))
                .await
            {
                Ok(_) => return Ok(Ok(sum)),
                Err(log::Error::Conflict(_)) => continue,
                Err(error) => return Ok(Err(error.into())),
            }
        }
    }

    async fn swap(
        accessor: &Accessor<State, Self>,
        cas: Resource<Cas>,
        value: Vec<u8>,
    ) -> wasmtime::Result<Result<(), atomics::CasError>> {
        let Cas { topic, key, read } =
            accessor.with(|mut access| access.get().table.delete(cas))?;
        let log = accessor.with(|mut access| access.get().log.clone());
        let condition = Condition::of(read.as_ref());
        match log
            .append(&topic, Event::set(key.clone(), value), Some(condition))
            .await
        {
            Ok(_) => Ok(Ok(())),
            Err(log::Error::Conflict(read)) => {
                let cas = Cas { topic, key, read };
                let cas = accessor.with(|mut access| access.get().table.push(cas))?;
                Ok(Err(atomics::CasError::CasFailed(cas)))
            }
            Err(error) => Ok(Err(atomics::CasError::StoreError(error.into()))),
        }
    }
}

/// Returns the value `read` holds, a little-endian `s64` (0 where there is none), plus `delta`.
fn sum(read: Option<&Entry>, delta: i64) -> Result<i64, store::Error> {
    let value =
        match read.and_then(|entry| entry.value.as_deref()) {
            Some(bytes) => i64::from_le_bytes(bytes.try_into().map_err(|_| {
                store::Error::Other("the value is not a little-endian s64".to_owned())
            })?),
            None => 0,
        };
    value
        .checked_add(delta)
        .ok_or_else(|| store::Error::Other("the sum overflows an s64".to_owned()))
}

impl batch::Host for State {}

impl batch::HostWithStore<State> for Kernel {
    async fn get_many(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        keys: Vec<String>,
    ) -> wasmtime::Result<Result<Vec<(String, Option<Vec<u8>>)>, store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let mut values = Vec::with_capacity(keys.len());
        for key in keys {
            match log.newest(&topic, &key).await {
                Ok(read) => values.push((key, read.and_then(|entry| entry.value))),
                Err(error) => return Ok(Err(error.into())),
            }
        }
        Ok(Ok(values))
    }

    async fn set_many(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        key_values: Vec<(String, Vec<u8>)>,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        let events = key_values
            .into_iter()
            .map(|(key, value)| Event::set(key, value));
        Ok(append(&log, &topic, events).await)
    }

    async fn delete_many(
        accessor: &Accessor<State, Self>,
        bucket: Resource<Bucket>,
        keys: Vec<String>,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        let (log, topic) = topic(accessor, &bucket)?;
        Ok(append(&log, &topic, keys.into_iter().map(Event::remove)).await)
    }
}

/// Appends `events` to `topic` in order, stopping at the first that fails.
async fn append(
    log: &Log,
    topic: &str,
    events: impl IntoIterator<Item = Event>,
) -> Result<(), store::Error> {
    for event in events {
        log.append(topic, event, None).await?;
    }
    Ok(())
}
