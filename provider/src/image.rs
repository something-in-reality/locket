//! A machine's image: a raw disk compressed by zstd (RFC 8878), whose frame states the disk's
//! size. It is a file of the release's directory of images, which the `locket` command's setting
//! [`IMAGES`] names, and is read and decompressed in order ([`Image`]).

use locket::filesystem::failed;
pub use locket::schema::setting::IMAGES;
use locket::schema::{Error, Hash, Result};
use ruzstd::decoding::FrameDecoder;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wasip3::wit_bindgen::{FutureReader, StreamReader, StreamResult};

/// The most bytes read, and decompressed, at a time.
const CHUNK: usize = 1 << 20;

/// The longest header of a zstd frame.
const HEADER: usize = 18;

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
    /// The bytes read and not yet decompressed.
    input: Vec<u8>,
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
            decoder: FrameDecoder::new(),
            output: vec![0; CHUNK],
            written: 0,
        };
        while image.input.len() < HEADER && image.fill().await? {}
        let mut header = image.input.as_slice();
        if let Err(error) = image.decoder.init(&mut header) {
            return Err(image.invalid(error));
        }
        let used = image.input.len() - header.len();
        image.input.drain(..used);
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

    /// Returns the disk's next bytes, or `None` at its end.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the image is no zstd frame, ends inside it, or holds other than
    /// the bytes its frame states; and the errors of its source.
    pub async fn next(&mut self) -> Result<Option<&[u8]>> {
        loop {
            let decoded = self.decoder.decode_from_to(&self.input, &mut self.output);
            let (read, written) = match decoded {
                Ok(decoded) => decoded,
                Err(error) => return Err(self.invalid(error)),
            };
            self.input.drain(..read);
            if written > 0 {
                self.written += written as u64;
                if self.written > self.size() {
                    return Err(self.sized());
                }
                return Ok(Some(&self.output[..written]));
            }
            if read > 0 {
                continue;
            }
            if self.decoder.is_finished() {
                if self.written != self.size() {
                    return Err(self.sized());
                }
                return Ok(None);
            }
            if !self.fill().await? {
                return Err(Error::Reject(format!(
                    "image `{}` ends inside its frame",
                    self.name
                )));
            }
        }
    }

    /// Reads the source's next bytes into the input; returns whether there were any.
    async fn fill(&mut self) -> Result<bool> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Compressed bytes held in memory, read in pieces of a few bytes.
    struct Pieces(Vec<Vec<u8>>);

    impl Source for Pieces {
        async fn read(&mut self) -> Result<Option<Vec<u8>>> {
            Ok((!self.0.is_empty()).then(|| self.0.remove(0)))
        }
    }

    /// Returns a zstd frame of `disk` in raw blocks, stating its size.
    fn frame(disk: &[u8]) -> Vec<u8> {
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

    /// Returns the disk `image` decompresses to.
    fn decompress(image: Vec<u8>, piece: usize) -> Result<Vec<u8>> {
        let pieces = Pieces(image.chunks(piece).map(<[u8]>::to_vec).collect());
        ready(async {
            let mut image = Image::new("disk.raw.zst", pieces).await?;
            let mut disk = Vec::new();
            while let Some(bytes) = image.next().await? {
                disk.extend(bytes);
            }
            Ok(disk)
        })
    }

    /// Returns what `future`, which never waits, resolves to.
    fn ready<T>(future: impl Future<Output = T>) -> T {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match std::pin::pin!(future).poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("the source answers at once"),
        }
    }

    // An image decompresses to its disk, whatever the pieces its bytes arrive in.
    #[test]
    fn an_image_decompresses_to_its_disk_in_order() {
        let disk: Vec<u8> = (0..200_000u32).map(|at| (at % 251) as u8).collect();
        for piece in [3, 4096, usize::MAX] {
            assert_eq!(decompress(frame(&disk), piece).as_deref(), Ok(&disk[..]));
        }
    }

    // An image that ends inside its frame, or is no frame, is refused.
    #[test]
    fn an_image_cut_short_or_of_no_frame_is_refused() {
        let image = frame(&[7; 1000]);
        assert!(matches!(
            decompress(image[..500].to_vec(), 64),
            Err(Error::Reject(_))
        ));
        assert!(matches!(
            decompress(b"not an image at all".to_vec(), 64),
            Err(Error::Reject(_))
        ));
    }
}
