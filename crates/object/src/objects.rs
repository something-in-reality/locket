//! [`Objects`], the containers granted to one component. Each container is a topic of the log
//! whose events name content that a host with the role `object` keeps.

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::Stream;
use log::{Log, Put, Record, Start, When};
use schema::TopicName;
use schema::declaration::Mode;
use schema::log::{Followed, Log as _, Subscription};
use schema::object::Object;
use tokio::io::AsyncRead;
use tokio::sync::oneshot;

use crate::{Error, Shared};

/// How long a request waits for its read of the log before it returns `retry`.
const READ: Duration = Duration::from_secs(10);

/// Returns the result of `read`, a read of the log for a request, if it completes within
/// [`READ`].
///
/// # Errors
///
/// Returns the error of `read`, or [`log::Error::Unavailable`] with the source
/// [`Elapsed`](tokio::time::error::Elapsed) if [`READ`] has passed.
async fn within<T>(read: impl Future<Output = log::Result<T>>) -> Result<T, Error> {
    match tokio::time::timeout(READ, read).await {
        Ok(read) => read.map_err(Error::Log),
        Err(elapsed) => Err(Error::Log(log::Error::Unavailable(Box::new(elapsed)))),
    }
}

/// The objects one component can access through `locket:blobstore`: the containers listed in
/// its grant, read and written as that component's principal.
#[derive(Debug, Clone)]
pub(crate) struct Objects {
    pub(crate) shared: Arc<Shared>,
    /// The log as accessed by the component, which is the author of its appends and the reader of
    /// its reads.
    pub(crate) log: Log,
    /// The containers granted to the component, and the mode of each grant.
    pub(crate) grants: Arc<BTreeMap<TopicName, Mode>>,
}

impl Objects {
    /// Returns the topic of `container`, if the grant allows the component to use it with
    /// `need`.
    pub(crate) fn granted(&self, container: &str, need: Mode) -> Result<TopicName, Error> {
        granted(&self.grants, container, need)
    }

    /// Returns the bytes of the object `name` of `container` from `start` to `end` inclusive.
    pub(crate) async fn read(
        &self,
        container: &str,
        name: &str,
        start: u64,
        end: u64,
    ) -> Result<impl AsyncRead + Send + 'static, Error> {
        let topic = self.granted(container, Mode::Read)?;
        let (_, object) = self.object(&topic, name).await?;
        self.shared
            .read(&object, span(start, end, object.size))
            .await
    }

    /// Stores `content` as it arrives and, if it ends complete, binds the object `name` of
    /// `container` to it. If `incomplete` first receives a reason the content is incomplete,
    /// nothing is stored and nothing is bound.
    pub(crate) async fn write(
        &self,
        container: &str,
        name: String,
        content: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        incomplete: oneshot::Receiver<String>,
    ) -> Result<(), Error> {
        let topic = self.granted(container, Mode::Write)?;
        let object = self.shared.write(content, incomplete).await?;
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

    /// Returns whether `container` contains the object `name`.
    pub(crate) async fn has(&self, container: &str, name: &str) -> Result<bool, Error> {
        let topic = self.granted(container, Mode::Read)?;
        Ok(self.newest(&topic, name).await?.is_some())
    }

    /// Returns the time the object `name` of `container` was written, in seconds since the Unix
    /// epoch, and its size.
    pub(crate) async fn info(&self, container: &str, name: &str) -> Result<(u64, u64), Error> {
        let topic = self.granted(container, Mode::Read)?;
        let (event, object) = self.object(&topic, name).await?;
        Ok((event.time / 1000, object.size))
    }

    /// Binds the object `to` to the content of the object `from`. Each is a container and a name.
    pub(crate) async fn copy(&self, from: (&str, &str), to: (&str, String)) -> Result<(), Error> {
        let source = self.granted(from.0, Mode::Read)?;
        let target = self.granted(to.0, Mode::Write)?;
        let (_, object) = self.object(&source, from.1).await?;
        self.append(vec![put(target, to.1, Some(&object))]).await
    }

    /// Binds the object `to` to the content of the object `from`, and removes `from`, if `from`
    /// has not changed since it was read.
    pub(crate) async fn rename(&self, from: (&str, &str), to: (&str, String)) -> Result<(), Error> {
        let source = self.granted(from.0, Mode::Write)?;
        let target = self.granted(to.0, Mode::Write)?;
        let (event, object) = self.object(&source, from.1).await?;
        let removal = put(source.clone(), from.1.to_owned(), None).when(When::At(event.offset));
        let puts = vec![removal, put(target, to.1, Some(&object))];
        match self.log.append(puts).await.map_err(Error::Log)? {
            Err(_) => Err(Error::Precondition {
                container: source,
                name: from.1.to_owned(),
            }),
            Ok(_) => Ok(()),
        }
    }

    /// Returns the event that binds the object `name` of `topic`, and its object.
    async fn object(&self, topic: &TopicName, name: &str) -> Result<(Record, Object), Error> {
        let found = self.newest(topic, name).await?;
        found.ok_or_else(|| Error::NotFound {
            container: topic.clone(),
            name: name.to_owned(),
        })
    }

    /// Returns the event that binds the object `name` of `topic`, and its object, or `None` if no
    /// event binds it.
    async fn newest(
        &self,
        topic: &TopicName,
        name: &str,
    ) -> Result<Option<(Record, Object)>, Error> {
        let newest = Subscription::<Object, Log>::new(&self.log, topic, Some(name), Start::Newest);
        let stood = within(async { newest.await?.stood().await }).await?;
        let Some(event) = stood.into_iter().next_back() else {
            return Ok(None);
        };
        let Some(value) = &event.value else {
            return Ok(None);
        };
        let object = schema::decode::<Object>(value).map_err(Error::Decode)?;
        Ok(Some((event, object)))
    }

    /// Returns the keys of `topic` that name an object, in order, from the current fold of the
    /// topic.
    async fn keys(&self, topic: &TopicName) -> Result<Vec<String>, Error> {
        let newest = Subscription::<Object, Log>::new(&self.log, topic, None, Start::Newest);
        let stood = within(async { Followed::new(newest.await?).await }).await?;
        Ok(stood
            .table()
            .iter()
            .map(|(name, _)| name.to_owned())
            .collect())
    }

    /// Appends `puts`, which specify no condition, as the component. Either all are appended or
    /// none are.
    async fn append(&self, puts: Vec<Put>) -> Result<(), Error> {
        if puts.is_empty() {
            return Ok(());
        }
        self.log.append(puts).await.map(drop).map_err(Error::Log)
    }
}

/// Returns the topic of `container`, if `grants` allow it to be used with `need`. A container
/// granted `Write` can also be read.
pub(crate) fn granted(
    grants: &BTreeMap<TopicName, Mode>,
    container: &str,
    need: Mode,
) -> Result<TopicName, Error> {
    match (grants.get_key_value(container), need) {
        (Some((topic, Mode::Write)), _) | (Some((topic, Mode::Read)), Mode::Read) => {
            Ok(topic.clone())
        }
        (_, mode) => Err(Error::PermissionDenied {
            container: container.to_owned(),
            mode,
        }),
    }
}

/// Returns the offset and length of the bytes from `start` to `end` inclusive, within `size`
/// bytes.
pub(crate) fn span(start: u64, end: u64, size: u64) -> (u64, u64) {
    let start = start.min(size);
    (start, end.saturating_add(1).min(size).saturating_sub(start))
}

/// Returns the event that binds the object `name` of `topic` to `object`, or that removes the
/// object if `object` is `None`.
fn put(topic: TopicName, name: String, object: Option<&Object>) -> Put {
    Put {
        topic,
        key: name,
        value: object.map(schema::encode),
        when: None,
    }
}
