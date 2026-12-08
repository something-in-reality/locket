//! `locket:blob/store` over iroh-blobs: `add` streams the guest's bytes into the store through a
//! bounded pipe, and `read` streams a blob's bytes back from the store's reader.

use std::sync::{Arc, Mutex};

use iroh_blobs::Hash;
use iroh_blobs::api::TempTag;
use iroh_blobs::api::proto::BlobStatus;
use iroh_blobs::store::mem::MemStore;
use tokio_util::io::ReaderStream;
use wasmtime::component::{Accessor, StreamReader};

use crate::bindings::locket::blob::store::{Host, HostWithStore};
use crate::bindings::locket::plug::types::{Blob, Refusal};
use crate::streams::{ReadProducer, WriteConsumer};
use crate::{Kernel, State};

/// The bytes the pipe from a guest's stream into the store holds at most.
pub const PIPE: usize = 64 * 1024;

/// A host's blob store, and the blobs added and not yet named, which it holds.
#[derive(Clone, Default)]
pub struct Blobs {
    pub store: MemStore,
    held: Arc<Mutex<Vec<TempTag>>>,
}

impl Blobs {
    /// Returns the size of the blob `hash` names where the store holds it whole.
    async fn size(&self, hash: Hash) -> Option<u64> {
        match self.store.status(hash).await {
            Ok(BlobStatus::Complete { size }) => Some(size),
            _ => None,
        }
    }
}

impl Host for &mut State {}

impl HostWithStore<State> for Kernel {
    async fn read(
        accessor: &Accessor<State, Self>,
        blob: Blob,
    ) -> wasmtime::Result<Result<StreamReader<u8>, Refusal>> {
        let blobs = accessor.with(|mut access| access.get().blobs.clone());
        let Ok(hash) = <[u8; 32]>::try_from(blob.hash.as_slice()) else {
            return Ok(Err(Refusal::Reject("a blob's hash is 32 bytes".into())));
        };
        let hash = Hash::from_bytes(hash);
        if blobs.size(hash).await.is_none() {
            return Ok(Err(Refusal::Retry(format!("blob `{hash}` is not held"))));
        }
        let reader = blobs.store.reader(hash);
        accessor.with(|mut store| Ok(Ok(StreamReader::new(&mut store, ReadProducer::new(reader))?)))
    }

    async fn add(
        accessor: &Accessor<State, Self>,
        data: StreamReader<u8>,
        media_type: String,
    ) -> wasmtime::Result<Result<Blob, Refusal>> {
        let blobs = accessor.with(|mut access| access.get().blobs.clone());
        // A `DuplexStream` closes its peer when dropped, which ends the store's read when the
        // guest drops its end; a `simplex` half does not.
        let (writer, reader) = tokio::io::duplex(PIPE);
        accessor.with(|mut store| data.pipe(&mut store, WriteConsumer::new(writer)))?;
        let added = blobs.store.add_stream(ReaderStream::new(reader)).await.temp_tag().await;
        let tag = match added {
            Ok(tag) => tag,
            Err(error) => return Ok(Err(Refusal::Retry(error.to_string()))),
        };
        let hash = tag.hash();
        let size = blobs.size(hash).await.expect("an added blob is held whole");
        blobs.held.lock().expect("the held lock is not poisoned").push(tag);
        Ok(Ok(Blob {
            hash: hash.as_bytes().to_vec(),
            size,
            media_type,
        }))
    }
}
