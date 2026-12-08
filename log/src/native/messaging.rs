//! `locket:messaging` over the log: a message sent on a topic is an event appended to it with no
//! key, and a message handed to a consumer is an event, its key, offset, author, host and time
//! its metadata.

use kernel::State;
use locket::declaration::Use;
use locket::interface::MESSAGING_PRODUCER;
use wasmtime::component::{Accessor, Linker, Resource, ResourceTable};

use super::bindings::locket::messaging::{producer, types};
use super::{Access, Table};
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

/// Defines `send` for the importer `access` names: it appends each message as the importer's,
/// where its grant lets it produce the topic.
pub(crate) fn send(linker: &mut Linker<State>, access: Access) -> wasmtime::Result<()> {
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

impl types::Host for ResourceTable {}

impl types::HostClient for ResourceTable {
    fn drop(&mut self, client: Resource<Client>) -> wasmtime::Result<()> {
        self.delete(client)?;
        Ok(())
    }
}

impl types::HostClientWithStore<State> for Table {
    async fn connect(
        accessor: &Accessor<State, Self>,
        _: String,
    ) -> wasmtime::Result<Result<Resource<Client>, types::Error>> {
        Ok(Ok(accessor.with(|mut table| table.get().push(Client))?))
    }

    async fn disconnect(
        _: &Accessor<State, Self>,
        _: Resource<Client>,
    ) -> wasmtime::Result<Result<(), types::Error>> {
        Ok(Ok(()))
    }
}

impl types::HostMessage for ResourceTable {
    fn new(&mut self, data: Vec<u8>) -> wasmtime::Result<Resource<Message>> {
        let message = Message {
            data,
            ..Message::default()
        };
        Ok(self.push(message)?)
    }

    fn topic(&mut self, message: Resource<Message>) -> wasmtime::Result<Option<String>> {
        Ok(self.get(&message)?.topic.clone())
    }

    fn content_type(&mut self, message: Resource<Message>) -> wasmtime::Result<Option<String>> {
        Ok(self.get(&message)?.content_type.clone())
    }

    fn set_content_type(
        &mut self,
        message: Resource<Message>,
        content_type: String,
    ) -> wasmtime::Result<()> {
        self.get_mut(&message)?.content_type = Some(content_type);
        Ok(())
    }

    fn data(&mut self, message: Resource<Message>) -> wasmtime::Result<Vec<u8>> {
        Ok(self.get(&message)?.data.clone())
    }

    fn set_data(&mut self, message: Resource<Message>, data: Vec<u8>) -> wasmtime::Result<()> {
        self.get_mut(&message)?.data = data;
        Ok(())
    }

    fn metadata(
        &mut self,
        message: Resource<Message>,
    ) -> wasmtime::Result<Option<Vec<(String, String)>>> {
        Ok(self.get(&message)?.metadata.clone())
    }

    fn add_metadata(
        &mut self,
        message: Resource<Message>,
        key: String,
        value: String,
    ) -> wasmtime::Result<()> {
        let metadata = &mut self.get_mut(&message)?.metadata;
        let metadata = metadata.get_or_insert_default();
        metadata.retain(|(other, _)| *other != key);
        metadata.push((key, value));
        Ok(())
    }

    fn set_metadata(
        &mut self,
        message: Resource<Message>,
        metadata: Vec<(String, String)>,
    ) -> wasmtime::Result<()> {
        self.get_mut(&message)?.metadata = Some(metadata);
        Ok(())
    }

    fn remove_metadata(&mut self, message: Resource<Message>, key: String) -> wasmtime::Result<()> {
        if let Some(metadata) = &mut self.get_mut(&message)?.metadata {
            metadata.retain(|(other, _)| *other != key);
        }
        Ok(())
    }

    fn drop(&mut self, message: Resource<Message>) -> wasmtime::Result<()> {
        self.delete(message)?;
        Ok(())
    }
}

impl producer::Host for ResourceTable {}

impl producer::HostWithStore<State> for Table {
    /// Is defined again for each importer ([`send`]).
    async fn send(
        _: &Accessor<State, Self>,
        _: Resource<Client>,
        _: String,
        _: Resource<Message>,
    ) -> wasmtime::Result<Result<(), types::Error>> {
        Ok(Err(types::Error::Other(
            "not linked for an importer".into(),
        )))
    }
}
