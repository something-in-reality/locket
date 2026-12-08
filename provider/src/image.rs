//! The image a machine's disk is made from: a raw GPT disk compressed by zstd, read from `blob`
//! in ranges and decompressed as it is read.

use locket::blob::{self, CHUNK};
use locket::{Blob, Client, Error};
use ruzstd::decoding::FrameDecoder;

/// The media type of an image: a raw disk compressed by zstd (RFC 8878).
pub const MEDIA_TYPE: &str = "application/zstd";

/// An image being read: its disk's bytes in order, as [`Image::next`] decompresses them.
pub struct Image<'c, C> {
    client: &'c C,
    blob: Blob,
    /// The bytes of the blob read so far.
    read: u64,
    /// The bytes read and not yet decompressed.
    input: Vec<u8>,
    decoder: FrameDecoder,
    output: Vec<u8>,
}

impl<C> std::fmt::Debug for Image<'_, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image").field("blob", &self.blob).field("read", &self.read).finish()
    }
}

impl<'c, C: Client> Image<'c, C> {
    /// Opens `blob`, read through `client`, and reads its frame's header.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `blob` is not of [`MEDIA_TYPE`] or states no size of its disk,
    /// and the errors of `blob`'s reads.
    pub async fn open(client: &'c C, blob: &Blob) -> locket::Result<Image<'c, C>> {
        if blob.media_type != MEDIA_TYPE {
            return Err(Error::Reject(format!(
                "image {} is `{}`, not `{MEDIA_TYPE}`",
                blob.hash, blob.media_type
            )));
        }
        let mut image = Image {
            client,
            blob: blob.clone(),
            read: 0,
            input: Vec::new(),
            decoder: FrameDecoder::new(),
            output: vec![0; CHUNK as usize],
        };
        image.fill().await?;
        let mut header = image.input.as_slice();
        image.decoder.init(&mut header).map_err(|error| image.invalid(error))?;
        let used = image.input.len() - header.len();
        image.input.drain(..used);
        if image.size() == 0 {
            return Err(Error::Reject(format!("image {} states no size of its disk", blob.hash)));
        }
        Ok(image)
    }

    /// Returns the size of the disk in bytes, as the image's frame states it.
    pub fn size(&self) -> u64 {
        self.decoder.content_size()
    }

    /// Returns the disk's next bytes, or `None` at its end.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the image is no zstd frame or ends inside it, and the errors of
    /// `blob`'s reads.
    pub async fn next(&mut self) -> locket::Result<Option<&[u8]>> {
        loop {
            let (read, written) = self
                .decoder
                .decode_from_to(&self.input, &mut self.output)
                .map_err(|error| self.invalid(error))?;
            self.input.drain(..read);
            if written > 0 {
                return Ok(Some(&self.output[..written]));
            }
            if read > 0 {
                continue;
            }
            if self.decoder.is_finished() {
                return Ok(None);
            }
            if self.read == self.blob.size {
                return Err(Error::Reject(format!("image {} ends inside its frame", self.blob.hash)));
            }
            self.fill().await?;
        }
    }

    /// Reads the blob's next range into the input.
    async fn fill(&mut self) -> locket::Result<()> {
        let request = blob::Request::Read { hash: self.blob.hash, offset: self.read, len: CHUNK };
        match self.client.send(&request).await? {
            blob::Response::Bytes(bytes) if !bytes.is_empty() => {
                self.read += bytes.len() as u64;
                self.input.extend(bytes);
                Ok(())
            }
            _ => Err(Error::Reject(format!("image {} ends early", self.blob.hash))),
        }
    }

    /// Returns the error of an image whose frame is invalid.
    fn invalid(&self, error: impl std::fmt::Display) -> Error {
        Error::Reject(format!("image {} is invalid: {error}", self.blob.hash))
    }
}
