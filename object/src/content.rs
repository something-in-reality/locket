//! Content in a store: kept by its hash ([`Object::key`]) where this host is of the role
//! `object`, and read or written through `object` of a host of that role where it is not.
//!
//! A write streams into a staging key while its hash is taken, then is renamed to its hash's key;
//! a whole read is verified against its hash as it streams, and ends with an error where they
//! differ.

use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use object_store::path::Path;
use object_store::{GetOptions, GetRange, ObjectStoreExt as _, WriteMultipart};
use schema::object::{Object, Read, Write};
use schema::{Hash, Name, native::Request as _};
use tokio::io::AsyncRead;
use tokio::sync::oneshot;
use tokio_util::io::StreamReader;

use crate::{Error, Shared};

/// The parts of a write in flight at once.
const PARTS: usize = 4;

/// Bytes as a store streams them.
pub(crate) type Chunks = BoxStream<'static, io::Result<Bytes>>;

impl Shared {
    /// Returns the `span.1` bytes of `object` from `span.0`: from this host's store where it is of
    /// the role `object` and holds it, and else from `object` of each host of that role in turn.
    pub(crate) async fn read(
        &self,
        object: &Object,
        span: (u64, u64),
    ) -> Result<impl AsyncRead + Send + 'static + use<>, Error> {
        if self.keeper()
            && let Some(chunks) = self.local(object, span).await?
        {
            return Ok(StreamReader::new(chunks));
        }
        let mut reasons = Vec::new();
        for host in self.others() {
            match self.remote(&host, &object.hash, span).await {
                Ok(chunks) => return Ok(StreamReader::new(verified(chunks, object, span))),
                Err(error) => reasons.push(format!("{host}: {}", schema::Report::new(&error))),
            }
        }
        Err(Error::Unheld {
            hash: object.hash,
            reasons: if reasons.is_empty() {
                "no host of the role `object`".to_owned()
            } else {
                reasons.join("; ")
            },
        })
    }

    /// Keeps `content` and returns its object: in this host's store where it is of the role
    /// `object`, and else through `object` of the first host of that role. Where `incomplete`
    /// receives why the content is incomplete first, nothing is kept.
    pub(crate) async fn write(
        &self,
        content: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        incomplete: oneshot::Receiver<String>,
    ) -> Result<Object, Error> {
        let kept = async {
            if self.keeper() {
                return self.keep(content.boxed()).await;
            }
            let Some(host) = self.others().into_iter().next() else {
                return Err(Error::Untaken("the declaration states none".into()));
            };
            self.send(&host, content.boxed()).await
        };
        tokio::select! {
            kept = kept => kept,
            Ok(reason) = incomplete => Err(Error::Incomplete(reason)),
        }
    }

    /// Returns the bytes `span` of `object` from this host's store, verified where whole; `None`
    /// where it does not hold it.
    pub(crate) async fn local(
        &self,
        object: &Object,
        (start, length): (u64, u64),
    ) -> Result<Option<Chunks>, Error> {
        if length == 0 {
            return Ok(Some(futures::stream::empty().boxed()));
        }
        let options = GetOptions {
            range: Some(GetRange::Bounded(start..start + length)),
            ..GetOptions::default()
        };
        let got = self
            .store()
            .get_opts(&Path::from(object.key()), options)
            .await;
        match got {
            Ok(got) => {
                let chunks = got
                    .into_stream()
                    .map(|chunk| chunk.map_err(io::Error::other));
                Ok(Some(verified(chunks.boxed(), object, (start, length))))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(Error::Store(error)),
        }
    }

    /// Keeps `content` in this host's store, by its hash's key, and returns its object.
    pub(crate) async fn keep(&self, mut content: Chunks) -> Result<Object, Error> {
        let store = self.store();
        let staged = self.staged.fetch_add(1, Ordering::Relaxed);
        let staging = Path::from(format!("staging/{}-{staged}", std::process::id()));
        let upload = store.put_multipart(&staging).await.map_err(Error::Store)?;
        let mut writer = WriteMultipart::new(upload);
        let (mut hasher, mut size) = (blake3::Hasher::new(), 0_u64);
        while let Some(chunk) = content.next().await {
            let chunk = chunk.map_err(|error| Error::Incomplete(error.to_string()))?;
            hasher.update(&chunk);
            size += chunk.len() as u64;
            writer
                .wait_for_capacity(PARTS)
                .await
                .map_err(Error::Store)?;
            writer.put(chunk);
        }
        writer.finish().await.map_err(Error::Store)?;
        let object = Object {
            hash: Hash(*hasher.finalize().as_bytes()),
            size,
        };
        let key = Path::from(object.key());
        store.rename(&staging, &key).await.map_err(Error::Store)?;
        Ok(object)
    }

    /// Returns the bytes `span` of the content `hash` from `object` of `host`.
    async fn remote(
        &self,
        host: &Name,
        hash: &Hash,
        (start, length): (u64, u64),
    ) -> Result<Chunks, Error> {
        let request = Read {
            hash: hash.to_string(),
            start,
            end: (start + length).saturating_sub(1),
        };
        let message = net::Message::from(schema::encode(&request));
        let answered = self.kernel.request(host, Read::FUNCTION, message).await;
        let answered = answered.map_err(|source| Error::Remote {
            host: host.to_string(),
            source,
        })?;
        let Some(pipe) = answered.streams.into_iter().next() else {
            return Err(Error::Remote {
                host: host.to_string(),
                source: schema::Error::Reject("a read answers a stream".into()),
            });
        };
        if length == 0 {
            return Ok(futures::stream::empty().boxed());
        }
        Ok(pipe.map(|chunk| chunk.map_err(io::Error::other)).boxed())
    }

    /// Keeps `content` through `object` of `host`, and returns its object.
    async fn send(&self, host: &Name, content: Chunks) -> Result<Object, Error> {
        let pipe: BoxStream<'static, schema::Result<Bytes>> = Box::pin(
            content.map(|chunk| chunk.map_err(|error| schema::Error::Reject(error.to_string()))),
        );
        let message = net::Message {
            value: schema::encode(&Write),
            streams: vec![pipe],
        };
        let remote = |source| Error::Remote {
            host: host.to_string(),
            source,
        };
        let answered = self.kernel.request(host, Write::FUNCTION, message).await;
        let answered = answered.map_err(remote)?;
        let (hash, size): (String, u64) = schema::decode(&answered.value).map_err(remote)?;
        let hash = hash.parse().map_err(remote)?;
        Ok(Object { hash, size })
    }
}

/// Returns `chunks`, the bytes `span` of `object`, ended with an error where they are the whole
/// content and are not the content its hash names.
fn verified(chunks: Chunks, object: &Object, (start, length): (u64, u64)) -> Chunks {
    if start != 0 || length != object.size {
        return chunks;
    }
    Verified {
        chunks,
        hasher: Some(blake3::Hasher::new()),
        hash: object.hash,
    }
    .boxed()
}

/// Chunks hashed as they pass, which end with an error where their hash is not `hash`.
struct Verified {
    chunks: Chunks,
    hasher: Option<blake3::Hasher>,
    hash: Hash,
}

impl Stream for Verified {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.chunks.poll_next_unpin(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                if let Some(hasher) = &mut self.hasher {
                    hasher.update(&chunk);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(None) => match self.hasher.take() {
                Some(hasher) if Hash(*hasher.finalize().as_bytes()) != self.hash => {
                    let corrupt = Error::Corrupt(self.hash);
                    Poll::Ready(Some(Err(io::Error::other(corrupt))))
                }
                _ => Poll::Ready(None),
            },
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Whole content that is not the content its hash names ends with an error; a part is not
    // verified.
    #[tokio::test]
    async fn whole_content_is_verified_against_its_hash() {
        let object = Object {
            hash: Hash::of(b"locket"),
            size: 6,
        };
        let chunks =
            |bytes: &'static [u8]| futures::stream::iter([Ok(Bytes::from_static(bytes))]).boxed();
        let read: Vec<_> = verified(chunks(b"locket"), &object, (0, 6)).collect().await;
        assert!(read.iter().all(Result::is_ok));
        let read: Vec<_> = verified(chunks(b"lockex"), &object, (0, 6)).collect().await;
        assert!(read.last().is_some_and(Result::is_err));
        let read: Vec<_> = verified(chunks(b"ocke"), &object, (1, 4)).collect().await;
        assert!(read.iter().all(Result::is_ok));
    }
}
