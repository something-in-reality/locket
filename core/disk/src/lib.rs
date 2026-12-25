//! A new machine's disk: the image of its platform, with its host's credential written on it.
//!
//! The bytes are fetched, decompressed, stamped and sent as they pass, so a disk of any size is never
//! stored whole. Only its end shows whether its image is the one declared, so a controller completes a
//! machine only then.

mod image;
mod stamp;

use std::{io, vec};

use bytes::Bytes;
use futures::Stream;
use locket::schema::Transient;
use locket::schema::declaration::Digest;
use ruzstd::decoding::errors::FrameDecoderError;

use image::Image;
pub use stamp::Run;
use stamp::Stamp;

/// What is lost with a machine that is deleted, as the change that deletes it says.
pub const CONTENTS: &str = "everything on its disk";

/// Why a disk cannot be made of an image.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Fetch(#[from] provider::Error),
    #[error("invalid image")]
    Invalid(#[source] FrameDecoderError),
    #[error("image does not specify its disk size")]
    Unsized,
    #[error("failed to decompress the image")]
    Read(#[source] io::Error),
    #[error("image is truncated")]
    Truncated,
    #[error("image size does not match the {0} bytes in its header")]
    Size(u64),
    #[error("image has the digest {found}, and {declared} is declared")]
    Digest { declared: Digest, found: Digest },
    #[error("failed to write the credential on the image's ESP")]
    Esp(#[source] io::Error),
}

impl Transient for Error {
    fn is_transient(&self) -> bool {
        matches!(self, Error::Fetch(error) if error.is_transient())
    }
}

/// The disk of a new machine, read in order from `S`, the chunks of its image's file.
#[derive(Debug)]
pub struct Disk<S> {
    image: Image<S>,
    stamp: Stamp,
    runs: vec::IntoIter<Run>,
}

/// Opens the disk whose image is the file at `url`, of the digest `digest`, with `credential` written on
/// it.
pub async fn fetch(
    url: &str,
    digest: Digest,
    credential: &[u8],
) -> Result<Disk<impl Stream<Item = Result<Bytes, provider::Error>> + Unpin>, Error> {
    Disk::new(provider::http::fetch(url).await?, digest, credential).await
}

impl<S: Stream<Item = Result<Bytes, provider::Error>> + Unpin> Disk<S> {
    /// Opens the disk whose image is `file`, of the digest `digest`, with `credential` written on it.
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

    /// Returns the next run of the disk, in order and at most 1 MiB, or `None` once it is whole and its
    /// image is the one declared. The bytes between two runs are zeros. The ESP is in memory until it is
    /// whole.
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
    use std::io::{Cursor, Read as _, Write as _};
    use std::ops::Range;

    use futures::stream;
    use gpt::disk::LogicalBlockSize;
    use gpt::partition_types::{EFI, LINUX_FS, Type};
    use sha2::{Digest as _, Sha256};

    use super::*;

    const CREDENTIAL: &str = "loader/credentials/locket.cred";

    /// Returns a raw GPT disk of 4 MiB whose one partition, of `kind`, is a FAT volume with a file `old` and
    /// another credential, and that partition's bytes.
    fn raw(kind: Type) -> (Vec<u8>, Range<usize>) {
        const SECTOR: LogicalBlockSize = LogicalBlockSize::Lb512;
        let mut disk = Cursor::new(vec![0; 4 << 20]);
        let table = gpt::GptConfig::new().writable(true);
        let mut table = table.create_from_device(&mut disk, None).expect("a table");
        let id = table.add_partition("esp", 2 << 20, kind, 0, None);
        let partition = table.partitions()[&id.expect("a partition")].clone();
        table.write().expect("the table");
        let start = partition.bytes_start(SECTOR).expect("its start") as usize;
        let bytes = start..start + partition.bytes_len(SECTOR).expect("its length") as usize;
        let mut disk = disk.into_inner();
        let mut esp = Cursor::new(&mut disk[bytes.clone()]);
        fatfs::format_volume(&mut esp, fatfs::FormatVolumeOptions::new()).expect("FAT");
        let fat = fatfs::FileSystem::new(&mut esp, fatfs::FsOptions::new()).expect("FAT");
        for directory in ["loader", "loader/credentials"] {
            fat.root_dir().create_dir(directory).expect("a directory");
        }
        for name in ["old", CREDENTIAL] {
            let mut file = fat.root_dir().create_file(name).expect("a file");
            file.write_all(b"what was there before").expect("written");
        }
        fat.unmount().expect("unmounted");
        (disk, bytes)
    }

    /// Returns a zstd frame whose header says that its disk has `size` bytes, if any, and whose raw blocks
    /// hold `disk`.
    fn frame(size: Option<usize>, disk: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
        match size {
            // A single segment, with a content size of four bytes.
            Some(size) => {
                frame.push(0xa0);
                frame.extend(&size.to_le_bytes()[..4]);
            }
            // A window of 1 KiB, and no content size.
            None => frame.extend([0x00, 0x00]),
        }
        let blocks: Vec<&[u8]> = disk.chunks(1 << 16).collect();
        for (index, block) in blocks.iter().enumerate() {
            let header = (block.len() << 3) | usize::from(index + 1 == blocks.len());
            frame.extend(&header.to_le_bytes()[..3]);
            frame.extend(*block);
        }
        frame
    }

    fn digest(file: &[u8]) -> Digest {
        Digest(Sha256::digest(file).into())
    }

    /// Returns the disk made of `file` in chunks of `size` bytes, where `declared` is the digest of the
    /// image.
    async fn made(file: &[u8], size: usize, declared: Digest) -> Result<Vec<u8>, Error> {
        let chunks = file.chunks(size).map(Bytes::copy_from_slice).map(Ok);
        let mut disk = Disk::new(stream::iter(chunks), declared, b"credential").await?;
        let mut written = vec![0; disk.size() as usize];
        while let Some((at, run)) = disk.next().await? {
            assert!(run.len() <= 1 << 20, "a run of {} bytes", run.len());
            written[at as usize..at as usize + run.len()].copy_from_slice(&run);
        }
        Ok(written)
    }

    #[tokio::test]
    async fn a_disk_is_its_image_with_the_credential_on_its_esp() {
        let (raw, esp) = raw(EFI);
        let file = frame(Some(raw.len()), &raw);
        for size in [1000, 1 << 16, file.len()] {
            let mut written = made(&file, size, digest(&file)).await.expect("a disk");
            let fat = Cursor::new(&mut written[esp.clone()]);
            let fat = fatfs::FileSystem::new(fat, fatfs::FsOptions::new()).expect("a FAT volume");
            let read = |name| {
                let mut read = String::new();
                let mut file = fat.root_dir().open_file(name).expect("a file");
                file.read_to_string(&mut read).expect("its text");
                read
            };
            assert_eq!(read(CREDENTIAL), "credential");
            assert_eq!(read("old"), "what was there before");
            drop(fat);
            assert_eq!(written[..esp.start], raw[..esp.start]);
            assert_eq!(written[esp.end..], raw[esp.end..]);
        }
    }

    #[tokio::test]
    async fn a_file_that_is_not_the_declared_image_makes_no_disk() {
        let (raw, _) = raw(EFI);
        let file = frame(Some(raw.len()), &raw);
        let refused = made(&file, 1 << 16, digest(b"another image")).await;
        assert_matches!(refused, Err(Error::Digest { .. }));
        let followed = [&file[..], b"more"].concat();
        let refused = made(&followed, 1 << 16, digest(&file)).await;
        assert_matches!(refused, Err(Error::Digest { .. }));
        let cut = &file[..file.len() - 1];
        let refused = made(cut, 1 << 16, digest(cut)).await;
        assert_matches!(refused, Err(Error::Invalid(_) | Error::Truncated));
    }

    #[tokio::test]
    async fn a_file_that_is_no_image_makes_no_disk() {
        let refused = async |file: &[u8]| made(file, 64, digest(file)).await.expect_err("no image");
        assert_matches!(refused(b"").await, Error::Invalid(_));
        assert_matches!(refused(b"no zstd frame").await, Error::Invalid(_));
        assert_matches!(refused(&frame(None, b"disk")).await, Error::Unsized);
        assert_matches!(refused(&frame(Some(5), b"disk")).await, Error::Size(5));
        assert_matches!(refused(&frame(Some(4), b"disk")).await, Error::Esp(_));
        let (raw, _) = raw(LINUX_FS);
        let without = frame(Some(raw.len()), &raw);
        assert_matches!(refused(&without).await, Error::Esp(_));
    }
}
