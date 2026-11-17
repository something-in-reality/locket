//! exec's service on Linux: [`Server`], the protocol handler routed on [`ALPN`](crate::ALPN).

mod shpool;
mod user;

use std::collections::BTreeSet;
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
use tokio::sync::{Mutex, watch};
use tracing::{debug, info};

use crate::error::{Error, Result};
use crate::protocol::{Command, Exec, Input, List, Message, Output, Protocol, Session, Size, Status};
use shpool::Shpool;

/// The size of one read from a command's output or a terminal.
const CHUNK: usize = 16 * 1024;

/// exec's service: the endpoints it answers, the users it runs as, and the directory holding each
/// user's shpool runtime directory.
///
/// It answers a connection only from an endpoint in `operators` as the connection opens, and
/// closes any other with the reason. A request names a user among `users`, or root. A command runs
/// in the user's login environment; a session attaches `shpool` to the daemon whose
/// `XDG_RUNTIME_DIR` is `<runtime>/<user>`, which the exec NixOS module runs as
/// `shpool@<user>.service` with `runtime` at `/run/shpool`.
///
/// As root, the service runs every program through `runuser --user`; as another user, it serves
/// that user alone.
///
/// # Examples
///
/// The host process serving exec on its router, for the operator's endpoints of the newest
/// declaration:
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// use exec::server::Server;
/// use iroh::protocol::Router;
/// use iroh::{Endpoint, EndpointId};
/// use tokio::sync::watch;
///
/// # fn serve(endpoint: Endpoint, operators: watch::Receiver<BTreeSet<EndpointId>>) -> Router {
/// let users = BTreeSet::from(["dyl".to_owned()]);
/// let server = Server::new(operators, users, "/run/shpool");
/// Router::builder(endpoint).accept(exec::ALPN, server).spawn()
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Server {
    operators: watch::Receiver<BTreeSet<EndpointId>>,
    users: Arc<BTreeSet<String>>,
    runtime: Arc<Path>,
    attaching: Arc<Mutex<()>>,
}

impl Server {
    /// Returns the service answering the endpoints `operators` holds as each connection opens,
    /// for `users` and root, with each user's shpool runtime directory under `runtime`.
    #[must_use]
    pub fn new(
        operators: watch::Receiver<BTreeSet<EndpointId>>,
        users: BTreeSet<String>,
        runtime: impl Into<PathBuf>,
    ) -> Server {
        Server {
            operators,
            users: Arc::new(users),
            runtime: Arc::from(runtime.into()),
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
            let sessions = Shpool::new(&self.runtime, &user)?.list().await?;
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
            info!(user, ?command, "exec");
            match command {
                Command::Run(argv) => run(&user, &argv, &tx, rx).await,
                Command::Session { size, term } => {
                    self.session(&user, size, &term, &tx, rx).await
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

    /// Attaches a pseudo-terminal to one of `user`'s sessions and relays it: input and window
    /// sizes to the terminal, its output to the client. Returns the shell's exit status, or
    /// `None` when the client leaves first, which closes the terminal and detaches the session.
    async fn session(
        &self,
        user: &str,
        size: Size,
        term: &str,
        tx: &mpsc::Sender<Output>,
        mut rx: mpsc::Receiver<Input>,
    ) -> Result<Option<Status>> {
        let shpool = Shpool::new(&self.runtime, user)?;
        let (mut child, pty) = {
            let _attaching = self.attaching.lock().await;
            shpool.attach(size, term).await?
        };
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
    /// Answers each request on `connection` on a task of its own when the endpoint at its other
    /// end is among the operator's endpoints, and closes it with the reason otherwise.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        if !self.operators.borrow().contains(&remote) {
            info!(%remote, "refused a connection from outside the operator's endpoints");
            let reason = format!(
                "expected one of the operator's endpoints, found {remote}; exec answers the \
                 endpoints the cluster's newest declaration names for its operator"
            );
            connection.close(1u32.into(), reason.as_bytes());
            return Ok(());
        }
        while let Some(message) = irpc_iroh::read_request::<Protocol>(&connection).await? {
            tokio::spawn(self.clone().handle(message));
        }
        Ok(())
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
    let group = child
        .id()
        .and_then(|id| Pid::from_raw(id.try_into().ok()?));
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
/// every holder of its other end has closed it, which ends it as end of file does.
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
