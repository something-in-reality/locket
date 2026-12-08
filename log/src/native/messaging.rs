//! `locket:messaging` over the log, defined for one importer: a message sent on a topic is an
//! event appended to it with no key, and a message handed to a consumer is an event, its key,
//! offset, author, host and time its metadata.

use kernel::State;
use locket::declaration::Use;
use locket::interface::{MESSAGING_PRODUCER, MESSAGING_TYPES};
use wasmtime::StoreContextMut;
use wasmtime::component::{Accessor, Linker, Resource, ResourceTable, ResourceType};

use super::bindings::locket::messaging::types;
use super::{Access, drop_held};
use crate::{Error, Event, Put, Topic};

/// A connection to the log, the one service a client connects to whatever its name.
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Client;

/// A message: the topic it was received on, its data, and what describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Message {
    topic: Option<String>,
    data: Vec<u8>,
    content_type: Option<String>,
    metadata: Option<Vec<(String, String)>>,
}

impl Message {
    /// Returns `event`, whose value is `data`, as a message received on its topic.
    pub(crate) fn received(event: &Event, data: Vec<u8>) -> Message {
        let mut metadata = Vec::with_capacity(5);
        if let Some(key) = &event.key {
            metadata.push(("key".to_owned(), key.clone()));
        }
        metadata.extend([
            ("offset".to_owned(), event.offset.to_string()),
            ("author".to_owned(), event.author.clone()),
            ("host".to_owned(), event.host.clone()),
            ("time".to_owned(), event.time.to_string()),
        ]);
        Message {
            topic: Some(event.topic.to_string()),
            data,
            content_type: None,
            metadata: Some(metadata),
        }
    }
}

/// What a function of `locket:messaging` answers: a value, or the package's `error`.
type Answer<T> = wasmtime::Result<(Result<T, types::Error>,)>;

/// Defines `types` and `producer` in `linker`, every message sent appended as the importer's
/// where `access`'s grant lets it produce the topic.
///
/// # Errors
///
/// Returns wasmtime's error where an interface is defined already.
pub(crate) fn define(linker: &mut Linker<State>, access: &Access) -> wasmtime::Result<()> {
    types(linker)?;
    let access = access.clone();
    linker.instance(MESSAGING_PRODUCER)?.func_wrap_concurrent(
        "send",
        move |accessor: &Accessor<State>,
              (_, topic, message): (Resource<Client>, String, Resource<Message>)| {
            let access = access.clone();
            Box::pin(async move {
                let message = accessor.with(|mut store| store.get().table().delete(message))?;
                Ok((publish(&access, &topic, message.data).await,))
            })
        },
    )
}

/// Defines `types`: the client, and the message as a value the instance holds.
fn types(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    let mut instance = linker.instance(MESSAGING_TYPES)?;
    instance.resource(
        "client",
        ResourceType::host::<Client>(),
        drop_held::<Client>,
    )?;
    instance.resource(
        "message",
        ResourceType::host::<Message>(),
        drop_held::<Message>,
    )?;
    instance.func_wrap_concurrent(
        "[static]client.connect",
        |accessor: &Accessor<State>, (_,): (String,)| {
            Box::pin(async move {
                let client = accessor.with(|mut store| store.get().table().push(Client))?;
                Ok((Ok(client),)) as Answer<Resource<Client>>
            })
        },
    )?;
    instance.func_wrap_concurrent(
        "[method]client.disconnect",
        |_: &Accessor<State>, (_,): (Resource<Client>,)| {
            Box::pin(async { Ok((Ok(()),)) as Answer<()> })
        },
    )?;
    instance.func_wrap(
        "[constructor]message",
        |mut store: StoreContextMut<'_, State>, (data,): (Vec<u8>,)| {
            let message = Message {
                data,
                ..Message::default()
            };
            Ok((store.data_mut().table().push(message)?,))
        },
    )?;
    instance.func_wrap(
        "[method]message.topic",
        |mut store: StoreContextMut<'_, State>, (this,): (Resource<Message>,)| {
            Ok((held(store.data_mut().table(), &this)?.topic.clone(),))
        },
    )?;
    instance.func_wrap(
        "[method]message.content-type",
        |mut store: StoreContextMut<'_, State>, (this,): (Resource<Message>,)| {
            Ok((held(store.data_mut().table(), &this)?.content_type.clone(),))
        },
    )?;
    instance.func_wrap(
        "[method]message.set-content-type",
        |mut store: StoreContextMut<'_, State>,
         (this, content_type): (Resource<Message>, String)| {
            held(store.data_mut().table(), &this)?.content_type = Some(content_type);
            Ok(())
        },
    )?;
    instance.func_wrap(
        "[method]message.data",
        |mut store: StoreContextMut<'_, State>, (this,): (Resource<Message>,)| {
            Ok((held(store.data_mut().table(), &this)?.data.clone(),))
        },
    )?;
    instance.func_wrap(
        "[method]message.set-data",
        |mut store: StoreContextMut<'_, State>, (this, data): (Resource<Message>, Vec<u8>)| {
            held(store.data_mut().table(), &this)?.data = data;
            Ok(())
        },
    )?;
    instance.func_wrap(
        "[method]message.metadata",
        |mut store: StoreContextMut<'_, State>, (this,): (Resource<Message>,)| {
            Ok((held(store.data_mut().table(), &this)?.metadata.clone(),))
        },
    )?;
    instance.func_wrap(
        "[method]message.add-metadata",
        |mut store: StoreContextMut<'_, State>,
         (this, key, value): (Resource<Message>, String, String)| {
            let metadata = &mut held(store.data_mut().table(), &this)?.metadata;
            let metadata = metadata.get_or_insert_default();
            metadata.retain(|(other, _)| *other != key);
            metadata.push((key, value));
            Ok(())
        },
    )?;
    instance.func_wrap(
        "[method]message.set-metadata",
        |mut store: StoreContextMut<'_, State>,
         (this, metadata): (Resource<Message>, Vec<(String, String)>)| {
            held(store.data_mut().table(), &this)?.metadata = Some(metadata);
            Ok(())
        },
    )?;
    instance.func_wrap(
        "[method]message.remove-metadata",
        |mut store: StoreContextMut<'_, State>, (this, key): (Resource<Message>, String)| {
            if let Some(metadata) = &mut held(store.data_mut().table(), &this)?.metadata {
                metadata.retain(|(other, _)| *other != key);
            }
            Ok(())
        },
    )
}

/// Returns the message `this` the instance holds.
fn held<'a>(
    table: &'a mut ResourceTable,
    this: &Resource<Message>,
) -> wasmtime::Result<&'a mut Message> {
    Ok(table.get_mut(this)?)
}

/// Appends `data` to `topic` as the importer's.
async fn publish(access: &Access, topic: &str, data: Vec<u8>) -> Result<(), types::Error> {
    let denied = || types::Error::PermissionDenied(format!("`{topic}` is not granted"));
    let Ok(topic) = topic.parse::<Topic>() else {
        return Err(types::Error::Other(format!("invalid topic `{topic}`")));
    };
    if !access.uses(&topic, Use::Produce) {
        return Err(denied());
    }
    let put = Put {
        topic,
        key: None,
        value: Some(data),
        when: None,
    };
    match access.append(vec![put]).await {
        Ok(_) => Ok(()),
        Err(Error::Refused { .. }) => Err(denied()),
        Err(error) if error.is_transient() => Err(types::Error::Connection(error.to_string())),
        Err(error) => Err(types::Error::Other(error.to_string())),
    }
}
