//! A machine's image, as carried by the request that creates the machine. The image is a raw
//! disk compressed as a single zstd frame (RFC 8878) that specifies the disk's size. [`Image`]
//! reads and decompresses it in order from the request's stream, or from any other [`Source`].

use std::io::{self, Read};

use locket::schema::Transient;
use ruzstd::decoding::errors::FrameDecoderError;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use wasip3::wit_bindgen::{StreamReader, StreamResult};

/// The maximum number of bytes read, and decompressed, at a time.
const CHUNK: usize = 1 << 20;

/// The maximum size of a zstd frame header.
const HEADER: usize = 18;

/// The maximum size of a zstd block with its header, plus the checksum that follows a frame's
/// last block.
const BLOCK: usize = 3 + (128 << 10) + 4;

/// Why an image cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The request carries no image.
    #[error("request has no image")]
    Empty,
    /// The image's frame does not specify the disk's size.
    #[error("image does not specify its disk size")]
    Unsized,
    /// The image is not a zstd frame.
    #[error("invalid image")]
    Invalid(#[source] FrameDecoderError),
    /// The decompressed bytes cannot be read from the decoder.
    #[error("failed to decompress the image")]
    Read(#[source] io::Error),
    /// The image ends before its frame does.
    #[error("image is truncated")]
    Truncated,
    /// The image's disk is not the size its frame specifies.
    #[error("image size does not match the {0} bytes in its header")]
    Size(u64),
}

impl Transient for Error {
    /// Returns `false`: the same image is refused again.
    fn is_transient(&self) -> bool {
        false
    }
}

/// A source of an image's compressed bytes, in order.
#[expect(
    async_fn_in_trait,
    reason = "a component's futures stay on its one thread"
)]
pub trait Source {
    /// Returns the next compressed bytes, or `None` at the end.
    async fn read(&mut self) -> Option<Vec<u8>>;
}

impl Source for StreamReader<u8> {
    /// Returns the next bytes of the stream, or `None` once the writer has dropped it.
    async fn read(&mut self) -> Option<Vec<u8>> {
        loop {
            let (result, chunk) = StreamReader::read(self, Vec::with_capacity(CHUNK)).await;
            if !chunk.is_empty() {
                return Some(chunk);
            }
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                return None;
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
    /// [`Error::Empty`] if `source` is empty, [`Error::Invalid`] if it is not a zstd frame, and
    /// [`Error::Unsized`] if its frame does not specify the disk size.
    pub async fn new(source: S) -> Result<Image<S>, Error> {
        let mut image = Image {
            source,
            input: Vec::new(),
            at: 0,
            decoder: FrameDecoder::new(),
            output: vec![0; CHUNK],
            written: 0,
        };
        while image.input.len() < HEADER && image.fill().await {}
        if image.input.is_empty() {
            return Err(Error::Empty);
        }
        let mut header = image.input.as_slice();
        image.decoder.init(&mut header).map_err(Error::Invalid)?;
        image.at = image.input.len() - header.len();
        if image.size() == 0 {
            return Err(Error::Unsized);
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
    /// [`Error::Invalid`] or [`Error::Read`] if the image is not a valid zstd frame,
    /// [`Error::Truncated`] if it ends before its frame, and [`Error::Size`] if it does not
    /// contain exactly the number of bytes its frame specifies.
    pub async fn next(&mut self) -> Result<Option<&[u8]>, Error> {
        loop {
            let written = self.decoder.read(&mut self.output).map_err(Error::Read)?;
            if written > 0 {
                self.written += written as u64;
                if self.written > self.size() {
                    return Err(Error::Size(self.size()));
                }
                return Ok(Some(&self.output[..written]));
            }
            if self.decoder.is_finished() {
                if self.written != self.size() {
                    return Err(Error::Size(self.size()));
                }
                return Ok(None);
            }
            while self.input.len() - self.at < BLOCK && self.fill().await {}
            let mut block = &self.input[self.at..];
            if block.is_empty() {
                return Err(Error::Truncated);
            }
            let decoded = self
                .decoder
                .decode_blocks(&mut block, BlockDecodingStrategy::UptoBlocks(1));
            self.at = self.input.len() - block.len();
            decoded.map_err(Error::Invalid)?;
        }
    }

    /// Appends the source's next bytes to the input, after the bytes not yet decompressed, and
    /// returns whether there were any.
    async fn fill(&mut self) -> bool {
        self.input.drain(..self.at);
        self.at = 0;
        match self.source.read().await {
            Some(bytes) => {
                self.input.extend(bytes);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::VecDeque;

    use super::{Error, Image, Source};

    /// The compressed bytes of an image, in the chunks a request's stream delivers.
    struct Chunks(VecDeque<Vec<u8>>);

    impl Source for Chunks {
        async fn read(&mut self) -> Option<Vec<u8>> {
            self.0.pop_front()
        }
    }

    /// Returns `frame` in chunks of `size` bytes.
    fn chunks(frame: &[u8], size: usize) -> Chunks {
        Chunks(frame.chunks(size).map(<[u8]>::to_vec).collect())
    }

    /// Returns a zstd frame whose header specifies a disk of `size` bytes, if any, and whose one
    /// raw block holds `disk`.
    fn frame(size: Option<u8>, disk: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
        match size {
            // A single segment with a one-byte content size.
            Some(size) => frame.extend([0x20, size]),
            // A window of 1 KiB, and no content size.
            None => frame.extend([0x00, 0x00]),
        }
        let header = (u32::try_from(disk.len()).expect("a small block") << 3) | 1;
        frame.extend(&header.to_le_bytes()[..3]);
        frame.extend(disk);
        frame
    }

    /// Returns the disk read from `source`.
    async fn read(source: Chunks) -> Result<Vec<u8>, Error> {
        let mut image = Image::new(source).await?;
        let mut disk = Vec::new();
        while let Some(bytes) = image.next().await? {
            disk.extend(bytes);
        }
        Ok(disk)
    }

    #[tokio::test]
    async fn an_image_is_decompressed_in_order_across_the_streams_chunks() {
        let image = frame(Some(4), b"disk");
        assert_eq!(read(chunks(&image, 3)).await.expect("an image"), b"disk");
    }

    #[tokio::test]
    async fn an_image_specifies_its_disks_size() {
        let image = Image::new(chunks(&frame(Some(4), b"disk"), 64)).await;
        assert_eq!(image.expect("an image").size(), 4);
    }

    #[tokio::test]
    async fn a_request_without_an_image_is_refused() {
        assert_matches!(read(Chunks(VecDeque::new())).await, Err(Error::Empty));
    }

    #[tokio::test]
    async fn an_image_that_does_not_specify_its_size_is_refused() {
        let image = frame(None, b"disk");
        assert_matches!(read(chunks(&image, 64)).await, Err(Error::Unsized));
    }

    #[tokio::test]
    async fn bytes_that_are_not_a_zstd_frame_are_refused() {
        let image = b"not a zstd frame".to_vec();
        assert_matches!(read(chunks(&image, 64)).await, Err(Error::Invalid(_)));
    }

    #[tokio::test]
    async fn an_image_that_ends_before_its_frame_is_truncated() {
        let mut image = frame(Some(4), b"disk");
        image.truncate(6);
        assert_matches!(read(chunks(&image, 64)).await, Err(Error::Truncated));
    }

    #[tokio::test]
    async fn an_image_smaller_than_its_header_specifies_is_refused() {
        let image = frame(Some(5), b"disk");
        assert_matches!(read(chunks(&image, 64)).await, Err(Error::Size(5)));
    }
}
