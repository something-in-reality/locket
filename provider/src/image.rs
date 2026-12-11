//! A machine's image: a raw disk compressed by zstd (RFC 8878), whose frame states the disk's
//! size. It is a file of the release's directory of images, which the `locket` command's setting
//! [`IMAGES`] names, and is read and decompressed in order ([`Image`]).

use locket::filesystem::failed;
use locket::schema::object::Hash;
pub use locket::schema::setting::IMAGES;
use locket::schema::{Error, Result};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use std::io::Read;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wasip3::wit_bindgen::{FutureReader, StreamReader, StreamResult};

/// The most bytes read, and decompressed, at a time.
const CHUNK: usize = 1 << 20;

/// The longest header of a zstd frame.
const HEADER: usize = 18;

/// The longest block of a zstd frame with its header, and the checksum after a frame's last.
const BLOCK: usize = 3 + (128 << 10) + 4;

/// Where an image's compressed bytes come from, in order.
#[allow(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Source {
    /// Returns the next compressed bytes, or `None` at their end.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the bytes cannot be read, and [`Error::Retry`] where they cannot
    /// be read now.
    async fn read(&mut self) -> Result<Option<Vec<u8>>>;
}

/// An image being read: its disk's bytes in order, as [`Image::next`] decompresses them.
pub struct Image<S> {
    name: String,
    source: S,
    /// The bytes read, of which those from `at` are not yet decompressed.
    input: Vec<u8>,
    at: usize,
    decoder: FrameDecoder,
    output: Vec<u8>,
    /// The disk's bytes decompressed so far.
    written: u64,
}

impl<S> std::fmt::Debug for Image<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("name", &self.name)
            .field("written", &self.written)
            .finish()
    }
}

impl<S: Source> Image<S> {
    /// Opens the image `name`, whose compressed bytes `source` reads, and reads its frame's
    /// header.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the image is no zstd frame or states no size of its disk, and the
    /// errors of `source`.
    pub async fn new(name: &str, source: S) -> Result<Image<S>> {
        let mut image = Image {
            name: name.to_owned(),
            source,
            input: Vec::new(),
            at: 0,
            decoder: FrameDecoder::new(),
            output: vec![0; CHUNK],
            written: 0,
        };
        while image.input.len() < HEADER && image.fill().await? {}
        let mut header = image.input.as_slice();
        if let Err(error) = image.decoder.init(&mut header) {
            return Err(image.invalid(error));
        }
        image.at = image.input.len() - header.len();
        if image.size() == 0 {
            return Err(Error::Reject(format!(
                "image `{name}` states no size of its disk"
            )));
        }
        Ok(image)
    }

    /// Returns the size of the disk in bytes, as the image's frame states it.
    pub fn size(&self) -> u64 {
        self.decoder.content_size()
    }

    /// Returns the disk's next bytes, or `None` at its end. One block is decompressed at a time,
    /// so the decoder holds the frame's window and a block.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the image is no zstd frame, ends inside it, or holds other than
    /// the bytes its frame states; and the errors of its source.
    pub async fn next(&mut self) -> Result<Option<&[u8]>> {
        loop {
            let written = match self.decoder.read(&mut self.output) {
                Ok(written) => written,
                Err(error) => return Err(self.invalid(error)),
            };
            if written > 0 {
                self.written += written as u64;
                if self.written > self.size() {
                    return Err(self.sized());
                }
                return Ok(Some(&self.output[..written]));
            }
            if self.decoder.is_finished() {
                if self.written != self.size() {
                    return Err(self.sized());
                }
                return Ok(None);
            }
            while self.input.len() - self.at < BLOCK && self.fill().await? {}
            let mut block = &self.input[self.at..];
            if block.is_empty() {
                return Err(Error::Reject(format!(
                    "image `{}` ends inside its frame",
                    self.name
                )));
            }
            let decoded = self
                .decoder
                .decode_blocks(&mut block, BlockDecodingStrategy::UptoBlocks(1));
            self.at = self.input.len() - block.len();
            if let Err(error) = decoded {
                return Err(self.invalid(error));
            }
        }
    }

    /// Reads the source's next bytes into the input, after those not yet decompressed; returns
    /// whether there were any.
    async fn fill(&mut self) -> Result<bool> {
        self.input.drain(..self.at);
        self.at = 0;
        match self.source.read().await? {
            Some(bytes) => {
                self.input.extend(bytes);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Returns the error of an image whose frame is invalid.
    fn invalid(&self, error: impl std::fmt::Display) -> Error {
        Error::Reject(format!("image `{}` is invalid: {error}", self.name))
    }

    /// Returns the error of an image that holds other than the bytes its frame states.
    fn sized(&self) -> Error {
        let (name, size) = (&self.name, self.size());
        Error::Reject(format!(
            "image `{name}` holds other than the {size} bytes its frame states"
        ))
    }
}

/// A file of a directory, read in order from its start.
pub struct File {
    name: String,
    stream: StreamReader<u8>,
    /// How the read ended; `None` once told.
    end: Option<FutureReader<std::result::Result<(), ErrorCode>>>,
    /// Held while the file is read.
    _descriptor: Descriptor,
}

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("File")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl File {
    /// Opens the file `name` of `directory` to read.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `name` is no file's name of the directory itself, or the
    /// directory holds no such file; [`Error::Retry`] where it cannot be opened now.
    pub async fn open(directory: &Descriptor, name: &str) -> Result<File> {
        if name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) {
            return Err(Error::Reject(format!(
                "`{name}` names no file of the images"
            )));
        }
        let opened = directory
            .open_at(
                PathFlags::empty(),
                name.to_owned(),
                OpenFlags::empty(),
                DescriptorFlags::READ,
            )
            .await;
        let descriptor = match opened {
            Ok(descriptor) => descriptor,
            Err(ErrorCode::NoEntry) => return Err(Error::Reject(format!("no image `{name}`"))),
            Err(code) => return Err(failed(&format!("open image `{name}`"), code)),
        };
        let (stream, end) = descriptor.read_via_stream(0);
        Ok(File {
            name: name.to_owned(),
            stream,
            end: Some(end),
            _descriptor: descriptor,
        })
    }
}

impl Source for File {
    async fn read(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let (result, chunk) = self.stream.read(Vec::with_capacity(CHUNK)).await;
            if !chunk.is_empty() {
                return Ok(Some(chunk));
            }
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                if let Some(end) = self.end.take() {
                    let action = format!("read image `{}`", self.name);
                    end.await.map_err(|code| failed(&action, code))?;
                }
                return Ok(None);
            }
        }
    }
}

/// Opens the image `name` of `directory`.
///
/// # Errors
///
/// As [`File::open`] and [`Image::new`].
pub async fn open(directory: &Descriptor, name: &str) -> Result<Image<File>> {
    Image::new(name, File::open(directory, name).await?).await
}

/// Returns the BLAKE3 hash of the image `name` of `directory` as it is compressed: the name of
/// its content.
///
/// # Errors
///
/// As [`File::open`] and [`File::read`](Source::read).
pub async fn hash(directory: &Descriptor, name: &str) -> Result<Hash> {
    let mut file = File::open(directory, name).await?;
    let mut hasher = blake3::Hasher::new();
    while let Some(bytes) = file.read().await? {
        hasher.update(&bytes);
    }
    Ok(Hash(*hasher.finalize().as_bytes()))
}
