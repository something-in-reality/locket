//! A machine's image, as carried by the request that creates the machine. The image is a raw
//! disk compressed as a single zstd frame (RFC 8878) that specifies the disk's size. [`Image`]
//! reads and decompresses it in order from the request's stream, or from any other [`Source`].

use std::io::Read;

use locket::schema::{Error, Result};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use wasip3::wit_bindgen::{StreamReader, StreamResult};

/// The maximum number of bytes read, and decompressed, at a time.
const CHUNK: usize = 1 << 20;

/// The maximum size of a zstd frame header.
const HEADER: usize = 18;

/// The maximum size of a zstd block with its header, plus the checksum that follows a frame's
/// last block.
const BLOCK: usize = 3 + (128 << 10) + 4;

/// A source of an image's compressed bytes, in order.
#[expect(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Source {
    /// Returns the next compressed bytes, or `None` at the end.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if the bytes cannot be read, and [`Error::Retry`] if they cannot be
    /// read now.
    async fn read(&mut self) -> Result<Option<Vec<u8>>>;
}

impl Source for StreamReader<u8> {
    /// Returns the next bytes of the stream, or `None` once the writer has dropped it.
    async fn read(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let (result, chunk) = StreamReader::read(self, Vec::with_capacity(CHUNK)).await;
            if !chunk.is_empty() {
                return Ok(Some(chunk));
            }
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                return Ok(None);
            }
        }
    }
}

/// An image being read. [`Image::next`] returns the disk's bytes in order as it decompresses
/// them.
pub struct Image<S> {
    source: S,
    /// The bytes read so far. The bytes from `at` onward are not yet decompressed.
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
            .field("written", &self.written)
            .finish_non_exhaustive()
    }
}

impl<S: Source> Image<S> {
    /// Opens the image whose compressed bytes are read from `source`, and reads the frame header.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if `source` is empty, is not a zstd frame, or does not specify the disk
    /// size; also the errors of `source`.
    pub async fn new(source: S) -> Result<Image<S>> {
        let mut image = Image {
            source,
            input: Vec::new(),
            at: 0,
            decoder: FrameDecoder::new(),
            output: vec![0; CHUNK],
            written: 0,
        };
        while image.input.len() < HEADER && image.fill().await? {}
        if image.input.is_empty() {
            return Err(Error::Reject("request has no image".into()));
        }
        let mut header = image.input.as_slice();
        if let Err(error) = image.decoder.init(&mut header) {
            return Err(invalid(error));
        }
        image.at = image.input.len() - header.len();
        if image.size() == 0 {
            return Err(Error::Reject("image does not specify its disk size".into()));
        }
        Ok(image)
    }

    /// Returns the size of the disk in bytes, as specified by the image's frame.
    pub fn size(&self) -> u64 {
        self.decoder.content_size()
    }

    /// Returns the next bytes of the disk, or `None` at its end. One block is decompressed at a
    /// time, so the decoder stores only the frame's window and one block.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if the image is not a zstd frame, is truncated, or does not contain
    /// exactly the number of bytes its frame specifies; also the errors of its source.
    pub async fn next(&mut self) -> Result<Option<&[u8]>> {
        loop {
            let written = match self.decoder.read(&mut self.output) {
                Ok(written) => written,
                Err(error) => return Err(invalid(error)),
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
                return Err(Error::Reject("image is truncated".into()));
            }
            let decoded = self
                .decoder
                .decode_blocks(&mut block, BlockDecodingStrategy::UptoBlocks(1));
            self.at = self.input.len() - block.len();
            if let Err(error) = decoded {
                return Err(invalid(error));
            }
        }
    }

    /// Appends the source's next bytes to the input, after the bytes not yet decompressed, and
    /// returns whether there were any.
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

    /// Returns the error for an image whose size differs from the size its frame specifies.
    fn sized(&self) -> Error {
        Error::Reject(format!(
            "image size does not match the {} bytes in its header",
            self.size()
        ))
    }
}

/// Returns the error for an image whose frame is invalid.
fn invalid(error: impl std::fmt::Display) -> Error {
    Error::Reject(format!("invalid image: {error}"))
}
