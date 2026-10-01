//! The SSH session git's protocol runs over: russh with the remote's host key pinned and a key held
//! in memory, one exec channel per git service, bridged to gix's blocking transport. A task owns
//! the channel's read half, forwarding the service's standard output into a pipe and keeping its
//! standard error and exit status; gix runs on the blocking pool over `SyncIoBridge`s.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use gix::protocol::transport::client::git::{ConnectMode, blocking_io::Connection};
use gix::protocol::transport::{Protocol, Service};
use russh::client::{self, AuthResult, Handle, Msg};
use russh::keys::PrivateKeyWithHashAlg;
use russh::{ChannelMsg, ChannelWriteHalf, Preferred};
use ssh_key::{Algorithm, PrivateKey, PublicKey};
use tokio::io::{AsyncWrite, AsyncWriteExt as _, ReadHalf, SimplexStream};
use tokio::task::JoinHandle;
use tokio_util::io::SyncIoBridge;

use crate::error::{Error, Result};
use crate::remote::Remote;

/// How long a session waits on a silent server before it closes.
const INACTIVITY: Duration = Duration::from_mins(2);

/// How often a session asks a silent server whether it is still there.
const KEEPALIVE: Duration = Duration::from_secs(15);

/// How long the remote has to report its exit once the exchange ends.
const EXIT: Duration = Duration::from_secs(30);

/// The pipe the service's standard output arrives through.
const PIPE: usize = 64 * 1024;

/// The writer the service's standard input is fed through.
type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// gix's transport over one exec channel.
pub(crate) type Transport = Connection<SyncIoBridge<ReadHalf<SimplexStream>>, SyncIoBridge<Writer>>;

/// What the remote program left once its channel closed.
#[derive(Debug, Default)]
struct Exit {
    stderr: Vec<u8>,
    status: Option<u32>,
}

/// A handler that accepts exactly the pinned host key.
#[derive(Debug)]
struct Pinned(PublicKey);

impl client::Handler for Pinned {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        presented: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(matches!(
            presented,
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. }
                if key.key_data() == self.0.key_data()
        ))
    }
}

/// Runs `service` on `remote`'s repository, authenticated by `key`, and hands its transport to
/// `work` on the blocking pool.
///
/// The exchange ends when `work` returns: the channel takes an EOF, the remote's exit status is
/// awaited, and a failure carries what the remote wrote to standard error.
pub(crate) async fn run<T, F>(
    remote: &Remote,
    key: PrivateKey,
    service: Service,
    work: F,
) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(Transport) -> Result<T> + Send + 'static,
{
    let url = remote.to_string();
    let handle = connect(remote, key).await?;
    let command = remote.command(service);
    let ssh = |source| Error::Ssh {
        url: url.clone(),
        source,
    };
    let channel = handle.channel_open_session().await.map_err(ssh)?;
    let version = match service {
        Service::UploadPack => {
            channel
                .set_env(false, "GIT_PROTOCOL", "version=2")
                .await
                .map_err(ssh)?;
            Protocol::V2
        }
        Service::ReceivePack => Protocol::V1,
    };
    channel.exec(false, command.as_bytes()).await.map_err(ssh)?;
    let (mut read, write) = channel.split();
    let (output, mut pipe) = tokio::io::simplex(PIPE);
    let exited: JoinHandle<Exit> = tokio::spawn(async move {
        let mut exit = Exit::default();
        while let Some(message) = read.wait().await {
            if let ChannelMsg::Data { data } = &message {
                if pipe.write_all(data).await.is_err() {
                    break;
                }
            } else if let ChannelMsg::ExtendedData { data, ext: 1 } = &message {
                exit.stderr.extend_from_slice(data);
            } else if let ChannelMsg::ExitStatus { exit_status } = message {
                exit.status = Some(exit_status);
            } else if matches!(message, ChannelMsg::Eof) {
                pipe.shutdown().await.ok();
            } else if matches!(message, ChannelMsg::Close) {
                break;
            }
        }
        pipe.shutdown().await.ok();
        exit
    });
    let writer: Writer = Box::new(write.make_writer());
    let transport = Connection::new(
        SyncIoBridge::new(output),
        SyncIoBridge::new(writer),
        version,
        remote.url().path.clone(),
        None::<(String, Option<u16>)>,
        ConnectMode::Process,
        false,
    )
    .custom_url(Some(remote.url().to_bstring()));
    let worked = tokio::task::spawn_blocking(move || work(transport))
        .await
        .expect("the git exchange runs to completion");
    let exit = finish(&write, exited).await;
    handle
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await
        .ok();
    let failed = |source| Error::Remote {
        url: url.clone(),
        command: command.clone(),
        stderr: describe(&exit),
        source,
    };
    match worked {
        Err(Error::Git(source)) => Err(failed(Some(source))),
        Err(other) => Err(other),
        Ok(_) if exit.status.is_some_and(|status| status != 0) => Err(failed(None)),
        Ok(value) => Ok(value),
    }
}

/// Opens a session to `remote`, holding it to its pinned host key, and authenticates with `key` as
/// the url's user.
async fn connect(remote: &Remote, key: PrivateKey) -> Result<Handle<Pinned>> {
    let url = remote.to_string();
    let ssh = |source| Error::Ssh {
        url: url.clone(),
        source,
    };
    let config = Arc::new(client::Config {
        preferred: Preferred {
            key: Cow::Owned(vec![Algorithm::Ed25519]),
            ..Preferred::default()
        },
        inactivity_timeout: Some(INACTIVITY),
        keepalive_interval: Some(KEEPALIVE),
        ..client::Config::default()
    });
    let pinned = Pinned(remote.host_key().clone());
    let mut handle = client::connect(config, (remote.host(), remote.port()), pinned)
        .await
        .map_err(ssh)?;
    let offered = key.public_key().to_openssh().unwrap_or_default();
    let key = PrivateKeyWithHashAlg::new(Arc::new(key), None);
    match handle
        .authenticate_publickey(remote.user(), key)
        .await
        .map_err(ssh)?
    {
        AuthResult::Success => Ok(handle),
        AuthResult::Failure { .. } => Err(Error::Authentication { url, key: offered }),
    }
}

/// Ends the exchange: an EOF on the channel, then the remote's exit, within [`EXIT`].
async fn finish(write: &ChannelWriteHalf<Msg>, exited: JoinHandle<Exit>) -> Exit {
    write.eof().await.ok();
    match tokio::time::timeout(EXIT, exited).await {
        Ok(Ok(exit)) => exit,
        Ok(Err(_)) | Err(_) => Exit::default(),
    }
}

/// Returns what the remote wrote to standard error, and its exit status.
fn describe(exit: &Exit) -> String {
    let stderr = String::from_utf8_lossy(&exit.stderr);
    let stderr = stderr.trim();
    match (stderr.is_empty(), exit.status) {
        (true, None) => "no message and no exit status".to_owned(),
        (true, Some(status)) => format!("no message, exit status {status}"),
        (false, None) => stderr.to_owned(),
        (false, Some(status)) => format!("{stderr} (exit status {status})"),
    }
}
