//! A directory below the component's preopened directories, and a file read from one, created in
//! one, or written whole into one.
//!
//! A component has at most two preopened directories: `/state`, its private directory, and `/`,
//! the host's whole filesystem, for a component that is `root`. A path is opened
//! below the preopened directory that contains it, the longer where both do, by whole
//! components: `/stateful` is not below `/state`.

use std::path::Path;

use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wasip3::wit_stream;

use crate::{Error, Result};

/// Returns the directory at `path`, an absolute path, opened below the preopened directory that
/// contains it for reading and changing its entries.
///
/// # Errors
///
/// Returns [`Error::Outside`] if no preopened directory contains `path`, and
/// [`Error::Filesystem`] if the directory cannot be opened.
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

/// Returns the directory among `preopened`, each with the absolute path it is preopened at, that
/// contains `path`, and `path` relative to it. Where several contain it, the one with the most
/// components does: `/state/key` is below `/state`, not `/`. A path is contained by whole
/// components, so `/stateful` is not below `/state`.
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

/// Returns `path` as the UTF-8 text `wasi:filesystem` takes.
///
/// # Errors
///
/// Returns [`ErrorCode::IllegalByteSequence`] if `path` is not UTF-8.
fn text(path: &Path) -> std::result::Result<&str, ErrorCode> {
    path.to_str().ok_or(ErrorCode::IllegalByteSequence)
}

/// Returns the error of `operation` on `path`, which failed with `code`.
fn failed(operation: &'static str, path: &Path, code: ErrorCode) -> Error {
    Error::Filesystem {
        operation,
        path: path.to_owned(),
        code,
    }
}

/// Returns the contents of the file `path` in the directory at `directory`, or `None` if there
/// is no such file. `path` is relative to `directory`, and symbolic links are not followed.
///
/// # Errors
///
/// Returns the errors of [`directory`] for `directory`, and [`Error::Filesystem`] if the file
/// cannot be read.
pub async fn read(directory: impl AsRef<Path>, path: impl AsRef<Path>) -> Result<Option<Vec<u8>>> {
    let (directory, path) = (directory.as_ref(), path.as_ref());
    let opened = self::directory(directory).await?;
    let read = async { read_at(&opened, text(path)?).await };
    read.await
        .map_err(|code| failed("read", &directory.join(path), code))
}

/// Returns the contents of the file `path` in `directory`, or `None` if there is no such file.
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

/// Writes `content` as the file `path` in the directory at `directory`, whole, unless the file
/// holds `content` already. Each missing directory of `path` is created, and the file is written
/// to a hidden file beside it, then renamed over it. `path` is relative to `directory`.
///
/// # Errors
///
/// Returns the errors of [`directory`] for `directory`, and [`Error::Filesystem`] if the file
/// cannot be read or written.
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
            Some((parent, name)) => format!("{parent}/.{name}"),
            None => format!(".{path}"),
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
///
/// # Errors
///
/// Returns the failure of the file, or [`ErrorCode::Io`] if it took less than all of `content`.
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

/// Returns the file `path` in the directory at `directory`, opened for writing and empty, which is
/// created, as is each missing directory of `path`. `path` is relative to `directory`.
///
/// # Errors
///
/// Returns the errors of [`directory`] for `directory`, and [`Error::Filesystem`] if the file
/// cannot be created.
pub async fn create(directory: impl AsRef<Path>, path: impl AsRef<Path>) -> Result<Descriptor> {
    let (directory, path) = (directory.as_ref(), path.as_ref());
    let opened = self::directory(directory).await?;
    let file = async { created(&opened, text(path)?).await };
    file.await
        .map_err(|code| failed("create", &directory.join(path), code))
}

/// Returns the file `path` in `directory`, opened for writing and empty, which is created, as is
/// each missing directory of `path`.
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::containing;

    /// The preopened directories of a component that is `root`, in the order
    /// the kernel lists them.
    const PREOPENED: [(&str, &str); 2] = [("root", "/"), ("state", "/state")];

    /// Returns the preopened directory containing `path`, and `path` relative to it.
    fn below(path: &str) -> Option<(&'static str, &Path)> {
        containing(Path::new(path), PREOPENED)
    }

    #[test]
    fn a_path_is_opened_below_the_longest_preopened_directory_that_contains_it() {
        assert_eq!(
            below("/state/key.pem"),
            Some(("state", Path::new("key.pem")))
        );
        assert_eq!(
            below("/run/secrets/a"),
            Some(("root", Path::new("run/secrets/a")))
        );
        let reversed = PREOPENED.into_iter().rev();
        let path = Path::new("/state/a/b");
        assert_eq!(
            containing(path, reversed),
            Some(("state", Path::new("a/b")))
        );
    }

    #[test]
    fn a_preopened_directory_contains_a_path_by_whole_components() {
        assert_eq!(below("/stateful"), Some(("root", Path::new("stateful"))));
        let state = [("state", "/state")];
        assert_eq!(containing(Path::new("/stateful/a"), state), None);
        assert_eq!(
            containing(Path::new("/state/"), state),
            Some(("state", Path::new("")))
        );
        assert_eq!(
            containing(Path::new("/state"), state),
            Some(("state", Path::new("")))
        );
    }

    #[test]
    fn a_path_outside_every_preopened_directory_is_not_granted() {
        let state = [("state", "/state")];
        assert_eq!(containing(Path::new("/etc/hosts"), state), None);
        assert_eq!(containing(Path::new("state/a"), PREOPENED), None);
    }
}
