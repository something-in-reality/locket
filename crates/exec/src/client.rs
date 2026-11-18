//! [`Client`]: a host's exec, reached over iroh. Each request opens a connection of its own, whose
//! short idle timeout bounds how long a vanished client holds a session attached; a session whose
//! connection ends is attached again on a new one.

use std::convert::Infallible;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use futures_util::stream;
use iroh::endpoint::{ConnectError, ConnectOptions, Connection, QuicTransportConfig};
use iroh::{Endpoint, EndpointId};
use irpc::channel::mpsc;
use rustix::termios::{OptionalActions, Termios};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio_util::io::StreamReader;

use crate::ALPN;
use crate::error::{Error, Result};
use crate::protocol::{Command, Exec, Input, List, Output, Protocol, Session, Size, Status};

/// How many messages a stream buffers in process.
const BUFFER: usize = 64;

/// The size of one read from stdin or the terminal.
const CHUNK: usize = 16 * 1024;

/// How long a connection lives without a packet from the host.
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the client sends a packet on an idle connection.
const KEEP_ALIVE: Duration = Duration::from_secs(1);

/// The first wait before a session whose connection ended is attached again; each wait after
/// doubles, up to 8 s.
const AGAIN: Duration = Duration::from_millis(250);

/// How long a session whose connection ended is attached again before the client gives up.
const AGAIN_WITHIN: Duration = Duration::from_secs(300);

/// The waits before each attach of a session whose connection ended.
const AGAIN_BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(AGAIN)
    .with_max_delay(Duration::from_secs(8))
    .with_total_delay(Some(AGAIN_WITHIN))
    .without_max_times();

/// The `TERM` a session starts with when the client's own is unset or empty.
const TERM: &str = "xterm-256color";

/// A host's exec: its endpoint id, dialled with this endpoint on [`ALPN`].
///
/// Each method opens a connection for its request and closes it when it returns or is dropped,
/// so the host hangs up a command, or detaches a session, as soon as the client leaves.
///
/// # Examples
///
/// The `belmont` command running an argument vector, wired to its standard streams:
///
/// ```no_run
/// use std::process::ExitCode;
///
/// use exec::Client;
/// use iroh::{Endpoint, EndpointId};
///
/// # async fn run(endpoint: Endpoint, host: EndpointId) -> exec::Result<ExitCode> {
/// let client = Client::new(endpoint, host);
/// let argv = vec!["uname".to_owned(), "-a".to_owned()];
/// let status = client
///     .run("root", argv, std::io::stdin(), tokio::io::stdout(), tokio::io::stderr())
///     .await?;
/// Ok(ExitCode::from(status))
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Client {
    endpoint: Endpoint,
    host: EndpointId,
}

impl Client {
    /// Returns the client of `host`'s exec, dialled with `endpoint`.
    #[must_use]
    pub fn new(endpoint: Endpoint, host: EndpointId) -> Client {
        Client { endpoint, host }
    }

    /// Runs `argv` on the host as `user`, in the user's login environment, and returns its exit
    /// status. The host executes the vector as given, without parsing it.
    ///
    /// The command reads `stdin`, then its end; its stdout and stderr reach `stdout` and `stderr`.
    /// `stdin` is read on a thread of its own, as tokio's documentation recommends for standard
    /// input: the status returns once the command exits, and the runtime shuts down without
    /// waiting for a read that never ends. Dropping the future hangs up the command.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the host refuses: `user` is neither one it declares nor root, or the
    /// program fails to start. [`Error::Connect`] and [`Error::Connection`] when the host is
    /// unreachable or closes the connection, as it does for an endpoint it does not answer.
    /// [`Error::Io`] when a local stream fails.
    pub async fn run(
        &self,
        user: &str,
        argv: Vec<String>,
        stdin: impl io::Read + Send + 'static,
        stdout: impl AsyncWrite + Unpin,
        stderr: impl AsyncWrite + Unpin,
    ) -> Result<Status> {
        let (connection, client) = self.connect().await?;
        let request = Exec {
            user: user.to_owned(),
            command: Command::Run(argv),
        };
        let (inputs, outputs) = client.bidi_streaming(request, BUFFER, BUFFER).await?;
        let mut named = None;
        let receiving = receive(outputs, stdout, stderr, &mut named);
        tokio::pin!(receiving);
        let status = tokio::select! {
            status = &mut receiving => status,
            Err(error) = send(&inputs, reader(stdin)) => match error {
                // The host closed its end of the input, and its output holds the reason.
                Error::Connection(_) => receiving.await,
                error => Err(error),
            },
        };
        connection.close(0u32.into(), b"");
        status
    }

    /// Opens `user`'s login shell on the host in `terminal`, held by a session, and returns the
    /// shell's exit status once it exits.
    ///
    /// The session is the most recently detached of the user's sessions, else a new one; a
    /// session another terminal holds is never taken over. When the connection ends and the
    /// session has not, as when the host's process restarts, a laptop sleeps or a network
    /// changes, the client connects and attaches the same session again, on a doubling backoff
    /// from [`AGAIN`] for at most [`AGAIN_WITHIN`], and writes one line to the terminal saying
    /// so. The terminal is in raw mode until the method returns or its future is dropped, and
    /// each `SIGWINCH` the process receives sends the terminal's new size. The session starts
    /// with the process's `TERM`. Dropping the future detaches the session, which keeps running.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the host refuses: `user` is neither one it declares nor root, the
    /// user's shpool is not running, or the session ended while detached. [`Error::Connect`] and
    /// [`Error::Connection`] as for [`Client::run`], before the session is attached, or once the
    /// backoff gives up. [`Error::Io`] when `terminal` is no terminal or fails, and when its input
    /// ends, as a terminal's does when it hangs up, which detaches the session.
    pub async fn session(&self, user: &str, terminal: impl AsFd) -> Result<Status> {
        let terminal = File::from(terminal.as_fd().try_clone_to_owned()?);
        let term = std::env::var("TERM")
            .ok()
            .filter(|term| !term.is_empty())
            .unwrap_or_else(|| TERM.to_owned());
        let mut window = signal(SignalKind::window_change())?;
        let _raw = RawMode::enable(&terminal)?;
        let mut input = reader(terminal.try_clone()?);
        let mut output = tokio::fs::File::from_std(terminal.try_clone()?);
        let mut name = None;
        let mut backoff = AGAIN_BACKOFF.build();
        loop {
            let size = Size::from(rustix::termios::tcgetwinsize(&terminal)?);
            let request = Exec {
                user: user.to_owned(),
                command: Command::Session {
                    size,
                    term: term.clone(),
                    name: name.clone(),
                },
            };
            let mut named = None;
            let attached = self
                .attach(
                    request,
                    &terminal,
                    &mut window,
                    &mut input,
                    &mut output,
                    &mut named,
                )
                .await;
            if named.is_some() {
                name = named;
                backoff = AGAIN_BACKOFF.build();
            }
            let error = match attached {
                Ok(status) => return Ok(status),
                Err(error) if error.is_lost() => error,
                Err(error) => return Err(error),
            };
            let (Some(session), Some(delay)) = (&name, backoff.next()) else {
                return Err(error);
            };
            let line = format!(
                "\r\nbelmont: the connection to the host ended; attaching session `{session}` \
                 again\r\n"
            );
            output.write_all(line.as_bytes()).await?;
            output.flush().await?;
            tokio::time::sleep(delay).await;
        }
    }

    /// Sends `request`, a session's, on a new connection and relays `terminal` to it until the
    /// shell exits, which returns its status, or the connection or the terminal fails, which
    /// returns the error. The session's name, once the host sends it, is set in `named`.
    async fn attach(
        &self,
        request: Exec,
        terminal: &File,
        window: &mut Signal,
        input: &mut (impl AsyncRead + Unpin),
        output: &mut tokio::fs::File,
        named: &mut Option<String>,
    ) -> Result<Status> {
        let (connection, client) = self.connect().await?;
        let (inputs, outputs) = client.bidi_streaming(request, BUFFER, BUFFER).await?;
        let resizes = async {
            while window.recv().await.is_some() {
                let size = Size::from(rustix::termios::tcgetwinsize(terminal)?);
                inputs
                    .send(Input::Resize(size))
                    .await
                    .map_err(irpc::Error::from)?;
            }
            std::future::pending::<Result<Infallible>>().await
        };
        let receiving = receive(outputs, output, tokio::io::sink(), named);
        tokio::pin!(receiving);
        let status = tokio::select! {
            status = &mut receiving => status,
            sent = send(&inputs, input) => match sent {
                Ok(()) => Err(Error::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the terminal closed, which detaches the session",
                ))),
                // The host closed its end of the input, and its output holds the reason.
                Err(Error::Connection(_)) => receiving.await,
                Err(error) => Err(error),
            },
            Err(error) = resizes => Err(error),
        };
        connection.close(0u32.into(), b"");
        status
    }

    /// Returns `user`'s sessions on the host.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the host refuses: `user` is neither one it declares nor root, or the
    /// user's shpool is not running. [`Error::Connect`] and [`Error::Connection`] as for
    /// [`Client::run`].
    pub async fn list(&self, user: &str) -> Result<Vec<Session>> {
        let (connection, client) = self.connect().await?;
        let sessions = client.rpc(List {
            user: user.to_owned(),
        });
        let sessions = sessions.await;
        connection.close(0u32.into(), b"");
        sessions?.map_err(|reason| Error::Refused { reason })
    }

    /// Opens a connection to the host with a short idle timeout, and the irpc client on it.
    async fn connect(&self) -> Result<(Connection, irpc::Client<Protocol>)> {
        let transport = QuicTransportConfig::builder()
            .keep_alive_interval(KEEP_ALIVE)
            .max_idle_timeout(Some(
                IDLE_TIMEOUT.try_into().expect("5 s is a QUIC idle timeout"),
            ))
            .build();
        let options = ConnectOptions::new().with_transport_config(transport);
        let connecting = self
            .endpoint
            .connect_with_opts(self.host, ALPN, options)
            .await
            .map_err(ConnectError::from)?;
        let connection = connecting.await.map_err(ConnectError::from)?;
        let client = irpc::Client::boxed(connection.clone());
        Ok((connection, client))
    }
}

/// Writes each output to `stdout` or `stderr` until the exit status, which it returns, and sets
/// the name of the session the host attached in `named`.
async fn receive(
    mut outputs: mpsc::Receiver<Output>,
    mut stdout: impl AsyncWrite + Unpin,
    mut stderr: impl AsyncWrite + Unpin,
    named: &mut Option<String>,
) -> Result<Status> {
    loop {
        let output = outputs.recv().await.map_err(irpc::Error::from)?;
        match output {
            Some(Output::Stdout(bytes)) => {
                stdout.write_all(&bytes).await?;
                stdout.flush().await?;
            }
            Some(Output::Stderr(bytes)) => {
                stderr.write_all(&bytes).await?;
                stderr.flush().await?;
            }
            Some(Output::Exit(status)) => return Ok(status),
            Some(Output::Refused(reason)) => return Err(Error::Refused { reason }),
            Some(Output::Session(name)) => *named = Some(name),
            None => {
                return Err(Error::Protocol {
                    expected: "the command's exit status",
                    found: "the end of the stream",
                });
            }
        }
    }
}

/// Sends what `stdin` yields, then [`Input::Eof`], and returns. The stream stays open while
/// `inputs` lives, since its end tells the host the client left.
async fn send(inputs: &mpsc::Sender<Input>, mut stdin: impl AsyncRead + Unpin) -> Result<()> {
    let mut buffer = vec![0; CHUNK];
    loop {
        let read = stdin.read(&mut buffer).await?;
        let input = match read {
            0 => Input::Eof,
            read => Input::Stdin(buffer[..read].to_vec()),
        };
        inputs.send(input).await.map_err(irpc::Error::from)?;
        if read == 0 {
            return Ok(());
        }
    }
}

/// Returns what `input` yields, read on a thread of its own: a blocking read is never cancelled,
/// and the thread ends with the input's end, the reader's drop, or the process.
fn reader(mut input: impl io::Read + Send + 'static) -> impl AsyncRead + Unpin {
    let (sender, mut chunks) = tokio::sync::mpsc::channel(BUFFER);
    std::thread::spawn(move || {
        let mut buffer = vec![0; CHUNK];
        while let Ok(read @ 1..) = input.read(&mut buffer) {
            if sender
                .blocking_send(Bytes::copy_from_slice(&buffer[..read]))
                .is_err()
            {
                break;
            }
        }
    });
    let chunks = stream::poll_fn(move |context| {
        chunks
            .poll_recv(context)
            .map(|chunk| chunk.map(Ok::<_, io::Error>))
    });
    StreamReader::new(chunks)
}

/// A terminal in raw mode, restored to its original mode on drop.
#[derive(Debug)]
struct RawMode<'a> {
    terminal: &'a File,
    original: Termios,
}

impl<'a> RawMode<'a> {
    /// Puts `terminal` in raw mode.
    fn enable(terminal: &'a File) -> Result<RawMode<'a>> {
        let original = rustix::termios::tcgetattr(terminal)?;
        let mut raw = original.clone();
        raw.make_raw();
        rustix::termios::tcsetattr(terminal, OptionalActions::Now, &raw)?;
        Ok(RawMode { terminal, original })
    }
}

impl Drop for RawMode<'_> {
    fn drop(&mut self) {
        rustix::termios::tcsetattr(self.terminal, OptionalActions::Now, &self.original).ok();
    }
}
