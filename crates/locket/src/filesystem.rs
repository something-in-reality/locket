//! A directory below the component's preopened directories, a file read from one, created in one,
//! or written whole into one, and the conversion of `wasi:filesystem` failures to [`Error`]s.
//!
//! A component has at most two preopened directories: `/state`, its private directory, with the
//! grant `state`, and `/`, the host's whole filesystem, with the grant `unsafe`. A path is opened
//! below the preopened directory that contains it, the longer where both do.

use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wasip3::wit_stream;

use schema::{Error, Result};

/// Returns the directory at `path`, an absolute path, opened below the preopened directory that
/// contains it for reading and changing its entries.
///
/// # Errors
///
/// Returns [`Error::Reject`] if no preopened directory contains `path`, and the error from
/// [`failed`] if the directory cannot be opened.
pub async fn directory(path: &str) -> Result<Descriptor> {
    let preopens = preopens::get_directories().into_iter();
    let containing = preopens.filter_map(|(directory, preopened)| {
        let below = path.strip_prefix(preopened.trim_end_matches('/'))?;
        let below = match below.strip_prefix('/') {
            Some(below) => below.trim_end_matches('/'),
            None if below.is_empty() => below,
            None => return None,
        };
        Some((preopened.len(), directory, below.to_owned()))
    });
    let (_, directory, below) = containing
        .max_by_key(|(length, ..)| *length)
        .ok_or_else(|| Error::Reject(format!("permission denied: `{path}` is not granted")))?;
    if below.is_empty() {
        return Ok(directory);
    }
    let flags = DescriptorFlags::READ | DescriptorFlags::MUTATE_DIRECTORY;
    directory
        .open_at(PathFlags::empty(), below, OpenFlags::DIRECTORY, flags)
        .await
        .map_err(|code| failed(&format!("open `{path}`"), code))
}

/// Returns the contents of the file `path` in the directory at `directory`, or `None` if there
/// is no such file. `path` is relative to `directory`, and symbolic links are not followed.
///
/// # Errors
///
/// Returns the errors of [`directory`] for `directory`, and the error from [`failed`] if the file
/// cannot be read.
pub async fn read(directory: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let opened = self::directory(directory).await?;
    let read = read_at(&opened, path).await;
    read.map_err(|code| failed(&format!("read `{directory}/{path}`"), code))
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
/// Returns the errors of [`directory`] for `directory`, and the error from [`failed`] if the file
/// cannot be read or written.
pub async fn write(directory: &str, path: &str, content: &[u8]) -> Result<()> {
    let refused = |code| failed(&format!("write `{directory}/{path}`"), code);
    let opened = self::directory(directory).await?;
    if read_at(&opened, path).await.map_err(refused)?.as_deref() == Some(content) {
        return Ok(());
    }
    let partial = match path.rsplit_once('/') {
        Some((parent, name)) => format!("{parent}/.{name}"),
        None => format!(".{path}"),
    };
    let file = created(&opened, &partial).await.map_err(refused)?;
    let (mut stream, reader) = wit_stream::new::<u8>();
    let done = file.write_via_stream(reader, 0);
    let content = content.to_vec();
    let fed = async move {
        let rest = stream.write_all(content).await;
        drop(stream);
        rest.is_empty()
    };
    let (whole, done) = futures::join!(fed, async { done.await });
    done.map_err(refused)?;
    if !whole {
        return Err(Error::Retry(format!(
            "`{directory}/{path}` was not fully written"
        )));
    }
    drop(file);
    opened
        .rename_at(partial, &opened, path.to_owned())
        .await
        .map_err(refused)
}

/// Returns the file `path` in the directory at `directory`, opened for writing and empty, which is
/// created, as is each missing directory of `path`. `path` is relative to `directory`.
///
/// # Errors
///
/// Returns the errors of [`directory`] for `directory`, and the error from [`failed`] if the file
/// cannot be created.
pub async fn create(directory: &str, path: &str) -> Result<Descriptor> {
    let opened = self::directory(directory).await?;
    let file = created(&opened, path).await;
    file.map_err(|code| failed(&format!("create `{directory}/{path}`"), code))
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

/// Returns the error for `action`, a filesystem operation that failed with `code`:
/// [`Error::Retry`] if the failure is transient (the device is busy, full or failing, or the call
/// was interrupted), and [`Error::Reject`] otherwise, including when the grant denies access.
pub fn failed(action: &str, code: ErrorCode) -> Error {
    let message = format!("{action}: {code}");
    match code {
        ErrorCode::Busy
        | ErrorCode::Deadlock
        | ErrorCode::InProgress
        | ErrorCode::Interrupted
        | ErrorCode::Io
        | ErrorCode::InsufficientMemory
        | ErrorCode::InsufficientSpace
        | ErrorCode::Quota
        | ErrorCode::TextFileBusy => Error::Retry(message),
        _ => Error::Reject(message),
    }
}
