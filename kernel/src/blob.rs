//! `locket:blob/store`, served to a component from its host's [`Store`](crate::store::Store): `add`
//! streams the guest's bytes into the store through a bounded pipe, `read` streams a blob's
//! bytes back, pulled first from a store host where the store lacks it, and `hold` pulls one from
//! the host named.

use std::sync::{Arc, Weak};

use wasmtime::component::{Accessor, StreamReader};

use crate::bindings::{Error, store};
use crate::inner::Inner;
use crate::state::{HasState, State};
use crate::streams::{ReadProducer, WriteConsumer};

/// The bytes the pipe from a guest's stream into the store holds at most.
const PIPE: usize = 64 * 1024;

impl store::Host for &mut State {}

impl store::HostWithStore<State> for HasState {
    async fn add(
        accessor: &Accessor<State, Self>,
        content: StreamReader<u8>,
        media_type: String,
    ) -> wasmtime::Result<Result<store::Blob, Error>> {
        let Some(kernel) = kernel(accessor) else {
            return Ok(Err(stopped()));
        };
        // A `DuplexStream` ends its peer's read when dropped, which it is once the guest drops
        // its end of the stream.
        let (writer, reader) = tokio::io::duplex(PIPE);
        accessor.with(|mut store| content.pipe(&mut store, WriteConsumer::new(writer)))?;
        let added = kernel.store.add(crate::store::chunks(reader), media_type).await;
        Ok(added.map(blob).map_err(Error::from))
    }

    async fn read(
        accessor: &Accessor<State, Self>,
        hash: Vec<u8>,
    ) -> wasmtime::Result<Result<StreamReader<u8>, Error>> {
        let Some(kernel) = kernel(accessor) else {
            return Ok(Err(stopped()));
        };
        let hash = match hash_of(&hash) {
            Ok(hash) => hash,
            Err(error) => return Ok(Err(error)),
        };
        let reader = match kernel.store.read(hash, &kernel.stores()).await {
            Ok(reader) => reader,
            Err(error) => return Ok(Err(error.into())),
        };
        accessor.with(|mut store| Ok(Ok(StreamReader::new(&mut store, ReadProducer::new(reader))?)))
    }

    async fn hold(
        accessor: &Accessor<State, Self>,
        hash: Vec<u8>,
        host: String,
    ) -> wasmtime::Result<Result<(), Error>> {
        let Some(kernel) = kernel(accessor) else {
            return Ok(Err(stopped()));
        };
        let held = async {
            let hash = hash_of(&hash)?;
            let provider = kernel.id_of(&host)?;
            kernel.store.hold(hash, provider).await.map_err(Error::from)
        };
        Ok(held.await)
    }
}

/// Returns the kernel of the instance `accessor` reaches, while it runs.
fn kernel(accessor: &Accessor<State, HasState>) -> Option<Arc<Inner>> {
    let kernel: Weak<Inner> = accessor.with(|mut access| access.get().kernel.clone());
    kernel.upgrade()
}

/// Returns the hash `bytes` are.
fn hash_of(bytes: &[u8]) -> Result<locket::Hash, Error> {
    let hash = <[u8; 32]>::try_from(bytes)
        .map_err(|_| Error::Reject(format!("a hash of {} bytes", bytes.len())))?;
    Ok(locket::Hash(hash))
}

/// Returns `blob` as the guest receives it.
fn blob(blob: locket::Blob) -> store::Blob {
    store::Blob {
        hash: blob.hash.0.to_vec(),
        size: blob.size,
        media_type: blob.media_type,
    }
}

/// Returns the error of a request of a kernel that stopped.
fn stopped() -> Error {
    Error::Retry("kernel stopped".into())
}
