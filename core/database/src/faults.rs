//! A storage that fails as a network does.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::Duration;

use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryStreamExt as _};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, Error, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, ObjectStoreExt as _, PutMultipartOptions, PutOptions, PutPayload, PutResult,
    RenameOptions, Result,
};
use parking_lot::Mutex;

use crate::Storage;

/// What a storage has at a moment, and how much of it was acknowledged by then.
#[derive(Debug)]
pub struct Moment {
    pub acknowledged: usize,
    pub objects: InMemory,
}

/// What goes wrong, and what is seen of the requests.
#[derive(Debug, Default)]
pub struct Faults {
    /// No request arrives.
    pub down: AtomicBool,
    /// No request that is made meanwhile is ever answered.
    pub silent: AtomicBool,
    /// So many more writes arrive, and then no request.
    pub left: Mutex<Option<usize>>,
    /// How many milliseconds each request takes.
    pub slow: AtomicU64,
    /// Every so manieth write arrives and is answered with an error; none for 0.
    pub lost: AtomicU64,
    writes: AtomicU64,
    /// The number of requests of each kind to each folder.
    pub asked: Mutex<BTreeMap<String, u64>>,
    /// How much a test's writer was told is stored.
    pub acknowledged: Mutex<usize>,
    /// The storage before and after each write, where it is in memory and `Some`.
    pub moments: Mutex<Option<Vec<Moment>>>,
}

/// Objects reached with [`Faults`].
#[derive(Debug, Clone)]
pub struct Faulty {
    pub objects: Arc<dyn ObjectStore>,
    /// The same objects, where they are in memory.
    pub memory: Option<InMemory>,
    pub faults: Arc<Faults>,
}

impl fmt::Display for Faulty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.objects)
    }
}

fn failed(why: &str) -> Error {
    Error::Generic {
        store: "faulty",
        source: why.into(),
    }
}

impl Faulty {
    /// Returns a bucket in memory with `objects`, named `address`, and what goes wrong with it.
    pub fn bucket(address: &str, objects: InMemory) -> (Storage, Arc<Faults>) {
        let faults = Arc::new(Faults::default());
        let bucket = Faulty {
            objects: Arc::new(objects.clone()),
            memory: Some(objects),
            faults: Arc::clone(&faults),
        };
        (Storage::of(address, Arc::new(bucket)), faults)
    }

    /// Counts a request of `kind` for `at`.
    fn ask(&self, kind: &str, at: Option<&Path>) -> Result<()> {
        let folder = at.and_then(|at| at.parts().rev().nth(1));
        let folder = folder.map_or_else(String::new, |folder| folder.as_ref().to_owned());
        let mut asked = self.faults.asked.lock();
        *asked.entry(format!("{kind} {folder}")).or_default() += 1;
        match self.faults.down.load(SeqCst) {
            true => Err(failed("no network")),
            false => Ok(()),
        }
    }

    async fn take(&self) {
        if self.faults.silent.load(SeqCst) {
            std::future::pending::<()>().await;
        }
        let slow = self.faults.slow.load(SeqCst);
        if slow > 0 {
            tokio::time::sleep(Duration::from_millis(slow)).await;
        }
    }

    fn see(&self) {
        if let (Some(memory), Some(moments)) = (&self.memory, &mut *self.faults.moments.lock()) {
            moments.push(Moment {
                acknowledged: *self.faults.acknowledged.lock(),
                objects: memory.fork(),
            });
        }
    }

    /// Makes `write`, a request of `kind` for `at`.
    async fn write<T>(
        &self,
        kind: &str,
        at: &Path,
        write: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        if let Some(left) = &mut *self.faults.left.lock() {
            match left.checked_sub(1) {
                Some(fewer) => *left = fewer,
                None => self.faults.down.store(true, SeqCst),
            }
        }
        self.ask(kind, Some(at))?;
        self.take().await;
        self.see();
        let written = write.await?;
        self.see();
        let number = self.faults.writes.fetch_add(1, SeqCst) + 1;
        match self.faults.lost.load(SeqCst) {
            lost if lost > 0 && number.is_multiple_of(lost) => Err(failed("the answer is lost")),
            _ => Ok(written),
        }
    }
}

#[async_trait::async_trait]
impl ObjectStore for Faulty {
    async fn put_opts(&self, at: &Path, bytes: PutPayload, how: PutOptions) -> Result<PutResult> {
        self.write("put", at, self.objects.put_opts(at, bytes, how))
            .await
    }

    async fn put_multipart_opts(
        &self,
        at: &Path,
        how: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.write("put", at, self.objects.put_multipart_opts(at, how))
            .await
    }

    async fn get_opts(&self, at: &Path, how: GetOptions) -> Result<GetResult> {
        self.ask("get", Some(at))?;
        self.take().await;
        self.objects.get_opts(at, how).await
    }

    async fn get_ranges(&self, at: &Path, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        self.ask("get", Some(at))?;
        self.take().await;
        self.objects.get_ranges(at, ranges).await
    }

    fn delete_stream(
        &self,
        all: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        let this = self.clone();
        let deleted = all.and_then(move |at| {
            let this = this.clone();
            async move {
                let delete = this.objects.delete(&at);
                this.write("delete", &at, delete).await?;
                Ok(at)
            }
        });
        deleted.boxed()
    }

    fn list(&self, folder: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let asked = self.ask("list", folder);
        let (this, listed) = (self.clone(), self.objects.list(folder));
        let listed = async move {
            this.take().await;
            asked.map(|()| listed)
        };
        futures::stream::once(listed).try_flatten().boxed()
    }

    async fn list_with_delimiter(&self, folder: Option<&Path>) -> Result<ListResult> {
        self.ask("list", folder)?;
        self.take().await;
        self.objects.list_with_delimiter(folder).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, how: CopyOptions) -> Result<()> {
        self.write("copy", to, self.objects.copy_opts(from, to, how))
            .await
    }

    async fn rename_opts(&self, from: &Path, to: &Path, how: RenameOptions) -> Result<()> {
        self.write("copy", to, self.objects.rename_opts(from, to, how))
            .await
    }
}
