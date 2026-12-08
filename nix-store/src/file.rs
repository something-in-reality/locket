//! A file of a directory the component's grant `filesystem` names, read through
//! `wasi:filesystem`.

use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{DescriptorFlags, ErrorCode, OpenFlags, PathFlags};

use crate::{Error, Result};

/// Returns the bytes of the file `path` of the granted directory `directory`, `path` relative to
/// it and with no link; `None` where there is no such file.
///
/// # Errors
///
/// Returns [`Error::Locket`] where `directory` is not granted, or the file does not read.
pub async fn read(directory: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let unread = |code: ErrorCode| {
        Error::from(locket::Error::Reject(format!(
            "`{directory}/{path}` does not read: {code:?}"
        )))
    };
    let granted = preopens::get_directories()
        .into_iter()
        .find_map(|(descriptor, name)| (name == directory).then_some(descriptor))
        .ok_or_else(|| locket::Error::Reject(format!("`{directory}` is not granted")))?;
    let (flags, read) = (PathFlags::empty(), DescriptorFlags::READ);
    let opened = granted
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
