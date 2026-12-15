//! The directories named in a component's `filesystem` grant, a file written whole into one, and
//! the conversion of `wasi:filesystem` failures to [`Error`]s.

use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wasip3::wit_stream;

use schema::{Error, Result};

/// Returns the directory at `path` that the component has a grant for.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the component has no grant for a directory at `path`.
pub fn directory(path: &str) -> Result<Descriptor> {
    preopens::get_directories()
        .into_iter()
        .find_map(|(directory, granted)| (granted == path).then_some(directory))
        .ok_or_else(|| Error::Reject(format!("permission denied: `{path}` is not granted")))
}

/// Returns the contents of the file `path` in the granted directory `granted`, or `None` if
/// there is no such file. `path` is relative to `granted`, and symbolic links are not followed.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the component has no grant for `granted`, and the error from
/// [`failed`] if the file cannot be read.
pub async fn read(granted: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let unread = |code| failed(&format!("read `{granted}/{path}`"), code);
    let (flags, read) = (PathFlags::empty(), DescriptorFlags::READ);
    let opened = directory(granted)?
        .open_at(flags, path.to_owned(), OpenFlags::empty(), read)
        .await;
    let file = match opened {
        Ok(file) => file,
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => return Ok(None),
        Err(code) => return Err(unread(code)),
    };
    let (content, end) = file.read_via_stream(0);
    let bytes = content.collect().await;
    end.await.map_err(unread)?;
    Ok(Some(bytes))
}

/// Writes `content` as the file `name` in the granted directory `granted`, whole: to a hidden file
/// beside it, then renamed over it.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the component has no grant for `granted`, and the error from
/// [`failed`] if the file cannot be written.
pub async fn write(granted: &str, name: &str, content: &[u8]) -> Result<()> {
    let refused = |code| failed(&format!("write `{granted}/{name}`"), code);
    let directory = directory(granted)?;
    let partial = format!(".{name}");
    let flags = OpenFlags::CREATE | OpenFlags::TRUNCATE;
    let file = directory
        .open_at(
            PathFlags::empty(),
            partial.clone(),
            flags,
            DescriptorFlags::WRITE,
        )
        .await
        .map_err(refused)?;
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
            "`{granted}/{name}` was not fully written"
        )));
    }
    drop(file);
    directory
        .rename_at(partial, &directory, name.to_owned())
        .await
        .map_err(refused)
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
