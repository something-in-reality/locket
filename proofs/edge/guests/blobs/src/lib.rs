//! A blob store in its one granted directory, `/blobs`. A blob is a file named by its BLAKE3 hash
//! in hex, beside its post-order bao outboard (`<hash>.obao`), with chunk groups of 16 KiB as
//! iroh-blobs uses. `answer` serves a range bao-encoded; `fetch` asks a peer for a blob a range at a
//! time and writes the chunk groups of each reply verified before any refused, to `<hash>.partial`,
//! whose length is the verified prefix a later fetch resumes from.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read as _, Seek as _, SeekFrom, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};

use bao_tree::io::BaoContentItem;
use bao_tree::io::outboard::PostOrderOutboard;
use bao_tree::io::sync::{DecodeResponseIter, encode_ranges, outboard_post_order};
use bao_tree::{BaoTree, BlockSize, ChunkNum, ChunkRanges};
use positioned_io::{ReadAt, Size};
use wit_bindgen::StreamResult;

wit_bindgen::generate!({ path: "wit", world: "edge:blobs/guest" });

/// The store's directory.
const DIRECTORY: &str = "/blobs";

/// Chunk groups of 16 chunks of 1 KiB: 16 KiB, as iroh-blobs.
const BLOCK: BlockSize = BlockSize::from_chunk_log(4);

/// The chunks one request of a fetch asks for: 1 MiB.
const RANGE: u64 = 1024;

/// The bytes one read of an added stream takes, and one buffered read or write of a file.
const BUFFER: usize = 1024 * 1024;

/// Names the files of adds in flight.
static ADDING: AtomicU64 = AtomicU64::new(0);

struct Blobs;

export!(Blobs);

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn path(name: impl std::fmt::Display) -> String {
    format!("{DIRECTORY}/{name}")
}

impl Guest for Blobs {
    async fn add(mut data: wit_bindgen::StreamReader<u8>) -> Result<(Vec<u8>, u64), String> {
        let adding = ADDING.fetch_add(1, Ordering::Relaxed);
        let (data_path, outboard_path) = (
            path(format_args!("adding-{adding}")),
            path(format_args!("adding-{adding}.obao")),
        );
        let mut file = BufWriter::with_capacity(BUFFER, File::create(&data_path).map_err(error)?);
        let mut size = 0u64;
        let mut buffer = Vec::with_capacity(BUFFER);
        loop {
            let (result, read) = data.read(buffer).await;
            file.write_all(&read).map_err(error)?;
            size += read.len() as u64;
            buffer = read;
            buffer.clear();
            if let StreamResult::Dropped = result {
                break;
            }
        }
        file.flush().map_err(error)?;
        drop(file);
        let hash = outboard(&data_path, &outboard_path, size)?;
        fs::rename(&data_path, path(hash.to_hex())).map_err(error)?;
        fs::rename(&outboard_path, path(format_args!("{}.obao", hash.to_hex()))).map_err(error)?;
        Ok((hash.as_bytes().to_vec(), size))
    }

    async fn answer(request: Vec<u8>) -> Result<Vec<u8>, String> {
        let (hash, start, end) = parse(&request)?;
        let mut data = File::open(path(hash.to_hex())).map_err(error)?;
        let size = data.metadata().map_err(error)?.len();
        // The range's bytes and the outboard (a 256th of the blob), each read whole: a WASI read
        // is a host call.
        let offset = (start * 1024).min(size);
        data.seek(SeekFrom::Start(offset)).map_err(error)?;
        let mut bytes = vec![0; ((end * 1024).min(size) - offset) as usize];
        data.read_exact(&mut bytes).map_err(error)?;
        let outboard = fs::read(path(format_args!("{}.obao", hash.to_hex()))).map_err(error)?;
        let outboard = PostOrderOutboard {
            root: hash,
            tree: BaoTree::new(size, BLOCK),
            data: outboard,
        };
        let ranges = ChunkRanges::from(ChunkNum(start)..ChunkNum(end));
        let mut reply = size.to_le_bytes().to_vec();
        // Not validated as it is encoded: the peer verifies each chunk group.
        let window = Window {
            offset,
            bytes,
            size,
        };
        encode_ranges(window, outboard, &ranges, &mut reply).map_err(error)?;
        Ok(reply)
    }

    async fn fetch(hash: Vec<u8>) -> Result<u64, String> {
        let hash: [u8; 32] = hash.try_into().map_err(|_| "a hash is 32 bytes")?;
        let root = blake3::Hash::from_bytes(hash);
        let complete = path(root.to_hex());
        if let Ok(metadata) = fs::metadata(&complete) {
            return Ok(metadata.len());
        }
        let partial = path(format_args!("{}.partial", root.to_hex()));
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&partial)
            .map_err(error)?;
        // Only verified chunk groups are written, in order: the file's length is the verified
        // prefix, a whole number of chunk groups until the last.
        let mut verified = file.metadata().map_err(error)?.len();
        let size = loop {
            let start = verified / 1024;
            let mut request = hash.to_vec();
            request.extend_from_slice(&start.to_le_bytes());
            request.extend_from_slice(&(start + RANGE).to_le_bytes());
            let reply = edge::blobs::peer::ask(request).await?;
            let (size, encoded) = reply.split_at_checked(8).ok_or("a reply states its size")?;
            let size = u64::from_le_bytes(size.try_into().expect("eight bytes"));
            let ranges = ChunkRanges::from(ChunkNum(start)..ChunkNum(start + RANGE));
            let tree = BaoTree::new(size, BLOCK);
            // The reply's verified chunk groups, contiguous from `verified`, written at once.
            let mut checked = Vec::with_capacity(RANGE as usize * 1024);
            let mut refused = None;
            for item in DecodeResponseIter::new(root, tree, encoded, &ranges) {
                match item {
                    Ok(BaoContentItem::Leaf(leaf)) => checked.extend_from_slice(&leaf.data),
                    Ok(BaoContentItem::Parent(_)) => {}
                    Err(error) => {
                        refused = Some(error);
                        break;
                    }
                }
            }
            file.seek(SeekFrom::Start(verified)).map_err(error)?;
            file.write_all(&checked).map_err(error)?;
            verified += checked.len() as u64;
            if let Some(refused) = refused {
                file.sync_data().map_err(error)?;
                return Err(format!(
                    "refused after {verified} bytes verified: {refused}"
                ));
            }
            if verified >= size {
                break size;
            }
        };
        drop(file);
        let outboard_path = path(format_args!("{}.obao", root.to_hex()));
        let computed = outboard(&partial, &outboard_path, size)?;
        if computed != root {
            return Err("the fetched blob's hash differs".into());
        }
        fs::rename(&partial, &complete).map_err(error)?;
        Ok(size)
    }
}

/// Writes the post-order outboard of the `size` bytes at `data` to `outboard`, a chunk group at a
/// time; returns their hash.
fn outboard(data: &str, outboard: &str, size: u64) -> Result<blake3::Hash, String> {
    let data = BufReader::with_capacity(BUFFER, File::open(data).map_err(error)?);
    let mut writer = BufWriter::with_capacity(BUFFER, File::create(outboard).map_err(error)?);
    let hash = outboard_post_order(data, BaoTree::new(size, BLOCK), &mut writer).map_err(error)?;
    writer.flush().map_err(error)?;
    Ok(hash)
}

/// Returns the hash, first chunk and end chunk a request states.
fn parse(request: &[u8]) -> Result<(blake3::Hash, u64, u64), String> {
    let request: &[u8; 48] = request.try_into().map_err(|_| "a request is 48 bytes")?;
    let hash = blake3::Hash::from_bytes(request[..32].try_into().expect("32 bytes"));
    let start = u64::from_le_bytes(request[32..40].try_into().expect("8 bytes"));
    let end = u64::from_le_bytes(request[40..].try_into().expect("8 bytes"));
    Ok((hash, start, end))
}

/// The bytes of a blob of `size` from `offset`, read at offsets.
struct Window {
    offset: u64,
    bytes: Vec<u8>,
    size: u64,
}

impl Size for Window {
    fn size(&self) -> io::Result<Option<u64>> {
        Ok(Some(self.size))
    }
}

impl ReadAt for Window {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let start = position
            .checked_sub(self.offset)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let rest = self.bytes.get(start as usize..).unwrap_or_default();
        let length = rest.len().min(buffer.len());
        buffer[..length].copy_from_slice(&rest[..length]);
        Ok(length)
    }
}
