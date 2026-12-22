//! A platform's image: the file at a URL that the declaration names, a raw disk compressed as one
//! zstd frame (RFC 8878) that says the disk's size. [`Image`] decompresses it as it arrives.

use std::fmt;
use std::io::Read as _;

use bytes::Bytes;
use futures::{Stream, StreamExt as _};
use locket::schema::declaration::Digest;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use sha2::{Digest as _, Sha256};

use super::Error;

/// The number of the disk's bytes decompressed at a time.
const CHUNK: usize = 1 << 20;

/// The maximum size of a zstd frame header.
const HEADER: usize = 18;

/// The maximum size of a zstd block with its header, plus the checksum that follows a frame's
/// last block.
const BLOCK: usize = 3 + (128 << 10) + 4;

/// An image being read from `file`, the chunks of its compressed bytes.
pub(super) struct Image<S> {
    file: S,
    /// The SHA-256 of the bytes read so far, and the one the file has as declared.
    read: Sha256,
    declared: Digest,
    /// The bytes read so far. The bytes from `at` onward are not yet decompressed.
    input: Vec<u8>,
    at: usize,
    decoder: FrameDecoder,
    output: Vec<u8>,
    /// The disk's bytes decompressed so far.
    written: u64,
}

impl<S> fmt::Debug for Image<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("declared", &self.declared)
            .field("written", &self.written)
            .finish_non_exhaustive()
    }
}

impl<S: Stream<Item = Result<Bytes, crate::Error>> + Unpin> Image<S> {
    /// Opens the image in `file`, whose digest is declared as `declared`, and reads the header of
    /// its frame.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `file` is not a zstd frame, [`Error::Unsized`] if its frame does
    /// not say the disk's size, and the failure of `file`.
    pub(super) async fn new(file: S, declared: Digest) -> Result<Image<S>, Error> {
        let mut image = Image {
            file,
            read: Sha256::new(),
            declared,
            input: Vec::new(),
            at: 0,
            decoder: FrameDecoder::new(),
            output: vec![0; CHUNK],
            written: 0,
        };
        while image.input.len() < HEADER && image.fill().await? {}
        let mut header = image.input.as_slice();
        image.decoder.init(&mut header).map_err(Error::Invalid)?;
        image.at = image.input.len() - header.len();
        if image.size() == 0 {
            return Err(Error::Unsized);
        }
        Ok(image)
    }

    /// Returns the size of the disk in bytes, as the image's frame says.
    pub(super) fn size(&self) -> u64 {
        self.decoder.content_size()
    }

    /// Returns the next bytes of the disk, or `None` at its end, once the file is read whole and is
    /// the one declared. One block is decompressed at a time, so the decoder stores only the frame's
    /// window and one block.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] or [`Error::Read`] if the image is not a valid zstd frame,
    /// [`Error::Truncated`] if it ends before its frame, [`Error::Size`] if it does not contain the
    /// number of bytes its frame says, [`Error::Digest`] if the file is not the one declared, and the
    /// failure of the file.
    pub(super) async fn next(&mut self) -> Result<Option<&[u8]>, Error> {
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
                return self.finish().await.map(|()| None);
            }
            while self.input.len() - self.at < BLOCK && self.fill().await? {}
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

    /// Reads the rest of the file, and checks that the whole of it is the one declared.
    async fn finish(&mut self) -> Result<(), Error> {
        while self.fill().await? {
            self.input.clear();
        }
        let found = Digest(self.read.clone().finalize().into());
        if found == self.declared {
            Ok(())
        } else {
            let declared = self.declared;
            Err(Error::Digest { declared, found })
        }
    }

    /// Appends the file's next bytes to the input, after the bytes not yet decompressed, and returns
    /// whether there were any.
    async fn fill(&mut self) -> Result<bool, Error> {
        self.input.drain(..self.at);
        self.at = 0;
        let Some(bytes) = self.file.next().await.transpose()? else {
            return Ok(false);
        };
        self.read.update(&bytes);
        self.input.extend_from_slice(&bytes);
        Ok(true)
    }
}
