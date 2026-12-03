//! The staging of an instance's images, as Compute Engine imports a disk: a disk, extended to
//! whole GiB, as `disk.raw` in a gzipped tar of GNU format, uploaded to the bucket
//! `<project>-<locket>-<host>` in the host's region by Cloud Storage's resumable upload, and
//! imported as an image; the image the locket keeps for the instances that boot it; what the
//! project holds of either that is the locket's; and their deletion, of the locket's alone.
//!
//! The bucket's calls go through Cloud Storage's JSON API over locket's client, each carrying the
//! service account's token; the image's through Compute's SDK.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};

use flate2::Compression;
use flate2::write::GzEncoder;
use google_cloud_auth::credentials::CacheableResource;
use google_cloud_compute_v1::model::{self, GuestOsFeature, Image};
use google_cloud_gax::paginator::Paginator as _;
use reqwest::header::{CONTENT_RANGE, CONTENT_TYPE, LOCATION, RANGE};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde_json::{Value as Json, json};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

use super::undeclared::Bucket;
use super::{BootImage, Client, HOST_LABEL, Images, Kind, called};
use crate::google;
use crate::http::{self, Api, Call, Failed, Failure, Pace};
use crate::kind::{Info, Step};
use crate::mark;
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

/// What the plan knows of a host's staging.
pub(super) const INFO: Info = Info {
    ..Info::new(Step::Staging)
};

/// The object a bucket holds the disk in.
const OBJECT: &str = "disk.tar.gz";

/// The file the tar holds the disk as, which Compute requires.
const DISK: &str = "disk.raw";

/// The bytes one request of an upload carries: a multiple of 256 KiB, as Cloud Storage requires
/// of every chunk but the last, small enough to be sent within a request's bound on a slow link.
const CHUNK: u64 = 8 << 20;

/// A GiB, the unit Compute sizes a disk in.
const GIB: u64 = 1 << 30;

/// Cloud Storage's JSON API: an error answer's message is Google's ([`google::message`]).
pub(super) struct Storage;

impl Api for Storage {
    fn message(body: &[u8]) -> Option<String> {
        google::message(body)
    }
}

/// Returns the host whose creation staged `image`, one of the locket's: the label
/// [`HOST_LABEL`] a volume's image carries; `None` for an image the locket keeps for new
/// instances, which carries none.
fn staging(image: &Image) -> Option<&str> {
    image.labels.get(HOST_LABEL).map(String::as_str)
}

impl Client<'_> {
    /// Returns `request` with the service account's token.
    pub(super) async fn authorized(&self, request: RequestBuilder) -> Call<RequestBuilder> {
        let headers = self
            .credentials
            .headers(::http::Extensions::new())
            .await
            .map_err(|error| Failure::Refused(format!("failed to authenticate: {error}")))?;
        Ok(match headers {
            CacheableResource::New { data, .. } => request.headers(data),
            CacheableResource::NotModified => request,
        })
    }

    /// Returns Cloud Storage's answer to `request` as JSON.
    pub(super) async fn storage(&self, request: RequestBuilder) -> Call<Json> {
        let request = self.authorized(request).await?;
        http::call::<Storage, Json>(request)
            .await
            .map(|(answer, _)| answer)
    }

    /// Returns `path` of Cloud Storage's JSON API.
    pub(super) fn url(&self, path: &str) -> String {
        format!("{}{path}", self.storage)
    }

    /// Returns each image of the locket's the project holds.
    pub(super) async fn images(&self) -> Call<Vec<Image>> {
        let images = self.project_images().await?;
        Ok(images
            .into_iter()
            .filter(|image| self.locket.owns(image.description.as_deref()))
            .collect())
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

    /// Returns each bucket the project holds.
    pub(super) async fn project_buckets(&self) -> Call<Vec<Bucket>> {
        let query = [("project", self.project.clone())];
        let request = self.http.get(self.url("storage/v1/b")).query(&query);
        let request = self.authorized(request).await?;
        let (buckets, _): (Vec<Bucket>, _) = google::list::<Storage, _>(request).await?;
        Ok(buckets)
    }

    /// Returns each staging bucket of the locket's the project holds, by the host it stages.
    async fn buckets(&self) -> Call<BTreeMap<String, String>> {
        let query = [
            ("project", self.project.clone()),
            ("prefix", format!("{}-{}-", self.project, self.locket.name)),
        ];
        let request = self.http.get(self.url("storage/v1/b")).query(&query);
        let request = self.authorized(request).await?;
        let (buckets, _): (Vec<Bucket>, _) = google::list::<Storage, _>(request).await?;
        Ok(self.staging_buckets(buckets))
    }

    /// Returns each staging bucket of the locket's among `buckets`, by the host it stages.
    pub(super) fn staging_buckets(
        &self,
        buckets: impl IntoIterator<Item = Bucket>,
    ) -> BTreeMap<String, String> {
        buckets
            .into_iter()
            .filter(|bucket| self.locket.labels(&bucket.labels))
            .filter_map(|bucket| Some((bucket.labels.get(HOST_LABEL)?.clone(), bucket.name)))
            .collect()
    }

    /// Lists what the locket's interrupted creations staged, among `images`, the locket's
    /// images: each image of a volume, and each staging bucket, one entry per host.
    pub(super) fn staged(
        &self,
        images: &[Image],
        buckets: BTreeMap<String, String>,
    ) -> Vec<Listed> {
        let mut staged: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
        for image in images {
            if let Some(host) = staging(image) {
                staged.entry(host.to_owned()).or_default().0 = image.name.clone();
            }
        }
        for (host, bucket) in buckets {
            staged.entry(host).or_default().1 = Some(bucket);
        }
        staged
            .into_iter()
            .map(|(host, (image, bucket))| Listed {
                kind: ResourceKind::GoogleCloud(Kind::Staging { host: host.clone() }),
                id: host,
                fields: Fields::from([
                    (String::from("image"), Json::from(image)),
                    (String::from("bucket"), Json::from(bucket)),
                ]),
            })
            .collect()
    }

    /// Returns the link of the image the instance of `host` boots, of `architecture`, whose disk
    /// is `gib` GiB: the one the locket keeps under its name `<locket>-<digest>`, or else that
    /// image imported from its disk, which `images` gives, staged as the instance's in `region`,
    /// and every other image the locket keeps of `architecture` deleted.
    pub(super) async fn boot_image(
        &self,
        images: &dyn Images,
        host: &str,
        region: &str,
        architecture: &str,
        gib: u64,
    ) -> Call<String> {
        let BootImage {
            digest,
            unavailable,
        } = images.image(host).await?;
        let image = self.locket.kept(&digest);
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
        if let Some(why) = unavailable {
            return Err(Failure::Refused(format!(
                "cannot give the image of host `{host}`: project `{}` keeps no `{image}` of \
                 locket `{}`, and {why}",
                self.project, self.locket.name
            )));
        }
        let disk = images.disk(host).await?;
        let imported = self
            .stage(&image, host, region, disk, Some(architecture), gib)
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
    /// bucket, labelled the locket's and the host's, imports it, and returns the image's link. An
    /// image of an `architecture` boots, under UEFI with gVNIC; an image of none is a volume's,
    /// labelled with its host.
    pub(super) async fn stage(
        &self,
        image: &str,
        host: &str,
        region: &str,
        disk: File,
        architecture: Option<&str>,
        gib: u64,
    ) -> Call<String> {
        let (archive, length) = tokio::task::spawn_blocking(move || archived(disk, gib))
            .await
            .map_err(|error| Failure::Unknown(format!("failed to archive the disk: {error}")))??;
        let bucket = self.locket.bucket(&self.project, host);
        let body = json!({
            "name": bucket,
            "location": region,
            "labels": { mark::LABEL: self.locket.id, HOST_LABEL: host },
            "storageClass": "STANDARD",
            "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true } },
        });
        let request = self
            .http
            .post(self.url("storage/v1/b"))
            .query(&[("project", &self.project)])
            .json(&body);
        self.storage(request)
            .await
            .map_err(|failure| failure.context(&format!("failed to create bucket `{bucket}`")))?;
        self.upload(&bucket, archive, length).await?;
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

    /// Uploads `archive`, `length` bytes, as [`OBJECT`] of `bucket`: a resumable upload, sent a
    /// [`CHUNK`] at a time from where Cloud Storage says it holds the bytes to.
    pub(super) async fn upload(&self, bucket: &str, archive: File, length: u64) -> Call<()> {
        let started = self
            .http
            .post(self.url(&format!("upload/storage/v1/b/{bucket}/o")))
            .query(&[("uploadType", "resumable"), ("name", OBJECT)])
            .header("X-Upload-Content-Type", "application/gzip")
            .header("X-Upload-Content-Length", length)
            .header(CONTENT_TYPE, "application/json")
            .body("{}");
        let started = self.authorized(started).await?;
        let answer = started.send().await.map_err(Failure::sent)?;
        if !answer.status().is_success() {
            return Err(Failed::answered::<Storage>(answer).await.failure);
        }
        let session = answer
            .headers()
            .get(LOCATION)
            .and_then(|location| location.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| Failure::Unknown(String::from("upload named no session")))?;
        let mut file = tokio::fs::File::from_std(archive);
        let mut offset = 0;
        while offset < length {
            let size = CHUNK.min(length - offset);
            let mut chunk = vec![0; usize::try_from(size).expect("a chunk fits in memory")];
            let read = async {
                file.seek(SeekFrom::Start(offset)).await?;
                file.read_exact(&mut chunk).await
            };
            read.await.map_err(|error| {
                Failure::Unknown(format!("failed to read the archive: {error}"))
            })?;
            let range = format!("bytes {offset}-{}/{length}", offset + size - 1);
            let put = || async {
                let answer = self
                    .http
                    .put(&session)
                    .header(CONTENT_RANGE, &range)
                    .body(chunk.clone())
                    .send()
                    .await
                    .map_err(Failed::sent)?;
                let status = answer.status();
                if status.is_success() || status == StatusCode::PERMANENT_REDIRECT {
                    return Ok(answer);
                }
                Err(Failed::answered::<Storage>(answer).await)
            };
            let answer = http::retry(&Method::PUT, &Pace::default(), put)
                .await
                .map_err(|failed| failed.failure)?;
            offset = if answer.status() == StatusCode::PERMANENT_REDIRECT {
                held(
                    answer
                        .headers()
                        .get(RANGE)
                        .and_then(|range| range.to_str().ok()),
                )
            } else {
                length
            };
        }
        Ok(())
    }

    /// Deletes what the creation of the instance of `host` staged: its volume's image, which the
    /// locket names `<locket>-<host>`, its upload and its bucket, each when the project holds it
    /// as the locket's.
    pub(super) async fn unstage(&self, host: &str) -> Call<()> {
        let name = self.locket.named(host);
        let images = self.images().await?;
        let volume = images
            .iter()
            .any(|image| image.name.as_deref() == Some(name.as_str()));
        if volume {
            self.delete_image(&name).await?;
        }
        let Some(bucket) = self.buckets().await?.remove(host) else {
            return Ok(());
        };
        let object = self
            .http
            .delete(self.url(&format!("storage/v1/b/{bucket}/o/{OBJECT}")));
        self.storage(object).await.map(drop).or_else(absent)?;
        let request = self
            .http
            .delete(self.url(&format!("storage/v1/b/{bucket}")));
        self.storage(request).await.map(drop).or_else(absent)
    }
}

/// Returns `Ok` for `failure` of a thing absent, which a deletion finds deleted.
fn absent(failure: Failure) -> Call<()> {
    match failure {
        Failure::Absent(_) => Ok(()),
        failure => Err(failure),
    }
}

/// Returns the offset after the bytes Cloud Storage holds of an upload, from its `Range`,
/// `bytes=0-<last>`: none held when it states none.
fn held(range: Option<&str>) -> u64 {
    range
        .and_then(|range| range.strip_prefix("bytes=0-"))
        .and_then(|last| last.parse::<u64>().ok())
        .map_or(0, |last| last + 1)
}

/// Returns `disk`, extended with zeros to whole GiB, as [`DISK`] in a gzipped tar of GNU format,
/// in an anonymous temporary file of [`identity::file::large_temporary_dir`], with the archive's
/// length. `disk` is read alone. This blocks.
///
/// # Errors
///
/// A disk larger than `gib` GiB is refused; the disk or the archive failing to read or write is
/// unknown.
fn archived(mut disk: File, gib: u64) -> Call<(File, u64)> {
    let failed =
        |error: io::Error| Failure::Unknown(format!("failed to archive the disk: {error}"));
    let length = disk.metadata().map_err(failed)?.len();
    let size = length.div_ceil(GIB) * GIB;
    if size > gib.saturating_mul(GIB) {
        return Err(Failure::Refused(format!(
            "the image takes {} GiB, more than its disk of {gib} GiB",
            size / GIB
        )));
    }
    let mut archive = || -> io::Result<(File, u64)> {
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
        let length = file.stream_position()?;
        file.seek(SeekFrom::Start(0))?;
        Ok((file, length))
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
        let (archive, length) = archived(disk, 1).expect("an archive");
        assert!(length > 0);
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
            Err(Failure::Refused(String::from(
                "the image takes 2 GiB, more than its disk of 1 GiB"
            )))
        );
    }
}
