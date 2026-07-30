//! wasi:messaging host-side: the message resource the guest reads, and the producer whose
//! every `send` is checked against the topic grant.

use wasmtime::component::Resource;

use super::{Effect, Sink, State, wit_producer, wit_types};

/// Whether `topic` is the platform's own. The deploy plane's four topics carry the facts
/// every member converges on, so no app grant reaches them however the manifest is written
/// — the gate refuses them by name, ahead of the grant it would otherwise consult.
fn reserved(topic: &str) -> bool {
    protocol::TOPICS.contains(&topic)
}

/// One event's message, host-owned. The guest reads it through the wasi:messaging `message`
/// resource.
pub struct HostMessage {
    pub(crate) topic: Option<String>,
    pub(crate) content_type: Option<String>,
    pub(crate) data: Vec<u8>,
    pub(crate) metadata: Vec<(String, String)>,
}

/// The guest's handle to the log — the connection is the host's, so it carries nothing.
pub struct HostClient;

impl wit_types::Host for State {}

impl wit_types::HostMessage for State {
    async fn new(&mut self, data: Vec<u8>) -> Resource<HostMessage> {
        self.table
            .push(HostMessage {
                topic: None,
                content_type: None,
                data,
                metadata: Vec::new(),
            })
            .expect("resource table push")
    }
    async fn topic(&mut self, this: Resource<HostMessage>) -> Option<String> {
        self.table.get(&this).expect("message handle").topic.clone()
    }
    async fn content_type(&mut self, this: Resource<HostMessage>) -> Option<String> {
        self.table
            .get(&this)
            .expect("message handle")
            .content_type
            .clone()
    }
    async fn set_content_type(&mut self, this: Resource<HostMessage>, ct: String) {
        self.table
            .get_mut(&this)
            .expect("message handle")
            .content_type = Some(ct);
    }
    async fn data(&mut self, this: Resource<HostMessage>) -> Vec<u8> {
        self.table.get(&this).expect("message handle").data.clone()
    }
    async fn set_data(&mut self, this: Resource<HostMessage>, data: Vec<u8>) {
        self.table.get_mut(&this).expect("message handle").data = data;
    }
    async fn metadata(&mut self, this: Resource<HostMessage>) -> Option<Vec<(String, String)>> {
        let m = &self.table.get(&this).expect("message handle").metadata;
        if m.is_empty() { None } else { Some(m.clone()) }
    }
    async fn add_metadata(&mut self, this: Resource<HostMessage>, key: String, value: String) {
        // The WIT contract is overwrite-on-same-key (types.wit), not append.
        let meta = &mut self.table.get_mut(&this).expect("message handle").metadata;
        meta.retain(|(k, _)| *k != key);
        meta.push((key, value));
    }
    async fn set_metadata(&mut self, this: Resource<HostMessage>, meta: Vec<(String, String)>) {
        self.table.get_mut(&this).expect("message handle").metadata = meta;
    }
    async fn remove_metadata(&mut self, this: Resource<HostMessage>, key: String) {
        self.table
            .get_mut(&this)
            .expect("message handle")
            .metadata
            .retain(|(k, _)| *k != key);
    }
    async fn drop(&mut self, this: Resource<HostMessage>) -> wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

impl wit_types::HostClient for State {
    async fn connect(&mut self, _name: String) -> Result<Resource<HostClient>, wit_types::Error> {
        // The host holds the one connection; the name is the medium's word, not an address.
        Ok(self.table.push(HostClient).expect("resource table push"))
    }
    async fn disconnect(&mut self, _this: Resource<HostClient>) -> Result<(), wit_types::Error> {
        Ok(())
    }
    async fn drop(&mut self, this: Resource<HostClient>) -> wasmtime::Result<()> {
        self.table.delete(this)?;
        Ok(())
    }
}

impl wit_producer::Host for State {
    /// The one write path out of a component: granted per topic by the lock's facts,
    /// refused by name otherwise.
    async fn send(
        &mut self,
        _c: Resource<HostClient>,
        topic: String,
        message: Resource<HostMessage>,
    ) -> Result<(), wit_types::Error> {
        if reserved(&topic) {
            return Err(wit_types::Error::PermissionDenied(format!(
                "topic `{topic}` is the platform's own — an app produces its own topics, \
                 never the deploy plane's"
            )));
        }
        if !self.produce.contains(&topic) {
            return Err(wit_types::Error::PermissionDenied(format!(
                "topic `{topic}` is not granted — the manifest names what this app produces"
            )));
        }
        let (data, content_type) = {
            let m = self.table.get(&message).expect("message handle");
            (m.data.clone(), m.content_type.clone())
        };
        match &self.sink {
            Sink::Log(log) => log
                .publish_raw(&topic, data, content_type.as_deref())
                .await
                .map_err(|e| wit_types::Error::Other(format!("{e:#}"))),
            Sink::Tape(_) => {
                self.sink.record(Effect::Produce {
                    topic,
                    content_type,
                    payload: data,
                });
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The platform's topic names are reserved at the guest gate: `produce =
    /// ["closure"]` in a manifest is a grant nothing honours, so an app cannot
    /// publish where the plane's own facts live.
    #[test]
    fn the_platform_topics_are_reserved_against_every_app_grant() {
        for topic in protocol::TOPICS {
            assert!(reserved(topic), "`{topic}` is the platform's");
        }
        assert!(!reserved("totals"));
        assert!(!reserved("closures"));
    }
}
