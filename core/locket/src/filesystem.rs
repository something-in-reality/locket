//! The files of a component. It has at most two preopened directories: `/state`, its own, and `/`,
//! the host's whole filesystem, for a component that imports `locket:programs/unsafe`.

use std::path::Path;

use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wasip3::wit_stream;

use crate::{Error, Result};

/// Opens the directory at `path`, an absolute path, for reading and changing its entries.
pub async fn directory(path: impl AsRef<Path>) -> Result<Descriptor> {
    let path = path.as_ref();
    let preopened = preopens::get_directories();
    let (directory, below) =
        containing(path, preopened).ok_or_else(|| Error::Outside(path.to_owned()))?;
    if below.as_os_str().is_empty() {
        return Ok(directory);
    }
    let below = text(below).map_err(|code| failed("open", path, code))?;
    let flags = DescriptorFlags::READ | DescriptorFlags::MUTATE_DIRECTORY;
    directory
        .open_at(
            PathFlags::empty(),
            below.to_owned(),
            OpenFlags::DIRECTORY,
            flags,
        )
        .await
        .map_err(|code| failed("open", path, code))
}

/// Returns the directory of `preopened`, each with its absolute path, that contains `path`, and
/// `path` relative to it. `/state/key` is below `/state`, not `/`, and `/stateful` is not below
/// `/state`.
fn containing<D, P: AsRef<Path>>(
    path: &Path,
    preopened: impl IntoIterator<Item = (D, P)>,
) -> Option<(D, &Path)> {
    let below = preopened.into_iter().filter_map(|(directory, at)| {
        let depth = at.as_ref().components().count();
        let below = path.strip_prefix(at).ok()?;
        Some((depth, directory, below))
    });
    let (_, directory, below) = below.max_by_key(|(depth, ..)| *depth)?;
    Some((directory, below))
}

fn text(path: &Path) -> std::result::Result<&str, ErrorCode> {
    path.to_str().ok_or(ErrorCode::IllegalByteSequence)
}

fn failed(operation: &'static str, path: &Path, code: ErrorCode) -> Error {
    Error::Filesystem {
        operation,
        path: path.to_owned(),
        code,
    }
}

/// Returns the contents of the file `path` of `directory`, or `None` if there is no such file.
/// Symbolic links are not followed.
pub async fn read(directory: impl AsRef<Path>, path: impl AsRef<Path>) -> Result<Option<Vec<u8>>> {
    let (directory, path) = (directory.as_ref(), path.as_ref());
    let opened = self::directory(directory).await?;
    let read = async { read_at(&opened, text(path)?).await };
    read.await
        .map_err(|code| failed("read", &directory.join(path), code))
}

async fn read_at(
    directory: &Descriptor,
    path: &str,
) -> std::result::Result<Option<Vec<u8>>, ErrorCode> {
    let (flags, read) = (PathFlags::empty(), DescriptorFlags::READ);
    let opened = directory
        .open_at(flags, path.to_owned(), OpenFlags::empty(), read)
        .await;
    let file = match opened {
        Ok(file) => file,
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => return Ok(None),
        Err(code) => return Err(code),
    };
    let (content, end) = file.read_via_stream(0);
    let bytes = content.collect().await;
    end.await?;
    Ok(Some(bytes))
}

/// Writes `content` as the file `path` of `directory`, unless the file holds it already. The file
/// is written beside its place, as `.<name>`, and then renamed, so nobody reads a part of it.
pub async fn write(
    directory: impl AsRef<Path>,
    path: impl AsRef<Path>,
    content: &[u8],
) -> Result<()> {
    let (directory, path) = (directory.as_ref(), path.as_ref());
    let opened = self::directory(directory).await?;
    let written = async {
        let path = text(path)?;
        if read_at(&opened, path).await?.as_deref() == Some(content) {
            return Ok(());
        }
        let partial = match path.rsplit_once('/') {
            Some((parent, name)) => format!("{parent}/.{name}.part"),
            None => format!(".{path}.part"),
        };
        let file = created(&opened, &partial).await?;
        write_at(&file, 0, content.to_vec()).await?;
        drop(file);
        opened.rename_at(partial, &opened, path.to_owned()).await
    };
    written
        .await
        .map_err(|code| failed("write", &directory.join(path), code))
}

/// Writes `content` in `file`, from the byte `offset` on.
pub async fn write_at(
    file: &Descriptor,
    offset: u64,
    content: Vec<u8>,
) -> std::result::Result<(), ErrorCode> {
    let (mut stream, reader) = wit_stream::new::<u8>();
    let done = file.write_via_stream(reader, offset);
    let fed = async move {
        let rest = stream.write_all(content).await;
        drop(stream);
        rest.is_empty()
    };
    let (whole, done) = futures::join!(fed, async { done.await });
    done?;
    if whole { Ok(()) } else { Err(ErrorCode::Io) }
}

/// Creates the file `path` of `directory`, or empties it, and each missing directory of `path`.
pub async fn create(directory: impl AsRef<Path>, path: impl AsRef<Path>) -> Result<Descriptor> {
    let (directory, path) = (directory.as_ref(), path.as_ref());
    let opened = self::directory(directory).await?;
    let file = async { created(&opened, text(path)?).await };
    file.await
        .map_err(|code| failed("create", &directory.join(path), code))
}

async fn created(directory: &Descriptor, path: &str) -> std::result::Result<Descriptor, ErrorCode> {
    for (end, _) in path.match_indices('/') {
        match directory.create_directory_at(path[..end].to_owned()).await {
            Ok(()) | Err(ErrorCode::Exist) => {}
            Err(code) => return Err(code),
        }
    }
    let flags = OpenFlags::CREATE | OpenFlags::TRUNCATE;
    (directory.open_at(
        PathFlags::empty(),
        path.to_owned(),
        flags,
        DescriptorFlags::WRITE,
    ))
    .await
}
