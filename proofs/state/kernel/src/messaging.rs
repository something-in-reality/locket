//! `locket:messaging` over the [`Log`](crate::Log): a message sent on a topic is an event
//! appended to it, without a key.

use wasmtime::component::{Accessor, Resource};

use crate::bindings::locket::messaging::{producer, types};
use crate::log::Event;
use crate::{Kernel, State};

/// A connection to the log.
pub struct Client;

/// A message: the topic it was received on, its data, and what describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub topic: Option<String>,
    pub data: Vec<u8>,
    pub content_type: Option<String>,
    pub metadata: Option<Vec<(String, String)>>,
}

impl Message {
    /// Returns `event` as a message received on `topic`.
    pub fn received(topic: String, event: Event) -> Message {
        Message {
            topic: Some(topic),
            data: event.value.unwrap_or_default(),
            content_type: event.content_type,
            metadata: event.metadata,
        }
    }
}

impl From<Message> for Event {
    fn from(message: Message) -> Event {
        Event {
            key: None,
            value: Some(message.data),
            content_type: message.content_type,
            metadata: message.metadata,
        }
    }
}

impl types::Host for State {}

impl types::HostClient for State {
    fn drop(&mut self, client: Resource<Client>) -> wasmtime::Result<()> {
        self.table.delete(client)?;
        Ok(())
    }
}

impl types::HostClientWithStore<State> for Kernel {
    async fn connect(
        accessor: &Accessor<State, Self>,
        _name: String,
    ) -> wasmtime::Result<Result<Resource<Client>, types::Error>> {
        Ok(Ok(
            accessor.with(|mut access| access.get().table.push(Client))?
        ))
    }

    async fn disconnect(
        _accessor: &Accessor<State, Self>,
        _client: Resource<Client>,
    ) -> wasmtime::Result<Result<(), types::Error>> {
        Ok(Ok(()))
    }
}

impl types::HostMessage for State {
    fn new(&mut self, data: Vec<u8>) -> wasmtime::Result<Resource<Message>> {
        let message = Message {
            data,
            ..Message::default()
        };
        Ok(self.table.push(message)?)
    }

    fn topic(&mut self, message: Resource<Message>) -> wasmtime::Result<Option<String>> {
        Ok(self.table.get(&message)?.topic.clone())
    }

    fn content_type(&mut self, message: Resource<Message>) -> wasmtime::Result<Option<String>> {
        Ok(self.table.get(&message)?.content_type.clone())
    }

    fn set_content_type(
        &mut self,
        message: Resource<Message>,
        content_type: String,
    ) -> wasmtime::Result<()> {
        self.table.get_mut(&message)?.content_type = Some(content_type);
        Ok(())
    }

    fn data(&mut self, message: Resource<Message>) -> wasmtime::Result<Vec<u8>> {
        Ok(self.table.get(&message)?.data.clone())
    }

    fn set_data(&mut self, message: Resource<Message>, data: Vec<u8>) -> wasmtime::Result<()> {
        self.table.get_mut(&message)?.data = data;
        Ok(())
    }

    fn metadata(
        &mut self,
        message: Resource<Message>,
    ) -> wasmtime::Result<Option<Vec<(String, String)>>> {
        Ok(self.table.get(&message)?.metadata.clone())
    }

    fn add_metadata(
        &mut self,
        message: Resource<Message>,
        key: String,
        value: String,
    ) -> wasmtime::Result<()> {
        let metadata = self
            .table
            .get_mut(&message)?
            .metadata
            .get_or_insert_default();
        metadata.retain(|(other, _)| *other != key);
        metadata.push((key, value));
        Ok(())
    }

    fn set_metadata(
        &mut self,
        message: Resource<Message>,
        metadata: Vec<(String, String)>,
    ) -> wasmtime::Result<()> {
        self.table.get_mut(&message)?.metadata = Some(metadata);
        Ok(())
    }

    fn remove_metadata(&mut self, message: Resource<Message>, key: String) -> wasmtime::Result<()> {
        if let Some(metadata) = &mut self.table.get_mut(&message)?.metadata {
            metadata.retain(|(other, _)| *other != key);
        }
        Ok(())
    }

    fn drop(&mut self, message: Resource<Message>) -> wasmtime::Result<()> {
        self.table.delete(message)?;
        Ok(())
    }
}

impl producer::Host for State {}

impl producer::HostWithStore<State> for Kernel {
    async fn send(
        accessor: &Accessor<State, Self>,
        _client: Resource<Client>,
        topic: String,
        message: Resource<Message>,
    ) -> wasmtime::Result<Result<(), types::Error>> {
        let (log, message) = accessor.with(|mut access| {
            let state = access.get();
            wasmtime::Result::<_>::Ok((state.log.clone(), state.table.delete(message)?))
        })?;
        let appended = log.append(&topic, message.into(), None).await;
        Ok(appended
            .map(drop)
            .map_err(|error| types::Error::Other(error.to_string())))
    }
}
