//! `locket:keyvalue` over the log, defined for one importer: a bucket is a topic, read as each
//! key's newest event, an event with no key being the event of the empty key. `set` and `delete` append an event, `swap` appends one only while the
//! key's newest event is the one its CAS read, and `increment` holds postcard of an `s64`.

use std::sync::Arc;

use kernel::State;
use locket::declaration::Use;
use locket::interface::{KEYVALUE_ATOMICS, KEYVALUE_BATCH, KEYVALUE_STORE};
use wasmtime::component::{
    Accessor, ComponentNamedList, Lift, Linker, LinkerInstance, Lower, Resource, ResourceType,
};

use super::bindings::locket::keyvalue::{atomics, store};
use super::{Access, PAGE, drop_held};
use crate::{Error, Event, Put, Topic, When};

/// A bucket: the topic it is.
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Bucket {
    topic: Topic,
}

impl Bucket {
    /// Returns the bucket of `topic`.
    pub(crate) fn new(topic: Topic) -> Bucket {
        Bucket { topic }
    }
}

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
type Answer<T> = wasmtime::Result<(Result<T, store::Error>,)>;

/// Defines `store`, `atomics` and `batch` in `linker`, each use of a bucket held to `access`'s
/// grant and every event appended the importer's.
///
/// # Errors
///
/// Returns wasmtime's error where an interface is defined already.
pub(crate) fn define(linker: &mut Linker<State>, access: &Access) -> wasmtime::Result<()> {
    store(linker, access)?;
    atomics(linker, access)?;
    batch(linker, access)
}

/// Defines `store`: `open`, and the bucket's methods.
fn store(linker: &mut Linker<State>, access: &Access) -> wasmtime::Result<()> {
    let mut instance = linker.instance(KEYVALUE_STORE)?;
    instance.resource(
        "bucket",
        ResourceType::host::<Bucket>(),
        drop_held::<Bucket>,
    )?;
    instance.func_wrap_concurrent(
        "open",
        |accessor: &Accessor<State>, (identifier,): (String,)| {
            Box::pin(async move {
                let Ok(topic) = identifier.parse::<Topic>() else {
                    return Ok((Err(store::Error::NoSuchStore),));
                };
                let bucket = accessor.with(|mut store| store.get().table().push(Bucket { topic }));
                Ok((Ok(bucket?),))
            })
        },
    )?;
    on_bucket(
        &mut instance,
        "[method]bucket.get",
        access,
        Use::Read,
        |access, topic, key: String| async move { value(&access, &topic, &key).await.map_err(refused) },
    )?;
    let held = access.clone();
    instance.func_wrap_concurrent(
        "[method]bucket.set",
        move |accessor: &Accessor<State>,
              (bucket, key, value): (Resource<Bucket>, String, Vec<u8>)| {
            let access = held.clone();
            Box::pin(async move {
                let topic = match reach(accessor, &bucket, &access, Use::Produce)? {
                    Ok(topic) => topic,
                    Err(error) => return Ok((Err(error),)),
                };
                let puts = vec![put(&topic, key, Some(value), None)];
                Ok((access.append(puts).await.map(drop).map_err(refused),))
            })
        },
    )?;
    on_bucket(
        &mut instance,
        "[method]bucket.delete",
        access,
        Use::Produce,
        |access, topic, key: String| async move {
            remove(&access, &topic, vec![key]).await.map_err(refused)
        },
    )?;
    on_bucket(
        &mut instance,
        "[method]bucket.exists",
        access,
        Use::Read,
        |access, topic, key: String| async move {
            let value = value(&access, &topic, &key).await;
            value.map(|value| value.is_some()).map_err(refused)
        },
    )?;
    // A page of the keys that hold a value, after the cursor: the last key of a full page is the
    // next page's cursor.
    on_bucket(
        &mut instance,
        "[method]bucket.list-keys",
        access,
        Use::Read,
        |access, topic, cursor: Option<String>| async move {
            let keys = access
                .log
                .keys(&access.author, &topic, cursor.as_deref(), PAGE);
            keys.await.map_err(refused).map(|keys| store::KeyResponse {
                cursor: keys.last().filter(|_| keys.len() == PAGE).cloned(),
                keys,
            })
        },
    )
}

/// Defines `atomics`: the CAS, `increment` and `swap`.
fn atomics(linker: &mut Linker<State>, access: &Access) -> wasmtime::Result<()> {
    let mut instance = linker.instance(KEYVALUE_ATOMICS)?;
    instance.resource("cas", ResourceType::host::<Cas>(), drop_held::<Cas>)?;
    let held = access.clone();
    instance.func_wrap_concurrent(
        "[static]cas.new",
        move |accessor: &Accessor<State>, (bucket, key): (Resource<Bucket>, String)| {
            let access = held.clone();
            Box::pin(async move {
                let topic = match reach(accessor, &bucket, &access, Use::Read)? {
                    Ok(topic) => topic,
                    Err(error) => return Ok((Err(error),)),
                };
                let read = match access.newest(&topic, &key).await {
                    Ok(read) => read,
                    Err(error) => return Ok((Err(refused(error)),)),
                };
                let cas = Cas { topic, key, read };
                let cas = accessor.with(|mut store| store.get().table().push(cas))?;
                Ok((Ok(cas),))
            })
        },
    )?;
    instance.func_wrap_concurrent(
        "[method]cas.current",
        |accessor: &Accessor<State>, (cas,): (Resource<Cas>,)| {
            Box::pin(async move {
                accessor.with(|mut store| -> Answer<Option<Vec<u8>>> {
                    let cas = store.get().table().get(&cas)?;
                    Ok((Ok(cas.read.as_ref().and_then(|event| event.value.clone())),))
                })
            })
        },
    )?;
    let held = access.clone();
    instance.func_wrap_concurrent(
        "increment",
        move |accessor: &Accessor<State>, (bucket, key, delta): (Resource<Bucket>, String, i64)| {
            let access = held.clone();
            Box::pin(async move {
                let topic = match reach(accessor, &bucket, &access, Use::Produce)? {
                    Ok(topic) => topic,
                    Err(error) => return Ok((Err(error),)),
                };
                Ok((increment(&access, &topic, key, delta).await,))
            })
        },
    )?;
    let held = access.clone();
    instance.func_wrap_concurrent(
        "swap",
        move |accessor: &Accessor<State>, (cas, value): (Resource<Cas>, Vec<u8>)| {
            let access = held.clone();
            Box::pin(async move {
                let cas = accessor.with(|mut store| store.get().table().delete(cas))?;
                let swapped = swap(&access, cas, value).await;
                let swapped = match swapped {
                    Ok(()) => Ok(()),
                    Err(Swapped::Store(error)) => Err(atomics::CasError::StoreError(error)),
                    Err(Swapped::Changed(cas)) => {
                        let cas = accessor.with(|mut store| store.get().table().push(*cas))?;
                        Err(atomics::CasError::CasFailed(cas))
                    }
                };
                Ok((swapped,))
            })
        },
    )
}

/// Defines `batch`: many keys of a bucket at once.
fn batch(linker: &mut Linker<State>, access: &Access) -> wasmtime::Result<()> {
    let mut instance = linker.instance(KEYVALUE_BATCH)?;
    on_bucket(
        &mut instance,
        "get-many",
        access,
        Use::Read,
        |access, topic, keys: Vec<String>| async move {
            let mut values = Vec::with_capacity(keys.len());
            for key in keys {
                let value = value(&access, &topic, &key).await.map_err(refused)?;
                values.push((key, value));
            }
            Ok(values)
        },
    )?;
    // Every value is appended in one batch.
    on_bucket(
        &mut instance,
        "set-many",
        access,
        Use::Produce,
        |access, topic, key_values: Vec<(String, Vec<u8>)>| async move {
            let puts = key_values.into_iter();
            let puts = puts.map(|(key, value)| put(&topic, key, Some(value), None));
            access
                .append(puts.collect())
                .await
                .map(drop)
                .map_err(refused)
        },
    )?;
    on_bucket(
        &mut instance,
        "delete-many",
        access,
        Use::Produce,
        |access, topic, keys: Vec<String>| async move {
            remove(&access, &topic, keys).await.map_err(refused)
        },
    )
}

/// Defines `name`, a function of a bucket and one parameter, as `run` of the bucket's topic,
/// where `access`'s grant lets the importer use the topic as `how`.
fn on_bucket<A, R, F, Run>(
    instance: &mut LinkerInstance<'_, State>,
    name: &str,
    access: &Access,
    how: Use,
    run: F,
) -> wasmtime::Result<()>
where
    A: Send + 'static,
    (Resource<Bucket>, A): ComponentNamedList + Lift + 'static,
    (Result<R, store::Error>,): ComponentNamedList + Lower + 'static,
    F: Fn(Access, Topic, A) -> Run + Send + Sync + 'static,
    Run: Future<Output = Result<R, store::Error>> + Send + 'static,
{
    let (access, run) = (access.clone(), Arc::new(run));
    instance.func_wrap_concurrent(
        name,
        move |accessor: &Accessor<State>, (bucket, argument): (Resource<Bucket>, A)| {
            let (access, run) = (access.clone(), run.clone());
            Box::pin(async move {
                let topic = match reach(accessor, &bucket, &access, how)? {
                    Ok(topic) => topic,
                    Err(error) => return Ok((Err(error),)),
                };
                Ok((run(access, topic, argument).await,))
            })
        },
    )
}

/// Returns the topic of `bucket`, where `access`'s grant lets the importer use it as `how`.
fn reach(
    accessor: &Accessor<State>,
    bucket: &Resource<Bucket>,
    access: &Access,
    how: Use,
) -> wasmtime::Result<Result<Topic, store::Error>> {
    let topic = accessor.with(|mut store| -> wasmtime::Result<Topic> {
        Ok(store.get().table().get(bucket)?.topic.clone())
    })?;
    if access.uses(&topic, how) {
        Ok(Ok(topic))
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

/// Returns a put of `value` at `key` of `topic`: of no key where `key` is empty.
fn put(topic: &Topic, key: String, value: Option<Vec<u8>>, when: Option<When>) -> Put {
    Put {
        topic: topic.clone(),
        key: Some(key).filter(|key| !key.is_empty()),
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
            Some(locket::encode(&sum)),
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
