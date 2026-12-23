//! The published image of a platform: where [`published`] says it is, and what the internet serves
//! there, a redirect to the file, as GitHub serves a release's. A machine's disk begins as the image,
//! and has the machine's credential on its ESP.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};
use std::sync::LazyLock;

use aws_lc_rs::digest::{SHA256, digest};
use bytes::Bytes;
use http::{StatusCode, header};
use schema::declaration::Digest;
use schema::declaration::Platform;

/// The host of a release's files, and the one that it redirects to.
pub(crate) const RELEASES: [&str; 2] = ["github.com", "release-assets.githubusercontent.com"];

/// The image, a zstd frame of a raw GPT disk, one for every platform.
static IMAGE: LazyLock<Bytes> = LazyLock::new(|| frame(&disk()).into());

/// Returns the published image of each Linux platform, as nix prints them.
#[must_use]
pub fn published() -> BTreeMap<Platform, manifest::Image> {
    let hash = digest(&SHA256, &IMAGE).as_ref().try_into();
    let hash = Digest(hash.expect("a SHA-256 digest of 32 bytes"));
    [Platform::Aarch64Linux, Platform::X8664Linux]
        .into_iter()
        .map(|platform| {
            let url = format!(
                "https://{}/example/locket/releases/download/image/base-{platform}.raw.zst",
                RELEASES[0]
            );
            (platform, manifest::Image { url, hash })
        })
        .collect()
}

pub(crate) fn answer(request: &http::Request<Bytes>) -> http::Response<Bytes> {
    let path = request.uri().path();
    let mut response = http::Response::new(Bytes::new());
    if !path.ends_with(".raw.zst") {
        *response.status_mut() = StatusCode::NOT_FOUND;
    } else if request.uri().host() == Some(RELEASES[0]) {
        *response.status_mut() = StatusCode::FOUND;
        let to = format!("https://{}{path}?signature=x", RELEASES[1]);
        let to = to.parse().expect("a URL is a header's value");
        response.headers_mut().insert(header::LOCATION, to);
    } else {
        *response.body_mut() = IMAGE.clone();
    }
    response
}

pub(crate) const DISK: usize = 4 << 20;

pub(crate) fn frame(disk: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xe0];
    frame.extend((disk.len() as u64).to_le_bytes());
    let blocks: Vec<&[u8]> = disk.chunks(1 << 16).collect();
    for (at, block) in blocks.iter().enumerate() {
        let last = u32::from(at + 1 == blocks.len());
        let header = last | ((block.len() as u32) << 3);
        frame.extend(&header.to_le_bytes()[..3]);
        frame.extend(*block);
    }
    frame
}

/// Returns a raw 4 MiB GPT disk with a new disk GUID, whose ESP is a FAT volume containing
/// `EFI/BOOT`.
pub(crate) fn disk() -> Vec<u8> {
    let mut disk = Cursor::new(vec![0; DISK]);
    let table = gpt::GptConfig::new().writable(true);
    let mut table = table.create_from_device(&mut disk, None).expect("a table");
    let id = table.add_partition("esp", 2 << 20, gpt::partition_types::EFI, 0, None);
    let esp = table.partitions()[&id.expect("a partition")].clone();
    table.write().expect("the table");
    let sector = gpt::disk::LogicalBlockSize::Lb512;
    let start = esp.bytes_start(sector).expect("its start") as usize;
    let end = start + esp.bytes_len(sector).expect("its length") as usize;
    let mut disk = disk.into_inner();
    let mut volume = Cursor::new(disk[start..end].to_vec());
    fatfs::format_volume(&mut volume, fatfs::FormatVolumeOptions::new()).expect("FAT");
    {
        let fat = fatfs::FileSystem::new(&mut volume, fatfs::FsOptions::new()).expect("FAT");
        fat.root_dir().create_dir("EFI").expect("a directory");
        fat.unmount().expect("unmounted");
    }
    disk[start..end].copy_from_slice(&volume.into_inner());
    disk
}

pub(crate) fn credential<V: std::io::Read + std::io::Write + std::io::Seek>(volume: V) -> Vec<u8> {
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
    let path = identity::Credential::<identity::Host>::PATH.strip_prefix("/boot/");
    let mut file = fat
        .root_dir()
        .open_file(path.expect("the ESP is mounted at `/boot`"))
        .expect("the credential's file");
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).expect("its bytes");
    bytes
}

pub(crate) fn esp(disk: Vec<u8>) -> Vec<u8> {
    let table = gpt::GptConfig::new()
        .writable(false)
        .open_from_device(Cursor::new(disk.clone()));
    let table = table.expect("a partition table");
    let sector = *table.logical_block_size();
    let esp = table
        .partitions()
        .values()
        .find(|partition| partition.part_type_guid == gpt::partition_types::EFI);
    let esp = esp.expect("an ESP");
    let start = esp.bytes_start(sector).expect("its start") as usize;
    disk[start..start + esp.bytes_len(sector).expect("its length") as usize].to_vec()
}

/// Returns the first `size` bytes of the disk in `archive`, the gzipped tar in which a provider
/// stages a disk for Compute Engine to import.
#[must_use]
pub(crate) fn staged(archive: &[u8], size: usize) -> Vec<u8> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    let mut entries = archive.entries().expect("a tar");
    let disk = entries.next().expect("the disk").expect("a tar's entry");
    let mut staged = Vec::new();
    disk.take(size as u64)
        .read_to_end(&mut staged)
        .expect("the disk's bytes");
    staged
}
