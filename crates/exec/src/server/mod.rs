//! exec's service on Linux and macOS: [`Server`], the protocol handler routed on
//! [`ALPN`](crate::ALPN). [`platform`] holds what differs between the two.

pub(crate) mod platform;
mod shpool;
mod user;

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use iroh::EndpointId;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use irpc::channel::mpsc;
use rustix::process::{Pid, Signal};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::error::{Error, Result};
use crate::protocol::{
    Command, Exec, Input, List, Message, Output, Protocol, Session, Size, Status,
};
use shpool::Shpool;

/// The size of one read from a command's output or a terminal.
const CHUNK: usize = 16 * 1024;

/// Whether exec answers an endpoint: the function it asks as each connection opens.
type Answers = dyn Fn(&EndpointId) -> bool + Send + Sync;

/// exec's service: the function that decides which endpoints it answers, the users it runs as,
/// and the directory holding each user's shpool socket.
///
/// It answers a connection only from an endpoint the function admits as the connection opens,
/// and closes any other with the reason. A request names a user among `users`, or root. A command
/// runs in the user's login environment; a session attaches `shpool` to the daemon whose socket
/// is `<sockets>/<user>/shpool.socket`, which the host's composition runs as the user: the
/// `shpool@<user>` systemd unit on NixOS, the `org.nixos.shpool-<user>` launchd daemon on macOS.
///
/// As root, the service runs every program through the platform's user switch, `runuser` on Linux
/// and `sudo` on macOS; as another user, it serves that user alone.
///
/// # Examples
///
/// The host process serving exec on its router, for the endpoints `answers` admits:
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// use exec::server::Server;
/// use iroh::protocol::Router;
/// use iroh::{Endpoint, EndpointId};
///
/// # fn serve(endpoint: Endpoint, answers: impl Fn(&EndpointId) -> bool + Send + Sync + 'static)
/// # -> Router {
/// let users = BTreeSet::from(["dyl".to_owned()]);
/// let server = Server::new(answers, users, "/run/shpool");
/// Router::builder(endpoint).accept(exec::ALPN, server).spawn()
/// # }
/// ```
#[derive(Clone)]
pub struct Server {
    answers: Arc<Answers>,
    users: Arc<BTreeSet<String>>,
    sockets: Arc<Path>,
    attaching: Arc<Mutex<()>>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("users", &self.users)
            .field("sockets", &self.sockets)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Returns the service answering each endpoint `answers` admits as its connection opens, for
    /// `users` and root, with each user's shpool socket under `sockets`.
    #[must_use]
    pub fn new(
        answers: impl Fn(&EndpointId) -> bool + Send + Sync + 'static,
        users: BTreeSet<String>,
        sockets: impl Into<PathBuf>,
    ) -> Server {
        Server {
            answers: Arc::new(answers),
            users: Arc::new(users),
            sockets: Arc::from(sockets.into()),
            attaching: Arc::default(),
        }
    }

    /// Answers one request.
    async fn handle(self, message: Message) {
        match message {
            Message::Exec(exec) => self.exec(exec).await,
            Message::List(list) => self.list(list).await,
        }
    }

    /// Returns `user` when the host declares it or it is root.
    fn user(&self, user: String) -> Result<String> {
        if user == "root" || self.users.contains(&user) {
            Ok(user)
        } else {
            Err(Error::User { user })
        }
    }

    /// Sends the user's sessions, or the reason they are refused.
    async fn list(&self, list: WithChannels<List, Protocol>) {
        let WithChannels {
            inner: List { user },
            tx,
            ..
        } = list;
        let sessions = async {
            let user = self.user(user)?;
            let sessions = Shpool::new(&self.sockets, &user)?.list().await?;
            Ok::<_, Error>(sessions.into_iter().map(Session::from).collect())
        };
        let answer = sessions.await.map_err(|error| error.reason());
        tx.send(answer).await.ok();
    }

    /// Runs the command, sending its output and then its exit status, or the reason it is
    /// refused. A client that leaves first ends the command unanswered.
    async fn exec(&self, exec: WithChannels<Exec, Protocol>) {
        let WithChannels {
            inner: Exec { user, command },
            tx,
            rx,
            ..
        } = exec;
        let status = async {
            let user = self.user(user)?;
            info!(user, %command, "exec");
            match command {
                Command::Run(argv) => run(&user, &argv, &tx, rx).await,
                Command::Session { size, term, name } => {
                    self.session(&user, size, &term, name.as_deref(), &tx, rx)
                        .await
                }
            }
        };
        let output = match status.await {
            Ok(Some(status)) => Output::Exit(status),
            Ok(None) => return,
            Err(error) => {
                info!(%error, "refused");
                Output::Refused(error.reason())
            }
        };
        tx.send(output).await.ok();
    }

    /// Attaches a pseudo-terminal to one of `user`'s sessions, `name` or by the session rule,
    /// sends the session's name, and relays it: input and window sizes to the terminal, its
    /// output to the client. Returns the shell's exit status, or `None` when the client leaves
    /// first, which closes the terminal and detaches the session.
    async fn session(
        &self,
        user: &str,
        size: Size,
        term: &str,
        name: Option<&str>,
        tx: &mpsc::Sender<Output>,
        mut rx: mpsc::Receiver<Input>,
    ) -> Result<Option<Status>> {
        let shpool = Shpool::new(&self.sockets, user)?;
        let (name, mut child, pty) = {
            let _attaching = self.attaching.lock().await;
            shpool.attach(size, term, name).await?
        };
        if tx.send(Output::Session(name)).await.is_err() {
            return Ok(None);
        }
        let (mut reader, mut writer) = pty.into_split();
        let output = async {
            relay(&mut reader, tx, Output::Stdout).await?;
            Ok::<_, Error>(Status::from(child.wait().await?))
        };
        let input = async {
            while let Ok(Some(input)) = rx.recv().await {
                match input {
                    Input::Stdin(bytes) => writer.write_all(&bytes).await?,
                    Input::Resize(size) => writer.resize(size.into())?,
                    Input::Eof => {}
                }
            }
            Ok::<_, Error>(())
        };
        tokio::select! {
            status = output => status.map(Some),
            left = input => {
                debug!(user, "the client left; the session detaches");
                left.map(|()| None)
            }
        }
    }
}

impl ProtocolHandler for Server {
    /// Answers each request on `connection` on a task of its own when the service answers the
    /// endpoint at its other end, until the connection ends, and closes it with the reason
    /// otherwise. A connection its peer left without closing, as when the peer's process is
    /// killed or its machine sleeps, ends as a closed one does; a request that fails to read on
    /// an open connection is logged and ends it.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        if !(self.answers)(&remote) {
            info!(%remote, "refused a connection from an endpoint exec does not answer");
            let reason = format!("expected an endpoint exec answers, found {remote}");
            connection.close(1u32.into(), reason.as_bytes());
            return Ok(());
        }
        loop {
            match irpc::rpc::read_request::<Protocol>(&connection).await {
                Ok(Some(message)) => drop(tokio::spawn(self.clone().handle(message))),
                Ok(None) => return Ok(()),
                Err(error) if connection.close_reason().is_some() => {
                    debug!(%remote, %error, "the connection ended");
                    return Ok(());
                }
                Err(error) => {
                    warn!(%remote, %error, "reading a request");
                    return Err(error.into());
                }
            }
        }
    }
}

impl From<shpool_protocol::Session> for Session {
    fn from(session: shpool_protocol::Session) -> Self {
        Session {
            name: session.name,
            attached: matches!(session.status, shpool_protocol::SessionStatus::Attached),
        }
    }
}

/// Runs `argv` as `user` with its stdio piped, relays input to its stdin and its stdout and
/// stderr out, and returns its exit status. A client that leaves first hangs up the command's
/// process group, and the answer is `None`.
async fn run(
    user: &str,
    argv: &[String],
    tx: &mpsc::Sender<Output>,
    mut rx: mpsc::Receiver<Input>,
) -> Result<Option<Status>> {
    let mut command = user::login(user, argv)?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|source| Error::Spawn {
            program: PathBuf::from(command.as_std().get_program()),
            source,
        })?;
    let group = child.id().and_then(|id| Pid::from_raw(id.try_into().ok()?));
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let output = async {
        tokio::try_join!(
            relay(&mut stdout, tx, Output::Stdout),
            relay(&mut stderr, tx, Output::Stderr),
        )?;
        Ok::<_, Error>(Status::from(child.wait().await?))
    };
    let input = async {
        while let Ok(Some(input)) = rx.recv().await {
            match input {
                Input::Stdin(bytes) => {
                    if let Some(pipe) = &mut stdin
                        && pipe.write_all(&bytes).await.is_err()
                    {
                        stdin = None;
                    }
                }
                Input::Eof => stdin = None,
                Input::Resize(_) => {}
            }
        }
    };
    tokio::select! {
        status = output => status.map(Some),
        () = input => {
            if let Some(group) = group {
                rustix::process::kill_process_group(group, Signal::HUP).ok();
            }
            debug!(user, "the client left; the command is hung up");
            Ok(None)
        }
    }
}

/// Sends what `reader` yields as `output`s until it ends. A terminal's master reads `EIO` once
/// every process holding its other end has closed it, which ends it as end of file does.
async fn relay(
    reader: &mut (impl AsyncRead + Unpin),
    tx: &mpsc::Sender<Output>,
    output: fn(Vec<u8>) -> Output,
) -> Result<()> {
    let mut buffer = vec![0; CHUNK];
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) => return Ok(()),
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {
                return Ok(());
            }
            read => read?,
        };
        tx.send(output(buffer[..read].to_vec()))
            .await
            .map_err(irpc::Error::from)?;
    }
}
