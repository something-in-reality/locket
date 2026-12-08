//! The stream `nix-store --export` writes: [`read`].
//!
//! It is each path of a closure, references first, as `1`, the path's NAR, the number
//! `0x4558494e`, the path, its references and its deriver (`""` for none), then `0`, or `1` and a
//! signature nix no longer writes; and `0` after the last path.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::io::AsyncRead;

use crate::error::{Error, Result};
use crate::nar::{Hashed, Parser};
use crate::path_info::PathInfo;
use crate::wire;

/// The number that follows each path's NAR.
const MAGIC: u64 = 0x4558_494e;

/// A path of an export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    /// What the store records of it, as the export states it: it carries no content address.
    pub info: PathInfo,
    /// Where its NAR starts in the export, in bytes.
    pub offset: u64,
}

/// Reads the export `reader` reads to its end, and returns each path, with where its NAR is, in
/// the export's order.
///
/// Each NAR is hashed as it streams past and none is held, so an export of any length reads in
/// bounded memory.
///
/// # Errors
///
/// Returns [`Error::Export`] or [`Error::Nar`] where the content is not an export, and
/// [`Error::Source`] where it fails to read.
pub async fn read(reader: impl AsyncRead + Unpin) -> Result<Vec<Exported>> {
    let mut reader = Counted {
        inner: reader,
        count: 0,
    };
    let mut paths = Vec::new();
    loop {
        match wire::number(&mut reader).await.map_err(source)? {
            0 => return Ok(paths),
            1 => {}
            found => {
                return Err(Error::Export(format!(
                    "expected a path's mark, found {found}"
                )));
            }
        }
        let offset = reader.count;
        let mut hashed = Hashed::new(&mut reader);
        let mut parser = Parser::new(&mut hashed);
        while parser.next().await?.is_some() {}
        let (nar_hash, nar_size) = hashed.finish();
        let trailer = async {
            let magic = wire::number(&mut reader).await?;
            let path = wire::string(&mut reader).await?;
            let references = wire::strings(&mut reader).await?;
            let deriver = wire::string(&mut reader).await?;
            if wire::number(&mut reader).await? == 1 {
                wire::string(&mut reader).await?;
            }
            Ok::<_, io::Error>((magic, path, references, deriver))
        };
        let (magic, path, references, deriver) = trailer.await.map_err(source)?;
        if magic != MAGIC {
            return Err(Error::Export(format!(
                "expected {MAGIC:#x} after a NAR, found {magic:#x}"
            )));
        }
        let info = PathInfo {
            path,
            deriver: (!deriver.is_empty()).then_some(deriver),
            nar_hash,
            nar_size,
            references: references.into_iter().collect(),
            content_address: None,
        };
        paths.push(Exported { info, offset });
    }
}

/// Returns the error of a failed read of an export: a string over its bound is no export.
fn source(error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::InvalidData => Error::Export(error.to_string()),
        _ => Error::Source(error),
    }
}

/// A reader that counts what it reads.
#[derive(Debug)]
struct Counted<R> {
    inner: R,
    count: u64,
}

impl<R: AsyncRead + Unpin> AsyncRead for Counted<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(read)) = polled {
            this.count += read as u64;
        }
        polled
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use futures::executor::block_on;
    use sha2::{Digest as _, Sha256};

    use super::*;
    use crate::nar::tests::{file, nar, tree};

    pub(crate) const GLIBC: &str = "/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-glibc";
    pub(crate) const HELLO: &str = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello";
    pub(crate) const DRV: &str = "/nix/store/cccccccccccccccccccccccccccccccc-hello.drv";

    /// Returns the export of `paths`, each its path, its NAR, its references and its deriver.
    pub(crate) fn export(paths: &[(&str, &[u8], &[&str], &str)]) -> Vec<u8> {
        let mut export = Vec::new();
        for (path, nar, references, deriver) in paths {
            export.extend_from_slice(&1u64.to_le_bytes());
            export.extend_from_slice(nar);
            export.extend_from_slice(&MAGIC.to_le_bytes());
            wire::put_string(&mut export, path);
            export.extend_from_slice(&(references.len() as u64).to_le_bytes());
            references
                .iter()
                .for_each(|reference| wire::put_string(&mut export, reference));
            wire::put_string(&mut export, deriver);
            export.extend_from_slice(&0u64.to_le_bytes());
        }
        export.extend_from_slice(&0u64.to_le_bytes());
        export
    }

    // Each path reads with its NAR's hash, length and offset, its references and its deriver.
    #[test]
    fn export_reads_each_path_and_where_its_nar_is() {
        let (glibc, hello) = (nar(&file("libc")), nar(&tree()));
        let bytes = export(&[
            (GLIBC, &glibc, &[], ""),
            (HELLO, &hello, &[GLIBC, HELLO], DRV),
        ]);
        let paths = block_on(read(&bytes[..])).expect("the export");
        let [first, second] = paths.as_slice() else {
            panic!("expected two paths, found {paths:?}");
        };
        assert_eq!(first.info.path, GLIBC);
        assert_eq!(first.offset, 8);
        assert_eq!(
            first.info.nar_hash,
            <[u8; 32]>::from(Sha256::digest(&glibc))
        );
        assert_eq!(first.info.nar_size, glibc.len() as u64);
        assert_eq!(first.info.deriver, None);
        let at = second.offset as usize;
        assert_eq!(&bytes[at..at + hello.len()], hello.as_slice());
        assert_eq!(second.info.nar_size, hello.len() as u64);
        assert_eq!(second.info.deriver.as_deref(), Some(DRV));
        assert_eq!(
            second.info.references.iter().collect::<Vec<_>>(),
            [GLIBC, HELLO]
        );
    }

    // A NAR followed by other than the export's number is refused.
    #[test]
    fn export_without_its_number_is_refused() {
        let mut bytes = export(&[(GLIBC, &nar(&file("libc")), &[], "")]);
        let at = 8 + nar(&file("libc")).len();
        bytes[at] ^= 1;
        let refused = block_on(read(&bytes[..]));
        assert!(matches!(refused, Err(Error::Export(_))), "{refused:?}");
    }
}
