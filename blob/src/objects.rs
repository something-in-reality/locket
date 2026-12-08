//! [`Objects`]: the containers one component is granted, each a topic of the log whose events
//! name blobs of the host's store.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, SeekFrom};
use std::sync::Arc;

use bytes::Bytes;
use futures::Stream;
use identity::EndpointId;
use iroh_blobs::api::proto::BlobStatus;
use locket::blob::Object;
use locket::declaration::{Declaration, Mode};
use log::{Event, Put, Topic, When};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncSeekExt as _};
use tokio::sync::oneshot;

use crate::Shared;

/// The keys or events one request to the log asks for at most.
pub(crate) const PAGE: usize = 1024;

/// What one component reaches through `locket:blobstore`: the containers its grant states, read
/// and written as that component.
pub(crate) struct Objects {
    pub(crate) shared: Arc<Shared>,
    /// The component: the author of what it appends, and the reader of what it reads.
    pub(crate) author: String,
    /// The containers it is granted, and how.
    pub(crate) grants: BTreeMap<String, Mode>,
}

impl Objects {
    /// Returns the topic of `container`, where the grant lets the component use it so.
    pub(crate) fn granted(&self, container: &str, need: Mode) -> Result<Topic, String> {
        granted(&self.grants, container, need)
    }

    /// Returns the bytes of the object `name` of `container` from `start` to `end` inclusive,
    /// its blob pulled first where the host lacks it.
    pub(crate) async fn read(
        &self,
        container: &str,
        name: &str,
        start: u64,
        end: u64,
    ) -> Result<impl AsyncRead + Send + 'static, String> {
        let topic = self.granted(container, Mode::Read)?;
        let (event, object) = self.object(&topic, name).await?;
        let kernel = self.shared.kernel();
        let declaration = kernel.declaration();
        let providers = declaration.map_or_else(Vec::new, |declaration| {
            providers(&declaration, Some(&event.host))
        });
        let store = kernel.store().map_err(failed)?;
        store.fetch(object.hash, &providers).await.map_err(failed)?;
        let (start, length) = span(start, end, object.size);
        let mut reader = store.blobs().reader(iroh(object.hash));
        reader.seek(SeekFrom::Start(start)).await.map_err(failed)?;
        Ok(reader.take(length))
    }

    /// Adds `content` to the host's store as it arrives and, where it ends, binds the object
    /// `name` of `container` to it, held for a day. Where `incomplete` receives why the content
    /// is incomplete first, the add is dropped, which aborts the store's import, and nothing is
    /// bound.
    pub(crate) async fn write(
        &self,
        container: &str,
        name: String,
        content: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        incomplete: oneshot::Receiver<String>,
    ) -> Result<(), String> {
        let topic = self.granted(container, Mode::Write)?;
        let store = self.shared.kernel().store().map_err(failed)?;
        let add = async { store.blobs().add_stream(content).await.temp_tag().await };
        let added = tokio::select! {
            added = add => added.map_err(failed)?,
            Ok(reason) = incomplete => return Err(reason),
        };
        let size = match store.blobs().status(added.hash()).await.map_err(failed)? {
            BlobStatus::Complete { size } => size,
            BlobStatus::Partial { .. } | BlobStatus::NotFound => {
                return Err("the content is not held whole".to_owned());
            }
        };
        let object = Object {
            hash: locket::Hash(*added.hash().as_bytes()),
            size,
        };
        store.fetch(object.hash, &[]).await.map_err(failed)?;
        self.append(vec![put(topic, name, Some(&object))]).await
    }

    /// Returns the names of the objects of `container`.
    pub(crate) async fn names(&self, container: &str) -> Result<Vec<String>, String> {
        let topic = self.granted(container, Mode::Read)?;
        self.keys(&topic).await
    }

    /// Removes the objects `names` of `container`.
    pub(crate) async fn delete(&self, container: &str, names: Vec<String>) -> Result<(), String> {
        let topic = self.granted(container, Mode::Write)?;
        let puts = names.into_iter().map(|name| put(topic.clone(), name, None));
        self.append(puts.collect()).await
    }

    /// Removes every object of `container`.
    pub(crate) async fn clear(&self, container: &str) -> Result<(), String> {
        let topic = self.granted(container, Mode::Write)?;
        let names = self.keys(&topic).await?;
        self.delete(container, names).await
    }

    /// Returns whether `container` holds the object `name`.
    pub(crate) async fn has(&self, container: &str, name: &str) -> Result<bool, String> {
        let topic = self.granted(container, Mode::Read)?;
        Ok(self.newest(&topic, name).await?.is_some())
    }

    /// Returns the time the object `name` of `container` was written, in seconds since the Unix
    /// epoch, and its size.
    pub(crate) async fn info(&self, container: &str, name: &str) -> Result<(u64, u64), String> {
        let topic = self.granted(container, Mode::Read)?;
        let (event, object) = self.object(&topic, name).await?;
        Ok((seconds(&event), object.size))
    }

    /// Binds the object `to` to the blob of the object `from`, each a container and a name.
    pub(crate) async fn copy(&self, from: (&str, &str), to: (&str, String)) -> Result<(), String> {
        let source = self.granted(from.0, Mode::Read)?;
        let target = self.granted(to.0, Mode::Write)?;
        let (_, object) = self.object(&source, from.1).await?;
        self.append(vec![put(target, to.1, Some(&object))]).await
    }

    /// Binds the object `to` to the blob of the object `from`, and removes `from`, where `from`
    /// has not changed since it was read.
    pub(crate) async fn rename(
        &self,
        from: (&str, &str),
        to: (&str, String),
    ) -> Result<(), String> {
        let source = self.granted(from.0, Mode::Write)?;
        let target = self.granted(to.0, Mode::Write)?;
        let (event, object) = self.object(&source, from.1).await?;
        let removal = Put {
            when: Some(When::At(event.offset)),
            ..put(source, from.1.to_owned(), None)
        };
        self.append(vec![removal, put(target, to.1, Some(&object))])
            .await
    }

    /// Returns the event that binds the object `name` of `topic`, and its object.
    async fn object(&self, topic: &Topic, name: &str) -> Result<(Event, Object), String> {
        let found = self.newest(topic, name).await?;
        found.ok_or_else(|| format!("no object `{name}` in `{topic}`"))
    }

    /// Returns the event that binds the object `name` of `topic`, and its object, where one does.
    async fn newest(&self, topic: &Topic, name: &str) -> Result<Option<(Event, Object)>, String> {
        let event = self.shared.log.get(&self.author, topic, name).await;
        let Some(event) = event.map_err(failed)? else {
            return Ok(None);
        };
        let Some(value) = &event.value else {
            return Ok(None);
        };
        let object = locket::decode::<Object>(value).map_err(failed)?;
        Ok(Some((event, object)))
    }

    /// Returns the keys of `topic` that hold a value.
    async fn keys(&self, topic: &Topic) -> Result<Vec<String>, String> {
        let mut keys: Vec<String> = Vec::new();
        loop {
            let after = keys.last().map(String::as_str);
            let page = self.shared.log.keys(&self.author, topic, after, PAGE).await;
            let page = page.map_err(failed)?;
            let done = page.len() < PAGE;
            keys.extend(page);
            if done {
                return Ok(keys);
            }
        }
    }

    /// Appends `puts` as the component's, every one or none.
    async fn append(&self, puts: Vec<Put>) -> Result<(), String> {
        if puts.is_empty() {
            return Ok(());
        }
        let appended = self.shared.log.append(&self.author, puts).await;
        appended.map(drop).map_err(failed)
    }
}

/// Returns the topic of `container`, where `grants` let it be used as `need` states: a container
/// granted `Write` is also read.
pub(crate) fn granted(
    grants: &BTreeMap<String, Mode>,
    container: &str,
    need: Mode,
) -> Result<Topic, String> {
    match (grants.get(container), need) {
        (None, _) => Err(format!("container `{container}` is not granted")),
        (Some(Mode::Read), Mode::Write) => {
            Err(format!("container `{container}` is granted to read only"))
        }
        (Some(_), _) => container.parse().map_err(failed),
    }
}

/// Returns the offset and the length of the bytes from `start` to `end` inclusive of `size`
/// bytes.
pub(crate) fn span(start: u64, end: u64, size: u64) -> (u64, u64) {
    let start = start.min(size);
    (start, end.saturating_add(1).min(size).saturating_sub(start))
}

/// Returns the endpoints to pull a blob from: the host `first` where named, then each store host
/// of `declaration`.
pub(crate) fn providers(declaration: &Declaration, first: Option<&str>) -> Vec<EndpointId> {
    let mut providers = Vec::new();
    for host in first.into_iter().chain(declaration.stores()) {
        let id = declaration.hosts.get(host);
        let id = id.and_then(|host| EndpointId::from_bytes(&host.id).ok());
        if let Some(id) = id.filter(|id| !providers.contains(id)) {
            providers.push(id);
        }
    }
    providers
}

/// Returns the event that binds the object `name` of `topic` to `object`, or removes it.
fn put(topic: Topic, name: String, object: Option<&Object>) -> Put {
    Put {
        topic,
        key: Some(name),
        value: object.map(locket::encode),
        when: None,
    }
}

/// Returns the time of `event` in seconds since the Unix epoch.
fn seconds(event: &Event) -> u64 {
    event.time / 1000
}

/// Returns whether `store` holds the blob `hash` whole.
pub(crate) async fn held(store: &kernel::Store, hash: locket::Hash) -> bool {
    let status = store.blobs().status(iroh(hash)).await;
    matches!(status, Ok(BlobStatus::Complete { .. }))
}

/// Returns iroh-blobs' hash of `hash`.
fn iroh(hash: locket::Hash) -> iroh_blobs::Hash {
    iroh_blobs::Hash::from_bytes(hash.0)
}

/// Returns the error a guest is answered for `error`.
fn failed(error: impl fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: &str = "app:files@1";

    // A container is used only as its grant states, and one granted to write is also read.
    #[test]
    fn a_container_is_used_only_as_granted() {
        let grants = BTreeMap::from([
            (FILES.to_owned(), Mode::Write),
            ("app:shelf@1".to_owned(), Mode::Read),
            ("no topic".to_owned(), Mode::Write),
        ]);
        let topic = |name: &str| name.parse::<Topic>().expect("a topic");
        assert_eq!(granted(&grants, FILES, Mode::Write), Ok(topic(FILES)));
        assert_eq!(granted(&grants, FILES, Mode::Read), Ok(topic(FILES)));
        assert_eq!(
            granted(&grants, "app:shelf@1", Mode::Read),
            Ok(topic("app:shelf@1"))
        );
        assert!(granted(&grants, "app:shelf@1", Mode::Write).is_err());
        assert!(granted(&grants, "app:other@1", Mode::Read).is_err());
        assert!(granted(&grants, "no topic", Mode::Read).is_err());
    }

    // A range is inclusive, and is cut at the object's end.
    #[test]
    fn a_range_is_inclusive_and_cut_at_the_end() {
        assert_eq!(span(0, 99, 100), (0, 100));
        assert_eq!(span(10, 19, 100), (10, 10));
        assert_eq!(span(90, u64::MAX, 100), (90, 10));
        assert_eq!(span(100, 200, 100), (100, 0));
        assert_eq!(span(300, 400, 100), (100, 0));
        assert_eq!(span(20, 10, 100), (20, 0));
    }
}
