//! The repositories of the backups of the hosts, which are in the storage of the log.

use std::{io, path::Path};

use anyhow::Result;
use futures::TryFutureExt;
use locket_core::{Credential, HostName, derive_key};
use locket_net::Net;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy_bidirectional};
use tokio::net::UnixListener;

use super::machine::{Machine, Native};

/// Connects each connection to the socket `/run/locket/backup` to the repository of this host.
pub(super) async fn listen(credential: &Credential, net: &Net) -> Result<()> {
    // r[backup.words]
    let password = blake3::Hash::from(derive_key(&credential.key, "backup").to_bytes());
    let file = Path::new("/var/lib/locket/backup.key");
    Native.write(file, password.to_hex().as_bytes()).await?;
    // macOS keeps the socket of the former process.
    let _ = tokio::fs::remove_file("/run/locket/backup").await;
    let listener = UnixListener::bind("/run/locket/backup")?;
    loop {
        let (mut connection, _) = listener.accept().await?;
        let (net, credential) = (net.clone(), credential.clone());
        let connected = async move {
            if credential.storage.is_some() {
                return serve(&credential.name, &mut connection).await;
            }
            let mut stream = net.stream(credential.log_host).await?;
            copy_bidirectional(&mut connection, &mut stream).await
        };
        tokio::spawn(connected.inspect_err(|error| tracing::warn!("no repository: {error}")));
    }
}

// r[backup.own]
/// Connects `stream` to the program that serves the repository of `host`, on the log host.
pub(super) async fn serve(
    host: &HostName,
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
) -> io::Result<(u64, u64)> {
    let mut rclone = Native.connect("/run/backup.socket").await?;
    rclone.write_all(format!("{host}\n").as_bytes()).await?;
    copy_bidirectional(stream, &mut rclone).await
}
