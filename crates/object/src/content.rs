//! Content in a store. If this host has the role `object`, content is stored by its hash
//! ([`Object::key`]); otherwise it is read or written through `object` on a host with that role.
//!
//! A write streams into a staging key while its hash is computed, and is then renamed to the key
//! of its hash. A read of the whole content is verified against its hash as it streams, and ends
//! with an error if they differ.

use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use object_store::path::Path;
use object_store::{GetOptions, GetRange, ObjectStoreExt as _, WriteMultipart};
use schema::object::Hash;
use schema::object::{Object, Read, Write};
use schema::{Name, ParseError, native::Request as _};
use tokio::io::AsyncRead;
use tokio::sync::oneshot;
use tokio_util::io::StreamReader;

use crate::{Error, Shared};

/// The maximum number of parts of a write in progress at once.
const PARTS: usize = 4;

/// Bytes as streamed by a store.
pub(crate) type Chunks = BoxStream<'static, io::Result<Bytes>>;

impl Shared {
    /// Returns the `span.1` bytes of `object` starting at `span.0`. They are read from this
    /// host's store if the host has the role `object` and the store contains the content,
    /// otherwise from `object` on each host with that role in turn.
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
        let mut tried = Vec::new();
        for host in self.others() {
            match self.remote(&host, &object.hash, span).await {
                Ok(chunks) => return Ok(StreamReader::new(verified(chunks, object, span))),
                Err(error) => tried.push((host, error.into())),
            }
        }
        Err(Error::Unavailable {
            hash: object.hash,
            tried,
        })
    }

    /// Stores `content` and returns its object. The content is stored in this host's store if
    /// the host has the role `object`, otherwise through `object` on the first host with that
    /// role. If `incomplete` first receives a reason the content is incomplete, nothing is
    /// stored.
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
                return Err(Error::Undeclared);
            };
            self.send(&host, content.boxed()).await
        };
        tokio::select! {
            biased;
            kept = kept => kept,
            Ok(reason) = incomplete => Err(Error::Incomplete(io::Error::other(reason))),
        }
    }

    /// Returns the bytes `span` of `object` from this host's store, verified if `span` covers the
    /// whole content, or `None` if the store does not contain it.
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

    /// Stores `content` in this host's store under the key of its hash, and returns its object.
    pub(crate) async fn keep(&self, mut content: Chunks) -> Result<Object, Error> {
        let store = self.store();
        let staged = self.staged.fetch_add(1, Ordering::Relaxed);
        let staging = Path::from(format!("staging/{}-{staged}", std::process::id()));
        let upload = store.put_multipart(&staging).await.map_err(Error::Store)?;
        let mut writer = WriteMultipart::new(upload);
        let (mut hasher, mut size) = (blake3::Hasher::new(), 0_u64);
        while let Some(chunk) = content.next().await {
            let chunk = chunk.map_err(Error::Incomplete)?;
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

    /// Returns the bytes `span` of the content `hash` from `object` on `host`.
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
            host: host.clone(),
            source,
        })?;
        let Some(pipe) = answered.streams.into_iter().next() else {
            return Err(Error::Remote {
                host: host.clone(),
                source: schema::Error::Reject("expected a stream in the read response".into()),
            });
        };
        if length == 0 {
            return Ok(futures::stream::empty().boxed());
        }
        Ok(pipe.map(|chunk| chunk.map_err(io::Error::other)).boxed())
    }

    /// Stores `content` through `object` on `host`, and returns its object.
    async fn send(&self, host: &Name, content: Chunks) -> Result<Object, Error> {
        let pipe: BoxStream<'static, schema::Result<Bytes>> = Box::pin(
            content.map(|chunk| chunk.map_err(|error| schema::Error::Reject(error.to_string()))),
        );
        let message = net::Message {
            value: schema::encode(&Write),
            streams: vec![pipe],
        };
        let remote = |source| Error::Remote {
            host: host.clone(),
            source,
        };
        let answered = self.kernel.request(host, Write::FUNCTION, message).await;
        let answered = answered.map_err(remote)?;
        let (hash, size): (String, u64) =
            schema::decode(&answered.value).map_err(|error| remote(error.into()))?;
        let hash = hash
            .parse()
            .map_err(|error: ParseError| remote(error.into()))?;
        Ok(Object { hash, size })
    }
}

/// Returns `chunks`, the bytes `span` of `object`. If they are the whole content and do not
/// match the object's hash, the stream ends with an error.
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

/// Chunks that are hashed as they pass, and that end with an error if their hash is not `hash`.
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
