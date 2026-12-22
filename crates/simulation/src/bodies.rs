//! [`Bodies`]: a host's store of bodies, in place of its disk, which counts each read of each body.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};
use parking_lot::Mutex;
use schema::database::Hash;

/// A host's store of bodies. It is in memory, so every read and write is ordered with the
/// simulation's tasks, and it counts each read of each object, a head excepted.
#[derive(Debug, Clone, Default)]
pub struct Bodies {
    store: InMemory,
    reads: Arc<Mutex<BTreeMap<Path, usize>>>,
}

impl Bodies {
    /// Returns the objects of the store.
    #[must_use]
    pub fn store(&self) -> InMemory {
        self.store.clone()
    }

    /// Returns the number of times the body `hash`, `bodies/<hash>` in the store, was read.
    #[must_use]
    pub fn reads(&self, hash: &Hash) -> usize {
        let path = Path::from(format!("bodies/{hash}"));
        self.reads.lock().get(&path).copied().unwrap_or_default()
    }
}

impl fmt::Display for Bodies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bodies({})", self.store)
    }
}

#[async_trait]
impl ObjectStore for Bodies {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> Result<PutResult> {
        self.store.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.store.put_multipart_opts(location, opts).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        if !options.head {
            *self.reads.lock().entry(location.clone()).or_default() += 1;
        }
        self.store.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        self.store.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.store.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.store.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.store.copy_opts(from, to, options).await
    }
}
