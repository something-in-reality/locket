//! A machine's image, as the request that makes the machine carries it: a raw disk compressed as
//! one zstd frame (RFC 8878) that states the disk's size, read and decompressed in order
//! ([`Image`]) from the request's stream, or any other [`Source`].

use std::io::Read;

use locket::schema::{Error, Result};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use wasip3::wit_bindgen::{StreamReader, StreamResult};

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

impl Source for StreamReader<u8> {
    /// Returns the stream's next bytes, or `None` once its writer has dropped it.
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

/// An image being read: its disk's bytes in order, as [`Image::next`] decompresses them.
pub struct Image<S> {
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
            .field("written", &self.written)
            .finish_non_exhaustive()
    }
}

impl<S: Source> Image<S> {
    /// Opens the image whose compressed bytes `source` reads, and reads its frame's header.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `source` holds no bytes, is no zstd frame or states no size of its
    /// disk, and the errors of `source`.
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
            return Err(Error::Reject("the request carries no image".into()));
        }
        let mut header = image.input.as_slice();
        if let Err(error) = image.decoder.init(&mut header) {
            return Err(invalid(error));
        }
        image.at = image.input.len() - header.len();
        if image.size() == 0 {
            return Err(Error::Reject("the image states no size of its disk".into()));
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
                return Err(Error::Reject("the image ends inside its frame".into()));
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

    /// Returns the error of an image that holds other than the bytes its frame states.
    fn sized(&self) -> Error {
        Error::Reject(format!(
            "the image holds other than the {} bytes its frame states",
            self.size()
        ))
    }
}

/// Returns the error of an image whose frame is invalid.
fn invalid(error: impl std::fmt::Display) -> Error {
    Error::Reject(format!("the image is invalid: {error}"))
}
