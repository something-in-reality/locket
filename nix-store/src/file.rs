//! A file of a directory the component's grant `filesystem` names, read through
//! `wasi:filesystem`.

use locket::guest::filesystem::{directory, failed};
use wasip3::filesystem::types::{DescriptorFlags, ErrorCode, OpenFlags, PathFlags};

use crate::Result;

/// Returns the bytes of the file `path` of the granted directory `granted`, `path` relative to
/// it and with no link; `None` where there is no such file.
///
/// # Errors
///
/// Returns [`Error::Locket`](crate::Error::Locket) where `granted` is not granted, or the file
/// does not read.
pub async fn read(granted: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let unread = |code| failed(&format!("read `{granted}/{path}`"), code);
    let (flags, read) = (PathFlags::empty(), DescriptorFlags::READ);
    let opened = directory(granted)?
        .open_at(flags, path.to_owned(), OpenFlags::empty(), read)
        .await;
    let file = match opened {
        Ok(file) => file,
        Err(ErrorCode::NoEntry | ErrorCode::NotDirectory) => return Ok(None),
        Err(code) => return Err(unread(code).into()),
    };
    let (content, end) = file.read_via_stream(0);
    let bytes = content.collect().await;
    end.await.map_err(unread)?;
    Ok(Some(bytes))
}
