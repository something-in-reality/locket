//! The storage of the log for the programs that save a host and that copy the storage.

use std::{collections::BTreeMap, convert::Infallible, io, path::Path, time::Duration};

use anyhow::{Context, Result};
use futures::TryFutureExt;
use locket_core::{Credential, HostName, Log, Saved, derive_key, publish};
use locket_net::{Net, Protocol};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy_bidirectional};
use tokio::{net::UnixListener, time::sleep, try_join};

use super::machine::{Machine, Native, connect};

/// The directory in which the programs write a [`Saved`] in JSON after they have succeeded.
const SAVED: &str = "/var/lib/locket/saved";

/// Connects each connection to the socket `/run/locket/backup` to the repository of this host, and
/// each to `/run/locket/mirror` to the storage.
///
/// After an error, such as that of a full disk, it tries again. Logins do not depend on it.
pub(super) async fn listen(credential: &Credential, net: &Net) -> Infallible {
    loop {
        let Err(error) = accept(credential, net).await;
        tracing::error!("there is no backup: {error:#}");
        sleep(Duration::from_secs(60)).await;
    }
}

async fn accept(credential: &Credential, net: &Net) -> Result<Infallible> {
    // r[backup.words]
    let password = blake3::Hash::from(derive_key(&credential.key, "backup").to_bytes());
    let file = Path::new("/var/lib/locket/backup.key");
    Native.write(file, password.to_hex().as_bytes(), None).await.context("backup.key")?;
    let accept = async |address: &'static str, protocol| -> Result<Infallible> {
        // macOS keeps the socket of the former process.
        let _ = tokio::fs::remove_file(address).await;
        let listener = UnixListener::bind(address).context(address)?;
        loop {
            let (mut connection, _) = listener.accept().await?;
            let (net, credential) = (net.clone(), credential.clone());
            let connected = async move {
                if credential.storage.is_some() {
                    return serve(&net, &credential.name, protocol, &mut connection).await;
                }
                let mut stream = net.stream(credential.log_host, protocol).await?;
                copy_bidirectional(&mut connection, &mut stream).await
            };
            tokio::spawn(connected.inspect_err(|error| tracing::warn!("no storage: {error}")));
        }
    };
    try_join!(
        accept("/run/locket/backup", Protocol::Backup),
        accept("/run/locket/mirror", Protocol::Mirror)
    )
    .map(|(never, _)| never)
}

// r[backup.own] r[mirror.read]
/// Connects `stream` to the program that serves the storage, on the log host: the repository of
/// `host`, or all of it if `host` is a mirror.
pub(super) async fn serve(
    net: &Net,
    host: &HostName,
    protocol: Protocol,
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
) -> io::Result<(u64, u64)> {
    let repository = match protocol {
        Protocol::Backup => host.to_string(),
        _ if net.state().await.borrow().declared.mirrors.contains(host) => String::new(),
        _ => return Err(io::ErrorKind::PermissionDenied.into()),
    };
    let mut rclone = connect("/run/backup.socket").await?;
    rclone.write_all(format!("{repository}\n").as_bytes()).await?;
    copy_bidirectional(stream, &mut rclone).await
}

/// Publishes the last backup of this host and its last copy of the storage.
pub(super) async fn publish_saved(machine: &impl Machine, host: &HostName, log: &impl Log) {
    let mut published = BTreeMap::new();
    loop {
        let mut saved = BTreeMap::new();
        for (name, id) in [("backup", host.to_string()), ("mirror", format!("{host}/mirror"))] {
            let file = machine.read(&Path::new(SAVED).join(name)).await.ok().flatten();
            let value = file.and_then(|file| serde_json::from_slice::<Saved>(&file).ok());
            saved.extend(value.map(|value| (id, value)));
        }
        if saved != published {
            publish(log, &host.to_string(), saved.clone()).await;
            published = saved;
        }
        sleep(Duration::from_secs(10)).await;
    }
}
