//! `locket:messaging` over the log, as bindgen links it for one importer: a message sent on a
//! topic is an event appended to it with the empty key, and a message handed to a consumer is an
//! event, its key, offset, author, author's host and time its metadata ([`received`]).

use super::bindings::locket::messaging::types::{self, Metadata};
use super::{Client, Message};
use schema::Topic;
use schema::declaration::Use;
use wasmtime::component::{Accessor, Resource};

use super::bindings::locket::messaging::producer;
use super::{Context, Served, View};
use crate::{Error, Event, Put};

/// What a function of `locket:messaging` answers: a value, or the package's `error`.
type Answer<T> = wasmtime::Result<Result<T, types::Error>>;

/// Returns `event`, whose value is `data`, as a message received on its topic: its author is
/// the component that appended it, and its host the component's, or the principal where it is
/// no component.
pub(crate) fn received(event: &Event, data: Vec<u8>) -> Message {
    let placement = event.author.placement();
    let author = placement.map_or_else(|| event.author.to_string(), |at| at.component.to_string());
    let mut metadata = vec![
        ("key".to_owned(), event.key.clone()),
        ("offset".to_owned(), event.offset.to_string()),
        ("author".to_owned(), author),
        ("time".to_owned(), event.time.to_string()),
    ];
    if let Some(placement) = placement {
        metadata.push(("host".to_owned(), placement.host.to_string()));
    }
    Message {
        topic: Some(event.topic.to_string()),
        data,
        content_type: None,
        metadata: Some(metadata),
    }
}

impl types::Host for View<'_> {}

impl types::HostClient for View<'_> {
    fn drop(&mut self, client: Resource<Client>) -> wasmtime::Result<()> {
        self.table.delete(client)?;
        Ok(())
    }
}

impl<T> types::HostClientWithStore<T> for Served {
    async fn connect(accessor: &Accessor<T, Self>, _: String) -> Answer<Resource<Client>> {
        let client = accessor.with(|mut access| access.get().table.push(Client))?;
        Ok(Ok(client))
    }

    async fn disconnect(_: &Accessor<T, Self>, _: Resource<Client>) -> Answer<()> {
        Ok(Ok(()))
    }
}

impl types::HostMessage for View<'_> {
    fn new(&mut self, data: Vec<u8>) -> wasmtime::Result<Resource<Message>> {
        let message = Message {
            data,
            ..Message::default()
        };
        Ok(self.table.push(message)?)
    }

    fn topic(&mut self, this: Resource<Message>) -> wasmtime::Result<Option<String>> {
        Ok(self.table.get(&this)?.topic.clone())
    }

    fn content_type(&mut self, this: Resource<Message>) -> wasmtime::Result<Option<String>> {
        Ok(self.table.get(&this)?.content_type.clone())
    }

    fn set_content_type(
        &mut self,
        this: Resource<Message>,
        content_type: String,
    ) -> wasmtime::Result<()> {
        self.table.get_mut(&this)?.content_type = Some(content_type);
        Ok(())
    }

    fn data(&mut self, this: Resource<Message>) -> wasmtime::Result<Vec<u8>> {
        Ok(self.table.get(&this)?.data.clone())
    }

    fn set_data(&mut self, this: Resource<Message>, data: Vec<u8>) -> wasmtime::Result<()> {
        self.table.get_mut(&this)?.data = data;
        Ok(())
    }

    fn metadata(&mut self, this: Resource<Message>) -> wasmtime::Result<Option<Metadata>> {
        Ok(self.table.get(&this)?.metadata.clone())
    }

    fn add_metadata(
        &mut self,
        this: Resource<Message>,
        key: String,
        value: String,
    ) -> wasmtime::Result<()> {
        let metadata = &mut self.table.get_mut(&this)?.metadata;
        let metadata = metadata.get_or_insert_default();
        metadata.retain(|(other, _)| *other != key);
        metadata.push((key, value));
        Ok(())
    }

    fn set_metadata(
        &mut self,
        this: Resource<Message>,
        metadata: Metadata,
    ) -> wasmtime::Result<()> {
        self.table.get_mut(&this)?.metadata = Some(metadata);
        Ok(())
    }

    fn remove_metadata(&mut self, this: Resource<Message>, key: String) -> wasmtime::Result<()> {
        if let Some(metadata) = &mut self.table.get_mut(&this)?.metadata {
            metadata.retain(|(other, _)| *other != key);
        }
        Ok(())
    }

    fn drop(&mut self, message: Resource<Message>) -> wasmtime::Result<()> {
        self.table.delete(message)?;
        Ok(())
    }
}

impl producer::Host for View<'_> {}

impl<T> producer::HostWithStore<T> for Served {
    /// Appends the message's data to `topic` as the importer's, where its grant lets it produce
    /// the topic.
    async fn send(
        accessor: &Accessor<T, Self>,
        _: Resource<Client>,
        topic: String,
        message: Resource<Message>,
    ) -> Answer<()> {
        let (access, message) = accessor.with(|mut access| -> wasmtime::Result<_> {
            let view = access.get();
            Ok((view.access.clone(), view.table.delete(message)?))
        })?;
        Ok(publish(&access, &topic, message.data).await)
    }
}

/// Appends `data` to `topic` as the importer's.
async fn publish(access: &Context, topic: &str, data: Vec<u8>) -> Result<(), types::Error> {
    let denied = || types::Error::PermissionDenied(format!("`{topic}` is not granted"));
    let Ok(topic) = topic.parse::<Topic>() else {
        return Err(types::Error::Other(format!("invalid topic `{topic}`")));
    };
    if !access.uses(&topic, Use::Produce) {
        return Err(denied());
    }
    let put = Put {
        topic,
        key: String::new(),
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
