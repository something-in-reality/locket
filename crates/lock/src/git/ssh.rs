//! The SSH session git's protocol runs over: russh with the remote's host key pinned and a key held
//! in memory, one exec channel per git service, bridged to gix's blocking transport. A task owns
//! the channel's read half, forwarding the service's standard output into a pipe and keeping its
//! standard error and exit status; gix runs on the blocking pool over `SyncIoBridge`s.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use gix::protocol::transport::client::git::{ConnectMode, blocking_io::Connection};
use gix::protocol::transport::{Protocol, Service};
use russh::client::{self, AuthResult, Handle};
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Preferred};
use ssh_key::{Algorithm, PrivateKey, PublicKey};
use tokio::io::{AsyncWrite, AsyncWriteExt as _, ReadHalf, SimplexStream};
use tokio::task::JoinError;
use tokio::time::{Instant, timeout_at};
use tokio_util::io::SyncIoBridge;

use crate::error::{Error, RemoteError, Result};
use crate::remote::Remote;

/// How long one exchange with a remote may take: connecting, authenticating, the transfer, and
/// the remote's exit.
const DEADLINE: Duration = Duration::from_mins(10);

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

/// Why a session failed to open: russh's own failure, or the host key the server presented in
/// place of the pinned one.
#[derive(Debug)]
enum Refused {
    /// russh failed.
    Ssh(russh::Error),
    /// The server presented this host key.
    HostKey(PublicKey),
}

impl From<russh::Error> for Refused {
    fn from(error: russh::Error) -> Self {
        Refused::Ssh(error)
    }
}

impl client::Handler for Pinned {
    type Error = Refused;

    async fn check_server_key(
        &mut self,
        presented: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = match presented {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(certificate) => {
                PublicKey::from(certificate.public_key().clone())
            }
        };
        if key.key_data() == self.0.key_data() {
            Ok(true)
        } else {
            Err(Refused::HostKey(key))
        }
    }
}

/// Runs `service` on `remote`'s repository, authenticated by `key`, and hands its transport to
/// `work` on the blocking pool, all within [`DEADLINE`].
///
/// The session ends when the exchange does, or at the deadline: disconnecting closes the channel,
/// whose pipe then reaches its end, and the blocking side returns.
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
    let deadline = Instant::now() + DEADLINE;
    let timeout = |_| RemoteError::Timeout { deadline: DEADLINE }.at(remote);
    let handle = timeout_at(deadline, connect(remote, key))
        .await
        .map_err(timeout)??;
    let exchanged = timeout_at(deadline, exchange(&handle, remote, service, work)).await;
    handle
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await
        .ok();
    exchanged.map_err(timeout)?
}

/// Runs `service` on a new channel of `handle` and hands its transport to `work` on the blocking
/// pool. The exchange ends when `work` returns: the channel takes an EOF, the remote's exit status
/// is awaited, and a failure carries what the remote wrote to standard error.
async fn exchange<T, F>(
    handle: &Handle<Pinned>,
    remote: &Remote,
    service: Service,
    work: F,
) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(Transport) -> Result<T> + Send + 'static,
{
    let command = remote.command(service);
    let ssh = |source| RemoteError::Ssh(source).at(remote);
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
    let exited = tokio::spawn(async move {
        let mut exit = Exit::default();
        while let Some(message) = read.wait().await {
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "a git service's channel carries data, its standard error, its exit status, \
                          an EOF and a close; russh's other messages concern other channel kinds"
            )]
            match message {
                ChannelMsg::Data { data } => {
                    if pipe.write_all(&data).await.is_err() {
                        break;
                    }
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => exit.stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => exit.status = Some(exit_status),
                ChannelMsg::Eof => {
                    pipe.shutdown().await.ok();
                }
                ChannelMsg::Close => break,
                _ => {}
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
    let worked = joined(tokio::task::spawn_blocking(move || work(transport)).await);
    write.eof().await.ok();
    let exit = joined(exited.await);
    let failed = |source| {
        RemoteError::Exit {
            command: command.clone(),
            stderr: describe(&exit),
            source,
        }
        .at(remote)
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
    let config = Arc::new(client::Config {
        preferred: Preferred {
            key: Cow::Owned(vec![Algorithm::Ed25519]),
            ..Preferred::default()
        },
        ..client::Config::default()
    });
    let pinned = Pinned(remote.host_key().clone());
    let mut handle = client::connect(config, (remote.host(), remote.port()), pinned)
        .await
        .map_err(|refused| match refused {
            Refused::Ssh(source) => RemoteError::Ssh(source).at(remote),
            Refused::HostKey(found) => RemoteError::HostKey {
                pinned: openssh(remote.host_key()),
                found: openssh(&found),
            }
            .at(remote),
        })?;
    let offered = openssh(key.public_key());
    let key = PrivateKeyWithHashAlg::new(Arc::new(key), None);
    let authenticated = handle
        .authenticate_publickey(remote.user(), key)
        .await
        .map_err(|source| RemoteError::Ssh(source).at(remote))?;
    match authenticated {
        AuthResult::Success => Ok(handle),
        AuthResult::Failure { .. } => Err(RemoteError::Authentication { key: offered }.at(remote)),
    }
}

/// Returns a public key in OpenSSH's form, as a `known_hosts` line and a deploy key write it.
fn openssh(key: &PublicKey) -> String {
    key.to_openssh()
        .expect("an ed25519 public key encodes in OpenSSH's form")
}

/// Returns a task's output, resuming the task's panic as its own.
fn joined<T>(result: std::result::Result<T, JoinError>) -> T {
    result.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}

/// Returns what the remote wrote to standard error, and its exit status.
fn describe(exit: &Exit) -> String {
    let stderr = String::from_utf8_lossy(&exit.stderr);
    let stderr = match stderr.trim() {
        "" => "nothing".to_owned(),
        words => format!("`{words}`"),
    };
    match exit.status {
        Some(status) => format!("{stderr} and exited with status {status}"),
        None => format!("{stderr} and reported no exit status"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use russh::server::{self, Auth, ChannelOpenHandle, Session};
    use russh::{Channel, ChannelId};
    use ssh_key::private::Ed25519Keypair;

    use super::*;
    use crate::git::push;

    /// What the test server saw of its client.
    #[derive(Debug, Default)]
    struct Seen {
        command: Option<String>,
        env: Vec<(String, String)>,
        received: Vec<u8>,
        eof: bool,
    }

    /// How the test server answers an exec.
    #[derive(Clone)]
    enum Answer {
        /// Writes these bytes, and exits 0 at the client's EOF.
        Serve(Vec<u8>),
        /// Writes this to standard error and exits with this status.
        Fail(&'static str, u32),
    }

    /// An SSH server that admits one key as `git` and answers every exec the same way.
    struct Server {
        client: PublicKey,
        answer: Answer,
        seen: Arc<Mutex<Seen>>,
    }

    impl server::Handler for Server {
        type Error = russh::Error;

        async fn auth_publickey(
            &mut self,
            user: &str,
            key: &PublicKey,
        ) -> Result<Auth, Self::Error> {
            if user == "git" && key.key_data() == self.client.key_data() {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn channel_open_session(
            &mut self,
            _: Channel<server::Msg>,
            reply: ChannelOpenHandle,
            _: &mut Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }

        async fn env_request(
            &mut self,
            _: ChannelId,
            name: &str,
            value: &str,
            _: &mut Session,
        ) -> Result<(), Self::Error> {
            let mut seen = self.seen.lock().expect("the record");
            seen.env.push((name.to_owned(), value.to_owned()));
            Ok(())
        }

        async fn exec_request(
            &mut self,
            channel: ChannelId,
            command: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.seen.lock().expect("the record").command =
                Some(String::from_utf8_lossy(command).into_owned());
            match &self.answer {
                Answer::Serve(bytes) => session.data(channel, bytes.clone())?,
                Answer::Fail(stderr, status) => {
                    session.extended_data(channel, 1, stderr.as_bytes().to_vec())?;
                    session.exit_status_request(channel, *status)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                }
            }
            Ok(())
        }

        async fn data(
            &mut self,
            _: ChannelId,
            data: &[u8],
            _: &mut Session,
        ) -> Result<(), Self::Error> {
            self.seen
                .lock()
                .expect("the record")
                .received
                .extend_from_slice(data);
            Ok(())
        }

        async fn channel_eof(
            &mut self,
            channel: ChannelId,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.seen.lock().expect("the record").eof = true;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
            Ok(())
        }
    }

    fn key(seed: u8) -> PrivateKey {
        PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
    }

    /// Serves one SSH connection on loopback under host key `host`, admitting `client`, and
    /// returns the remote that names it with `pinned` as its host key.
    async fn serve(
        host: &PrivateKey,
        pinned: &PublicKey,
        client: &PrivateKey,
        answer: Answer,
    ) -> (Remote, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let config = Arc::new(server::Config {
            keys: vec![host.clone()],
            auth_rejection_time: Duration::ZERO,
            ..server::Config::default()
        });
        let handler = Server {
            client: client.public_key().clone(),
            answer,
            seen: seen.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("a connection");
            if let Ok(session) = server::run_stream(config, stream, handler).await {
                session.await.ok();
            }
        });
        let remote = Remote::new(
            &format!("ssh://git@127.0.0.1:{port}/infra.git"),
            &format!(
                "[127.0.0.1]:{port} {}",
                pinned.to_openssh().expect("an OpenSSH key")
            ),
        )
        .expect("the remote");
        (remote, seen)
    }

    /// A bare repository whose main holds one commit.
    fn repository() -> (tempfile::TempDir, gix::ObjectId) {
        let dir = tempfile::tempdir().expect("a directory");
        gix::init_bare(dir.path()).expect("a repository");
        let repo = gix::open_opts(
            dir.path(),
            gix::open::Options::isolated()
                .config_overrides(["user.name=pusher", "user.email=pusher@belmont"]),
        )
        .expect("the repository");
        let tree = gix::ObjectId::empty_tree(repo.object_hash());
        let tip = repo
            .commit("refs/heads/main", "one", tree, None::<gix::ObjectId>)
            .expect("a commit")
            .detach();
        (dir, tip)
    }

    // The session pins the host key, authenticates with the key in memory, runs receive-pack on
    // the url's path, and carries git's protocol both ways: the advertisement in, the request out,
    // and an EOF that ends the exchange.
    #[tokio::test(flavor = "multi_thread")]
    async fn session_carries_git_both_ways() {
        let (host, client) = (key(1), key(2));
        let (dir, tip) = repository();
        let line = format!(
            "{tip} refs/heads/main\0report-status delete-refs side-band-64k quiet atomic ofs-delta \
             object-format=sha1 agent=git/2.52.0\n"
        );
        let advertisement = format!("{:04x}{line}0000", line.len() + 4);
        let (remote, seen) = serve(
            &host,
            host.public_key(),
            &client,
            Answer::Serve(advertisement.into_bytes()),
        )
        .await;
        let path = dir.path().to_owned();
        let main: gix::refs::FullName = "refs/heads/main".try_into().expect("a reference");
        let pushed = remote.clone();
        run(&remote, client, Service::ReceivePack, move |transport| {
            let repo = gix::open(path)?;
            push::push(transport, &repo, &main, tip, &pushed)
        })
        .await
        .expect("an exchange with nothing to push");
        let seen = seen.lock().expect("the record");
        assert_eq!(
            seen.command.as_deref(),
            Some("git-receive-pack '/infra.git'")
        );
        assert!(seen.env.is_empty(), "{:?}", seen.env);
        assert_eq!(seen.received, b"0000");
        assert!(seen.eof);
    }

    // A remote program that fails is refused with what it wrote to standard error and its exit
    // status; upload-pack runs with protocol version 2 asked for.
    #[tokio::test(flavor = "multi_thread")]
    async fn failing_remote_is_refused_with_its_stderr() {
        let (host, client) = (key(1), key(2));
        let (remote, seen) = serve(
            &host,
            host.public_key(),
            &client,
            Answer::Fail(
                "fatal: '/infra.git' does not appear to be a git repository\n",
                128,
            ),
        )
        .await;
        let refusal = run(&remote, client, Service::UploadPack, |mut transport| {
            gix::protocol::handshake(
                &mut transport,
                Service::UploadPack,
                |_| Ok(None),
                Vec::new(),
                &mut gix::progress::Discard,
            )?;
            Ok(())
        })
        .await
        .expect_err("a failing remote");
        let said = std::iter::successors(Some(&refusal as &dyn std::error::Error), |e| e.source())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ");
        assert!(
            matches!(
                refusal,
                Error::Remote {
                    source: RemoteError::Exit { .. },
                    ..
                }
            ),
            "{said}"
        );
        assert!(
            said.contains("does not appear to be a git repository"),
            "{said}"
        );
        assert!(said.contains("exited with status 128"), "{said}");
        let seen = seen.lock().expect("the record");
        assert_eq!(
            seen.command.as_deref(),
            Some("git-upload-pack '/infra.git'")
        );
        assert_eq!(
            seen.env,
            [("GIT_PROTOCOL".to_owned(), "version=2".to_owned())]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn host_presenting_another_key_is_refused() {
        let (host, client) = (key(1), key(2));
        let (remote, seen) = serve(
            &host,
            key(3).public_key(),
            &client,
            Answer::Serve(Vec::new()),
        )
        .await;
        let refusal = run(&remote, client, Service::UploadPack, |_| Ok(()))
            .await
            .expect_err("another host key");
        assert!(
            matches!(
                refusal,
                Error::Remote {
                    source: RemoteError::HostKey { .. },
                    ..
                }
            ),
            "{refusal}"
        );
        assert!(seen.lock().expect("the record").command.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn key_the_remote_does_not_admit_is_refused() {
        let (host, client) = (key(1), key(2));
        let (remote, seen) =
            serve(&host, host.public_key(), &client, Answer::Serve(Vec::new())).await;
        let refusal = run(&remote, key(4), Service::UploadPack, |_| Ok(()))
            .await
            .expect_err("an unregistered key");
        assert!(
            matches!(
                refusal,
                Error::Remote {
                    source: RemoteError::Authentication { .. },
                    ..
                }
            ),
            "{refusal}"
        );
        assert!(seen.lock().expect("the record").command.is_none());
    }
}
