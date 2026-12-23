//! A new machine's disk: the image of its platform, with its host's credential written on it.
//!
//! A machine is an image, a credential, and joining, whoever makes it. [`Disk`] is the first two, for
//! every vendor: it fetches the image that the declaration names, checks it against the declared
//! digest, decompresses it, and writes the credential on its ESP, all as the bytes pass, so a
//! controller sends its vendor a disk of any size and stores little of it.
//!
//! The digest is that of the whole file, so [`Disk::next`] returns `None` only once every byte is read
//! and is as declared. A controller completes the machine's disk only then: an image that was
//! changed, or cut short, becomes no machine.

mod image;
mod stamp;

use std::{io, vec};

use bytes::Bytes;
use futures::Stream;
use locket::schema::Transient;
use locket::schema::declaration::Digest;
use ruzstd::decoding::errors::FrameDecoderError;

use crate::http;
use image::Image;
pub use stamp::Run;
use stamp::Stamp;

/// What is lost with a machine that is deleted, as the change that deletes it says.
pub const CONTENTS: &str = "everything on its disk";

/// Why a disk cannot be made of an image.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The image cannot be fetched.
    #[error(transparent)]
    Fetch(#[from] crate::Error),
    /// The image is not a zstd frame.
    #[error("invalid image")]
    Invalid(#[source] FrameDecoderError),
    /// The image's frame does not say the disk's size.
    #[error("image does not specify its disk size")]
    Unsized,
    /// The decompressed bytes cannot be read from the decoder.
    #[error("failed to decompress the image")]
    Read(#[source] io::Error),
    /// The image ends before its frame does.
    #[error("image is truncated")]
    Truncated,
    /// The image's disk is not the size its frame says.
    #[error("image size does not match the {0} bytes in its header")]
    Size(u64),
    /// The file is not the one that the declaration names.
    #[error("image has the digest {found}, and {declared} is declared")]
    Digest {
        /// The digest that the declaration names.
        declared: Digest,
        /// The digest of the file.
        found: Digest,
    },
    /// The credential cannot be written on the disk's ESP.
    #[error("failed to write the credential on the image's ESP")]
    Esp(#[source] io::Error),
}

impl Transient for Error {
    /// Returns whether the image may be fetched later. The same image is refused again.
    fn is_transient(&self) -> bool {
        matches!(self, Error::Fetch(error) if error.is_transient())
    }
}

/// The disk of a new machine, read in order from the chunks of its image's file, `S`.
#[derive(Debug)]
pub struct Disk<S> {
    image: Image<S>,
    stamp: Stamp,
    /// The runs that passed and are not yet returned.
    runs: vec::IntoIter<Run>,
}

/// Opens the disk whose image is the file at `url`, of the digest `digest`, with `credential` written on
/// it. Follows redirects, as the assets of a release on GitHub need.
///
/// # Errors
///
/// Returns the errors of [`http::fetch`] and of [`Disk::new`].
pub async fn fetch(
    url: &str,
    digest: Digest,
    credential: &[u8],
) -> Result<Disk<impl Stream<Item = Result<Bytes, crate::Error>> + Unpin>, Error> {
    Disk::new(http::fetch(url).await?, digest, credential).await
}

impl<S: Stream<Item = Result<Bytes, crate::Error>> + Unpin> Disk<S> {
    /// Opens the disk whose image is `file`, of the digest `digest`, with `credential` written on it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `file` is not a zstd frame, [`Error::Unsized`] if its frame does
    /// not say the disk's size, and the failure of `file`.
    pub async fn new(file: S, digest: Digest, credential: &[u8]) -> Result<Disk<S>, Error> {
        Ok(Disk {
            image: Image::new(file, digest).await?,
            stamp: Stamp::new(credential),
            runs: Vec::new().into_iter(),
        })
    }

    /// Returns the size of the disk in bytes.
    pub fn size(&self) -> u64 {
        self.image.size()
    }

    /// Returns the next run of the disk, in order and at most 1 MiB, or `None` once the disk is whole
    /// and its image is the one declared. The bytes between two runs are zeros. The ESP is in memory
    /// until it is whole, so whoever takes its runs sends each before the next.
    ///
    /// # Errors
    ///
    /// Returns the variant of [`Error`] that says why the image is not one, or not the one declared.
    pub async fn next(&mut self) -> Result<Option<Run>, Error> {
        loop {
            if let Some(run) = self.runs.next() {
                return Ok(Some(run));
            }
            let Some(bytes) = self.image.next().await? else {
                return self.stamp.finish().map(|()| None).map_err(Error::Esp);
            };
            self.runs = self.stamp.take(bytes).map_err(Error::Esp)?.into_iter();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use futures::stream;
    use sha2::{Digest as _, Sha256};
    use wasip3::http::types::ErrorCode;

    use super::*;

    /// Returns a zstd frame whose header says that its disk has `size` bytes, if any, and whose raw
    /// blocks hold `disk`.
    fn frame(size: Option<u32>, disk: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
        match size {
            // A single segment, with a content size of four bytes.
            Some(size) => {
                frame.push(0xa0);
                frame.extend(size.to_le_bytes());
            }
            // A window of 1 KiB, and no content size.
            None => frame.extend([0x00, 0x00]),
        }
        let blocks: Vec<&[u8]> = disk.chunks(1 << 16).collect();
        for (index, block) in blocks.iter().enumerate() {
            let last = u32::from(index + 1 == blocks.len());
            let header = (u32::try_from(block.len()).expect("a small block") << 3) | last;
            frame.extend(&header.to_le_bytes()[..3]);
            frame.extend(*block);
        }
        frame
    }

    /// Returns the digest of `file`.
    fn digest(file: &[u8]) -> Digest {
        Digest(Sha256::digest(file).into())
    }

    /// Returns the disk made of `chunks`, a file declared with the digest `declared`.
    async fn made(
        chunks: Vec<Result<Bytes, crate::Error>>,
        declared: Digest,
    ) -> Result<Vec<u8>, Error> {
        let mut disk = Disk::new(stream::iter(chunks), declared, b"credential").await?;
        let mut written = vec![0; usize::try_from(disk.size()).expect("a small disk")];
        while let Some((at, run)) = disk.next().await? {
            assert!(run.len() <= 1 << 20, "a run of {} bytes", run.len());
            let at = usize::try_from(at).expect("a small disk");
            written[at..at + run.len()].copy_from_slice(&run);
        }
        Ok(written)
    }

    /// Returns `file` in chunks of `size` bytes.
    fn chunks(file: &[u8], size: usize) -> Vec<Result<Bytes, crate::Error>> {
        let chunks = file.chunks(size).map(Bytes::copy_from_slice);
        chunks.map(Ok).collect()
    }

    #[tokio::test]
    async fn a_disk_is_its_image_with_the_credential_on_its_esp() {
        let (raw, esp) = stamp::tests::disk(gpt::partition_types::EFI);
        let size = u32::try_from(raw.len()).expect("a small disk");
        let file = frame(Some(size), &raw);
        for size in [1000, 1 << 16, file.len()] {
            let written = made(chunks(&file, size), digest(&file)).await;
            let written = written.expect("a disk");
            assert_eq!(written.len(), raw.len());
            let (start, end) = (esp.start as usize, esp.end as usize);
            assert_eq!(written[..start], raw[..start]);
            assert_eq!(written[end..], raw[end..]);
            let (_, credential) = stamp::tests::read(io::Cursor::new(written[start..end].to_vec()));
            assert_eq!(credential.as_deref(), Some(&b"credential"[..]));
        }
    }

    #[tokio::test]
    async fn a_disk_is_whole_only_if_its_image_is_the_one_declared() {
        let (raw, _) = stamp::tests::disk(gpt::partition_types::EFI);
        let size = u32::try_from(raw.len()).expect("a small disk");
        let file = frame(Some(size), &raw);
        let other = digest(b"another image");
        let refused = made(chunks(&file, 1 << 16), other).await;
        assert_matches!(&refused, Err(Error::Digest { declared, found })
            if *declared == other && *found == digest(&file));
        assert!(!refused.expect_err("a refusal").is_transient());

        let mut followed = file.clone();
        followed.extend(b"more");
        let refused = made(chunks(&followed, 1 << 16), digest(&file)).await;
        assert_matches!(refused, Err(Error::Digest { .. }));

        let cut = &file[..file.len() - 1];
        let refused = made(chunks(cut, 1 << 16), digest(cut)).await;
        assert_matches!(refused, Err(Error::Invalid(_) | Error::Truncated));
    }

    #[tokio::test]
    async fn an_image_whose_connection_ends_early_may_be_fetched_again() {
        let (raw, _) = stamp::tests::disk(gpt::partition_types::EFI);
        let size = u32::try_from(raw.len()).expect("a small disk");
        let file = frame(Some(size), &raw);
        let mut chunks = chunks(&file, 1 << 16);
        chunks.truncate(3);
        chunks.push(Err(crate::Error::Unanswered {
            host: "images.example.org".to_owned(),
            source: ErrorCode::ConnectionTerminated,
        }));
        let failed = made(chunks, digest(&file)).await;
        assert!(failed.expect_err("a failure").is_transient());
    }

    #[tokio::test]
    async fn a_file_that_is_no_image_is_refused() {
        let refused = |file: Vec<u8>| async move {
            let declared = digest(&file);
            made(chunks(&file, 64), declared)
                .await
                .expect_err("a refusal")
        };
        assert_matches!(refused(Vec::new()).await, Error::Invalid(_));
        assert_matches!(refused(b"no zstd frame".to_vec()).await, Error::Invalid(_));
        assert_matches!(refused(frame(None, b"disk")).await, Error::Unsized);
        assert_matches!(refused(frame(Some(4), b"disk")).await, Error::Esp(_));
        assert_matches!(refused(frame(Some(5), b"disk")).await, Error::Size(5));
    }
}
