//! The staging of an instance's images, as Compute Engine imports a disk: a disk, extended to
//! whole GiB, as `disk.raw` in a gzipped tar of GNU format, uploaded to the bucket
//! `<project>-<locket>-<host>` in the host's region, and imported as an image; the image the
//! locket keeps for the instances that boot it; what the project holds of either that is the
//! locket's; and their deletion, of the locket's alone.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use google_cloud_compute_v1::model::{self, GuestOsFeature, Image};
use google_cloud_gax::paginator::Paginator as _;
use google_cloud_storage::model::Bucket;
use google_cloud_storage::streaming_source::{
    FileSource, Payload, Seek, SizeHint, StreamingSource,
};
use provider::Stage;

use super::storage::{self, path};
use super::{BUCKET_LABEL, Client, HOST_LABEL, called};
use crate::http::{Call, Failure, Refusal};
use crate::mark;

/// The object a bucket holds the disk in.
const OBJECT: &str = "disk.tar.gz";

/// The file the tar holds the disk as, which Compute requires.
const DISK: &str = "disk.raw";

/// A GiB, the unit Compute sizes a disk in.
const GIB: u64 = 1 << 30;

/// How often an upload reports the bytes it has sent.
const SENT: Duration = Duration::from_secs(1);

/// An upload's file, counting in `sent` the bytes it has given from the start of the upload.
struct Counted {
    inner: Payload<FileSource>,
    sent: Arc<AtomicU64>,
}

impl StreamingSource for Counted {
    type Error = io::Error;

    async fn next(&mut self) -> Option<Result<bytes::Bytes, io::Error>> {
        let next = self.inner.next().await;
        if let Some(Ok(chunk)) = &next {
            self.sent.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        next
    }

    async fn size_hint(&self) -> Result<SizeHint, io::Error> {
        self.inner.size_hint().await
    }
}

impl Seek for Counted {
    type Error = io::Error;

    async fn seek(&mut self, offset: u64) -> Result<(), io::Error> {
        self.inner.seek(offset).await?;
        self.sent.store(offset, Ordering::Relaxed);
        Ok(())
    }
}

/// Returns the host whose creation staged `image`, one of the locket's: the label
/// [`HOST_LABEL`] a volume's image carries; `None` for an image the locket keeps for new
/// instances, which carries none.
pub(super) fn staging(image: &Image) -> Option<&str> {
    image.labels.get(HOST_LABEL).map(String::as_str)
}

impl Client {
    /// Returns each image of the locket's the project holds.
    pub(super) async fn images(&self) -> Call<Vec<Image>> {
        let images = self.project_images().await?;
        Ok(images
            .into_iter()
            .filter(|image| self.locket.owns(image.description.as_deref()))
            .collect())
    }

    /// Returns each image the project holds, as the current observe read it.
    pub(super) async fn read_images(&self) -> Call<Vec<Image>> {
        let read = self.read();
        let images = read.images.get_or_try_init(|| self.project_images());
        Ok(images.await?.clone())
    }

    /// Returns each image the project holds.
    pub(super) async fn project_images(&self) -> Call<Vec<Image>> {
        let mut pages = self
            .sdk()
            .await?
            .images
            .list()
            .set_project(&self.project)
            .by_page();
        let mut images = Vec::new();
        while let Some(page) = pages.next().await {
            images.extend(called(page)?.items);
        }
        Ok(images)
    }

    /// Returns each staging bucket of the locket's among `buckets`, by the host it stages: one
    /// labelled with a host and with no bucket's name ([`BUCKET_LABEL`]).
    pub(super) fn staging_buckets(
        &self,
        buckets: impl IntoIterator<Item = Bucket>,
    ) -> BTreeMap<String, String> {
        buckets
            .into_iter()
            .filter(|bucket| self.locket.labels(&bucket.labels))
            .filter(|bucket| !bucket.labels.contains_key(BUCKET_LABEL))
            .filter_map(|bucket| {
                let host = bucket.labels.get(HOST_LABEL)?.clone();
                Some((host, storage::name(&bucket).to_owned()))
            })
            .collect()
    }

    /// Returns the link of the image the instance of `host` boots, `disk` of `digest`, of
    /// `architecture`, whose disk is `gib` GiB: the one the locket keeps under its name
    /// `<locket>-<digest>`, or else `disk` imported, staged as the instance's in `region`
    /// reporting each stage, and every other image the locket keeps of `architecture` deleted.
    #[expect(
        clippy::too_many_arguments,
        reason = "the image's names, its staging's place and the report are each one argument"
    )]
    pub(super) async fn boot_image(
        &self,
        disk: File,
        digest: &str,
        host: &str,
        region: &str,
        architecture: &str,
        gib: u64,
        report: &mut (dyn FnMut(Stage) + Send),
    ) -> Call<String> {
        let image = self.locket.kept(digest);
        let link = format!("projects/{}/global/images/{image}", self.project);
        let held = self.images().await?;
        let ready =
            |held: &Image| held.status.as_ref().and_then(|status| status.name()) == Some("READY");
        match held
            .iter()
            .find(|held| held.name.as_deref() == Some(&image))
        {
            Some(held) if ready(held) => return Ok(link),
            Some(_) => self.delete_image(&image).await?,
            None => {}
        }
        let imported = self
            .stage(&image, host, region, disk, Some(architecture), gib, report)
            .await;
        let unstaged = self.unstage(host).await;
        imported?;
        unstaged?;
        let replaced = held.iter().filter(|held| staging(held).is_none());
        let replaced = replaced.filter_map(|held| {
            let name = held.name.as_deref().filter(|name| *name != image)?;
            let of = held
                .architecture
                .as_ref()
                .and_then(|architecture| architecture.name());
            (of == Some(architecture)).then_some(name)
        });
        for name in replaced {
            self.delete_image(name).await?;
        }
        Ok(link)
    }

    /// Deletes each image the locket keeps for new instances.
    pub(super) async fn delete_cached(&self) -> Call<()> {
        let images = self.images().await?;
        for image in images.iter().filter(|image| staging(image).is_none()) {
            if let Some(name) = image.name.as_deref() {
                self.delete_image(name).await?;
            }
        }
        Ok(())
    }

    /// Deletes the image `name`, one of the locket's, when held.
    async fn delete_image(&self, name: &str) -> Call<()> {
        let delete = self
            .sdk()
            .await?
            .images
            .delete()
            .set_project(&self.project)
            .set_image(name);
        self.done(delete.poller()).await.or_else(absent)
    }

    /// Stages `disk` as the image `image` of the locket's, through the bucket of the instance
    /// of `host` in `region`, which a disk of `gib` GiB takes: archives it, uploads it to a new
    /// private bucket of no soft delete, labelled the locket's and the host's, imports it, and
    /// returns the image's link, reporting each stage and the bytes uploaded. An image of an
    /// `architecture` boots, under UEFI with gVNIC; an image of none is a volume's, labelled with
    /// its host.
    #[expect(
        clippy::too_many_arguments,
        reason = "the image's names, its staging's place and the report are each one argument"
    )]
    pub(super) async fn stage(
        &self,
        image: &str,
        host: &str,
        region: &str,
        disk: File,
        architecture: Option<&str>,
        gib: u64,
        report: &mut (dyn FnMut(Stage) + Send),
    ) -> Call<String> {
        report(Stage::Enters(format!(
            "compressing the disk of image `{image}`"
        )));
        let archive = tokio::task::spawn_blocking(move || archived(disk, gib))
            .await
            .map_err(|error| Failure::Unknown(format!("failed to archive the disk: {error}")))??;
        let total = (archive.metadata())
            .map_err(|error| Failure::Unknown(format!("failed to read the archive: {error}")))?
            .len();
        let bucket = self.locket.bucket(&self.project, host);
        let labels = [
            (mark::LABEL, self.locket.id.clone()),
            (HOST_LABEL, host.to_owned()),
        ];
        self.create_bucket(&bucket, storage::private(labels, region, None))
            .await?;
        report(Stage::Enters(format!(
            "uploading image `{image}` to bucket `{bucket}`"
        )));
        let sent = Arc::new(AtomicU64::new(0));
        let source = Counted {
            inner: tokio::fs::File::from_std(archive).into(),
            sent: Arc::clone(&sent),
        };
        // The upload's future is large: it waits on the heap.
        let mut upload = Box::pin(
            (self.clients().await?.storage)
                .write_object(path(&bucket), OBJECT, source)
                .set_content_type("application/gzip")
                .send_unbuffered(),
        );
        let mut every = tokio::time::interval(SENT);
        let upload = loop {
            tokio::select! {
                uploaded = &mut upload => break uploaded,
                _ = every.tick() => report(Stage::Sent { sent: sent.load(Ordering::Relaxed), total }),
            }
        };
        called(upload).map_err(|failure| failure.context("failed to upload the disk"))?;
        report(Stage::Sent { sent: total, total });
        report(Stage::Enters(format!(
            "waiting on Compute Engine to import image `{image}`"
        )));
        let mut body = Image::new()
            .set_name(image)
            .set_description(self.locket.mark())
            .set_raw_disk(
                model::image::RawDisk::new()
                    .set_source(format!("https://storage.googleapis.com/{bucket}/{OBJECT}")),
            );
        if let Some(architecture) = architecture {
            body = body
                .set_architecture(model::image::Architecture::from(architecture))
                .set_guest_os_features([
                    GuestOsFeature::new().set_type(model::guest_os_feature::Type::UefiCompatible),
                    GuestOsFeature::new().set_type(model::guest_os_feature::Type::Gvnic),
                ]);
        } else {
            body = body.set_labels([(HOST_LABEL, host)]);
        }
        let insert = self
            .sdk()
            .await?
            .images
            .insert()
            .set_project(&self.project)
            .set_body(body);
        self.done(insert.poller()).await?;
        Ok(format!("projects/{}/global/images/{image}", self.project))
    }

    /// Deletes what the creation of the instance of `host` staged: its volume's image, which the
    /// locket names `<locket>-<host>`, and its bucket with its upload, each when the project
    /// holds it as the locket's.
    pub(super) async fn unstage(&self, host: &str) -> Call<()> {
        let name = self.locket.named(host);
        let images = self.images().await?;
        let volume = images
            .iter()
            .any(|image| image.name.as_deref() == Some(name.as_str()));
        if volume {
            self.delete_image(&name).await?;
        }
        let buckets = self.staging_buckets(self.project_buckets().await?);
        match buckets.get(host) {
            Some(bucket) => self.delete_bucket(bucket).await.or_else(absent),
            None => Ok(()),
        }
    }
}

/// Returns `Ok` for `failure` of a thing absent, which a deletion finds deleted.
fn absent(failure: Failure) -> Call<()> {
    match failure {
        Failure::Absent(_) => Ok(()),
        failure => Err(failure),
    }
}

/// Returns `disk`, extended with zeros to whole GiB, as [`DISK`] in a gzipped tar of GNU format,
/// in an anonymous temporary file of [`identity::file::large_temporary_dir`]. `disk` is read
/// alone. This blocks.
///
/// # Errors
///
/// A disk larger than `gib` GiB is refused; the disk or the archive failing to read or write is
/// unknown.
fn archived(mut disk: File, gib: u64) -> Call<File> {
    let failed =
        |error: io::Error| Failure::Unknown(format!("failed to archive the disk: {error}"));
    let length = disk.metadata().map_err(failed)?.len();
    let size = length.div_ceil(GIB) * GIB;
    if size > gib.saturating_mul(GIB) {
        return Err(Failure::Refused(Refusal::Disk {
            size: size / GIB,
            disk: gib,
        }));
    }
    let mut archive = || -> io::Result<File> {
        disk.seek(SeekFrom::Start(0))?;
        let padded = (&mut disk)
            .take(length)
            .chain(io::repeat(0).take(size - length));
        let mut builder = tar::Builder::new(GzEncoder::new(
            tempfile::tempfile_in(identity::file::large_temporary_dir())?,
            Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_entry_type(tar::EntryType::Regular);
        builder.append_data(&mut header, DISK, padded)?;
        let mut file = builder.into_inner()?.finish()?;
        file.seek(SeekFrom::Start(0))?;
        Ok(file)
    };
    archive().map_err(failed)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    // A disk is extended to whole GiB and archived alone as `disk.raw`; one larger than the
    // declared disk is refused before any archive is written.
    #[test]
    fn a_disk_is_archived_whole_as_disk_raw() {
        let mut disk = tempfile::tempfile().expect("a disk");
        disk.write_all(b"GPT").expect("its bytes");
        let archive = archived(disk, 1).expect("an archive");
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        let mut entries = tar.entries().expect("its entries");
        let mut entry = entries.next().expect("one entry").expect("an entry");
        assert_eq!(entry.path().expect("a path").to_str(), Some(DISK));
        assert_eq!(entry.header().size().expect("a size"), GIB);
        let mut start = [0; 3];
        entry.read_exact(&mut start).expect("its start");
        assert_eq!(&start, b"GPT");
        drop(entry);
        assert!(entries.next().is_none());

        let large = tempfile::tempfile().expect("a disk");
        large.set_len(GIB + 1).expect("its size");
        assert_eq!(
            archived(large, 1).map(drop),
            Err(Failure::Refused(Refusal::Disk { size: 2, disk: 1 }))
        );
    }
}
