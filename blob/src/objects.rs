//! [`Objects`]: the containers one component is granted, each a topic of the log whose events
//! name blobs of the host's store.

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use bytes::Bytes;
use futures::Stream;
use log::{Event, Log, Put, When};
use schema::blob::Object;
use schema::declaration::{Declaration, Mode};
use schema::{Name, Placement, Principal, Topic, native};
use tokio::io::AsyncRead;
use tokio::sync::oneshot;

use crate::{Error, Shared};

/// The keys one request to the log asks for at most.
const PAGE: usize = 1024;

/// What one component reaches through `locket:blobstore`: the containers its grant states, read
/// and written as that component's principal.
#[derive(Debug, Clone)]
pub(crate) struct Objects {
    pub(crate) shared: Arc<Shared>,
    /// The log as the component reaches it: the author of what it appends, and the reader of
    /// what it reads.
    pub(crate) log: Log,
    /// The containers it is granted, and how.
    pub(crate) grants: Arc<BTreeMap<Topic, Mode>>,
}

impl Objects {
    /// Returns the topic of `container`, where the grant lets the component use it so.
    pub(crate) fn granted(&self, container: &str, need: Mode) -> Result<Topic, Error> {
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
    ) -> Result<impl AsyncRead + Send + 'static, Error> {
        let topic = self.granted(container, Mode::Read)?;
        let (event, object) = self.object(&topic, name).await?;
        let providers = self.shared.providers(Some(&event.author));
        let span = span(start, end, object.size);
        self.shared
            .store
            .reader(object.hash, &providers, span)
            .await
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
    ) -> Result<(), Error> {
        let topic = self.granted(container, Mode::Write)?;
        let object = self.shared.store.add(content, incomplete).await?;
        self.append(vec![put(topic, name, Some(&object))]).await
    }

    /// Returns the names of the objects of `container`.
    pub(crate) async fn names(&self, container: &str) -> Result<Vec<String>, Error> {
        let topic = self.granted(container, Mode::Read)?;
        self.keys(&topic).await
    }

    /// Removes the objects `names` of `container`.
    pub(crate) async fn delete(&self, container: &str, names: Vec<String>) -> Result<(), Error> {
        let topic = self.granted(container, Mode::Write)?;
        let puts = names.into_iter().map(|name| put(topic.clone(), name, None));
        self.append(puts.collect()).await
    }

    /// Removes every object of `container`.
    pub(crate) async fn clear(&self, container: &str) -> Result<(), Error> {
        let topic = self.granted(container, Mode::Write)?;
        let names = self.keys(&topic).await?;
        self.delete(container, names).await
    }

    /// Returns whether `container` holds the object `name`.
    pub(crate) async fn has(&self, container: &str, name: &str) -> Result<bool, Error> {
        let topic = self.granted(container, Mode::Read)?;
        Ok(self.newest(&topic, name).await?.is_some())
    }

    /// Returns the time the object `name` of `container` was written, in seconds since the Unix
    /// epoch, and its size.
    pub(crate) async fn info(&self, container: &str, name: &str) -> Result<(u64, u64), Error> {
        let topic = self.granted(container, Mode::Read)?;
        let (event, object) = self.object(&topic, name).await?;
        Ok((seconds(&event), object.size))
    }

    /// Binds the object `to` to the blob of the object `from`, each a container and a name.
    pub(crate) async fn copy(&self, from: (&str, &str), to: (&str, String)) -> Result<(), Error> {
        let source = self.granted(from.0, Mode::Read)?;
        let target = self.granted(to.0, Mode::Write)?;
        let (_, object) = self.object(&source, from.1).await?;
        self.append(vec![put(target, to.1, Some(&object))]).await
    }

    /// Binds the object `to` to the blob of the object `from`, and removes `from`, where `from`
    /// has not changed since it was read.
    pub(crate) async fn rename(&self, from: (&str, &str), to: (&str, String)) -> Result<(), Error> {
        let source = self.granted(from.0, Mode::Write)?;
        let target = self.granted(to.0, Mode::Write)?;
        let (event, object) = self.object(&source, from.1).await?;
        let removal = put(source.clone(), from.1.to_owned(), None).when(When::At(event.offset));
        let moved = self.append(vec![removal, put(target, to.1, Some(&object))]);
        match moved.await {
            Err(Error::Log(log::Error::Conflict { .. })) => Err(Error::Changed {
                container: source,
                name: from.1.to_owned(),
            }),
            moved => moved,
        }
    }

    /// Returns the event that binds the object `name` of `topic`, and its object.
    async fn object(&self, topic: &Topic, name: &str) -> Result<(Event, Object), Error> {
        let found = self.newest(topic, name).await?;
        found.ok_or_else(|| Error::NoObject {
            container: topic.clone(),
            name: name.to_owned(),
        })
    }

    /// Returns the event that binds the object `name` of `topic`, and its object, where one does.
    async fn newest(&self, topic: &Topic, name: &str) -> Result<Option<(Event, Object)>, Error> {
        let Some(event) = self.log.get(topic, name).await.map_err(Error::Log)? else {
            return Ok(None);
        };
        let Some(value) = &event.value else {
            return Ok(None);
        };
        let object = schema::decode::<Object>(value).map_err(Error::Decode)?;
        Ok(Some((event, object)))
    }

    /// Returns the keys of `topic` that hold a value.
    async fn keys(&self, topic: &Topic) -> Result<Vec<String>, Error> {
        let mut keys: Vec<String> = Vec::new();
        loop {
            let after = keys.last().map(String::as_str);
            let page = self
                .log
                .keys(topic, after, PAGE)
                .await
                .map_err(Error::Log)?;
            let done = page.len() < PAGE;
            keys.extend(page);
            if done {
                return Ok(keys);
            }
        }
    }

    /// Appends `puts` as the component's, every one or none.
    async fn append(&self, puts: Vec<Put>) -> Result<(), Error> {
        if puts.is_empty() {
            return Ok(());
        }
        self.log.append(puts).await.map(drop).map_err(Error::Log)
    }
}

/// Returns the topic of `container`, where `grants` let it be used as `need` states: a container
/// granted `Write` is also read.
pub(crate) fn granted(
    grants: &BTreeMap<Topic, Mode>,
    container: &str,
    need: Mode,
) -> Result<Topic, Error> {
    match (grants.get_key_value(container), need) {
        (None, _) => Err(Error::NotGranted(container.to_owned())),
        (Some((_, Mode::Read)), Mode::Write) => Err(Error::ReadOnly(container.to_owned())),
        (Some((topic, _)), _) => Ok(topic.clone()),
    }
}

/// Returns the offset and the length of the bytes from `start` to `end` inclusive of `size`
/// bytes.
pub(crate) fn span(start: u64, end: u64, size: u64) -> (u64, u64) {
    let start = start.min(size);
    (start, end.saturating_add(1).min(size).saturating_sub(start))
}

/// Returns the kernels to pull a blob from: that of `first` where named, then that of each store
/// host of `declaration`, each once; none but `first` without a declaration.
pub(crate) fn providers(
    declaration: Option<&Declaration>,
    first: Option<&Principal>,
) -> Vec<Principal> {
    let stores = declaration.map(Declaration::objects).unwrap_or_default();
    let stores = stores.into_iter().filter_map(|host| {
        let host: Name = host.parse().ok()?;
        Some(Principal::Component(Placement {
            component: Name::from_static(native::BLOB),
            host,
        }))
    });
    let mut providers: Vec<Principal> = Vec::new();
    for provider in first.cloned().into_iter().chain(stores) {
        if !providers.iter().any(|held| held.vouches(&provider)) {
            providers.push(provider);
        }
    }
    providers
}

/// Returns the event that binds the object `name` of `topic` to `object`, or removes it.
fn put(topic: Topic, name: String, object: Option<&Object>) -> Put {
    Put {
        topic,
        key: name,
        value: object.map(schema::encode),
        when: None,
    }
}

/// Returns the time of `event` in seconds since the Unix epoch.
fn seconds(event: &Event) -> u64 {
    event.time / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: Topic = Topic::from_static("app:files@1");
    const SHELF: Topic = Topic::from_static("app:shelf@1");

    // A container is used only as its grant states, and one granted to write is also read.
    #[test]
    fn a_container_is_used_only_as_granted() {
        let grants = BTreeMap::from([(FILES, Mode::Write), (SHELF, Mode::Read)]);
        assert!(matches!(granted(&grants, &FILES, Mode::Write), Ok(topic) if topic == FILES));
        assert!(matches!(granted(&grants, &FILES, Mode::Read), Ok(topic) if topic == FILES));
        assert!(matches!(granted(&grants, &SHELF, Mode::Read), Ok(topic) if topic == SHELF));
        assert!(matches!(
            granted(&grants, &SHELF, Mode::Write),
            Err(Error::ReadOnly(_))
        ));
        assert!(matches!(
            granted(&grants, "app:other@1", Mode::Read),
            Err(Error::NotGranted(_))
        ));
        assert!(matches!(
            granted(&grants, "no topic", Mode::Read),
            Err(Error::NotGranted(_))
        ));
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
