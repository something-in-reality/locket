//! A bucket as one process sees it.

use std::{
    fmt,
    ops::Range,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::stream::BoxStream;
use object_store::{
    CopyOptions, Error, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, memory::InMemory,
    path::Path,
};
use rand::{RngExt as _, SeedableRng as _, rngs::SmallRng};
use tokio::{sync::SetOnce, time::sleep};

/// The access of one process to the objects. Each request takes a random time.
#[derive(Clone, Debug)]
pub(crate) struct Bucket {
    pub(crate) objects: Arc<InMemory>,
    /// The time of a request in milliseconds.
    pub(crate) delay: Range<u64>,
    pub(crate) rng: Arc<Mutex<SmallRng>>,
    /// Whether writes fail now and then.
    pub(crate) has_faults: bool,
    /// Set when the process is killed. No request completes after it.
    pub(crate) killed: Arc<SetOnce<()>>,
}

impl Bucket {
    pub(crate) fn new(objects: &Arc<InMemory>, delay: Range<u64>, seed: u64) -> Self {
        Self {
            objects: Arc::clone(objects),
            has_faults: delay.start > 0,
            delay,
            rng: Arc::new(Mutex::new(SmallRng::seed_from_u64(seed))),
            killed: Arc::default(),
        }
    }

    /// Performs `request` in the middle of its time.
    async fn request<T>(&self, request: impl Future<Output = T>) -> T {
        let delay = self.rng.lock().unwrap().random_range(self.delay.clone());
        let half = Duration::from_micros(delay * 500);
        tokio::select! {
            biased;
            () = self.killed.wait() => std::future::pending().await,
            response = async {
                sleep(half).await;
                let response = request.await;
                sleep(half).await;
                response
            } => response,
        }
    }

    /// Performs a write. One in twenty fails, and the answer to one in twenty is lost.
    async fn write<T>(&self, write: impl Future<Output = Result<T>>) -> Result<T> {
        let chance = self.rng.lock().unwrap().random_range(0..20);
        let error = Error::Generic { store: "bucket", source: "503".into() };
        match chance {
            0 if self.has_faults => self.request(async { Err(error) }).await,
            1 if self.has_faults => self.request(write).await.and(Err(error)),
            _ => self.request(write).await,
        }
    }
}

impl fmt::Display for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bucket")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Bucket {
    async fn put_opts(
        &self,
        at: &Path,
        body: PutPayload,
        options: PutOptions,
    ) -> Result<PutResult> {
        self.write(self.objects.put_opts(at, body, options)).await
    }

    async fn put_multipart_opts(
        &self,
        at: &Path,
        options: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.request(self.objects.put_multipart_opts(at, options)).await
    }

    async fn get_opts(&self, at: &Path, options: GetOptions) -> Result<GetResult> {
        self.request(self.objects.get_opts(at, options)).await
    }

    fn delete_stream(
        &self,
        all: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        self.objects.delete_stream(all)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.objects.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.request(self.objects.list_with_delimiter(prefix)).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.request(self.objects.copy_opts(from, to, options)).await
    }
}
