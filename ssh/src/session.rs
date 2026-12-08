//! [`Session`], an SSH connection to a host's sshd, and [`open`], the request it runs over.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt as _;
use kernel::{Kernel, Message, Pipe};
use locket::native::{self, Request as _};
use russh::client::{self, Handle, Msg};
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, Disconnect, Pty, Sig};
use rustix::process::Signal;
use rustix::termios::{self, OptionalActions, SpecialCodeIndex, Termios, Winsize};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::io::{ReaderStream, StreamReader};

use crate::error::{Error, Result};
use crate::keys::Keys;

/// The interval of keepalives while the host sends nothing, OpenSSH's `ServerAliveInterval`:
/// nothing else ends a session with a guest that was reset.
const ALIVE: Duration = Duration::from_secs(15);

/// The keepalives left unanswered that end a session, OpenSSH's `ServerAliveCountMax`.
const ALIVE_MAX: usize = 3;

/// The extended data type of standard error (RFC 4254, section 5.2).
const STDERR: u32 = 1;

/// The value of a disabled control character in this platform's `termios`, `_POSIX_VDISABLE`.
const VDISABLE: u8 = if cfg!(target_os = "macos") { 0xff } else { 0 };

/// The value of a disabled control character in SSH's terminal modes (RFC 4254, section 8).
const SSH_VDISABLE: u32 = 255;

/// The bytes a session's input holds before a write waits for the host to take them.
const BUFFER: usize = 64 * 1024;

/// Opens a session with the sshd of the host `host`: sends [`locket::ssh::Session`] through
/// `kernel` as the command's component, and returns the request's stream and the response's as
/// one stream.
///
/// # Errors
///
/// [`Error::Open`].
pub async fn open(
    kernel: &Kernel,
    host: &str,
) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + 'static + use<>> {
    let refused = |source: locket::Error| Error::Open {
        host: host.to_owned(),
        source,
    };
    let interface = locket::ssh::Session::INTERFACE;
    let ssh = kernel.export(native::LOCKET, native::SSH, interface, Some(host));
    let ssh = ssh.map_err(refused)?;
    let (input, writer) = tokio::io::simplex(BUFFER);
    let input: Pipe =
        Box::pin(ReaderStream::new(input).map_err(|error| {
            locket::Error::Retry(format!("session input failed to read: {error}"))
        }));
    let request = Message {
        bytes: locket::encode(&locket::ssh::Session),
        streams: vec![input],
    };
    let response = ssh.call("", request).await.map_err(refused)?;
    locket::decode::<()>(&response.bytes).map_err(refused)?;
    let output = response.streams.into_iter().next();
    let output =
        output.ok_or_else(|| refused(locket::Error::Reject("no session stream".into())))?;
    let reader = StreamReader::new(output.map_err(io::Error::other));
    Ok(tokio::io::join(reader, writer))
}

/// An SSH connection to a host's sshd, as one of its users.
///
/// [`Session::connect`] speaks SSH over any stream to the host's sshd: [`open`]'s through the
/// kernels, or a guest's channel from its hypervisor. It accepts the host key the host's seed
/// derives and no other, and authenticates with the user key the seed derives, which the host's sshd authorizes
/// for each user, so it reads no `known_hosts`, agent or key file.
///
/// # Examples
///
/// ```no_run
/// use identity::{Locket, Seed};
///
/// # async fn run(kernel: kernel::Kernel, locket: Seed<Locket>) -> ssh::Result<()> {
/// let host = locket.child(&"dev-3".parse().expect("a name"));
/// let stream = ssh::open(&kernel, "dev-3").await?;
/// let session = ssh::Session::connect(stream, &ssh::Keys::from(&host), "root").await?;
/// let argv = ["uname".to_owned(), "-a".to_owned()];
/// let exit = session.attach(&argv).await?;
/// session.close().await?;
/// std::process::exit(exit.code().into());
/// # }
/// ```
pub struct Session {
    handle: Handle<HostKey>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

impl Session {
    /// Opens an SSH connection over `stream` to the sshd of the host whose keys are `keys`, and
    /// authenticates as `user`.
    ///
    /// # Errors
    ///
    /// [`Error::HostKey`], [`Error::Handshake`] and [`Error::Refused`].
    pub async fn connect<S>(stream: S, keys: &Keys, user: &str) -> Result<Session>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let host = HostKey(keys.host_key().clone());
        let mut handle = client::connect_stream(Arc::new(config()), stream, host)
            .await
            .map_err(|source| match source {
                russh::Error::UnknownKey => Error::HostKey,
                source => Error::Handshake(source),
            })?;
        let key = PrivateKeyWithHashAlg::new(Arc::new(keys.user_key().clone()), None);
        let authenticated = handle
            .authenticate_publickey(user, key)
            .await
            .map_err(Error::Handshake)?;
        if !authenticated.success() {
            return Err(Error::Refused {
                user: user.to_owned(),
            });
        }
        Ok(Session { handle })
    }

    /// Runs `argv` on the host, or the user's login shell when it is empty, with `stdin`,
    /// `stdout` and `stderr` as its standard streams, and returns how it exited.
    ///
    /// Each word of `argv` is quoted, so the user's shell on the host runs `argv` as given. The
    /// end of `stdin` ends the command's input; the streams carry bytes as they are.
    ///
    /// # Errors
    ///
    /// [`Error::Quote`], [`Error::Session`], [`Error::Request`], [`Error::Output`] and
    /// [`Error::Lost`].
    pub async fn exec(
        &self,
        argv: &[String],
        stdin: impl AsyncRead + Unpin,
        stdout: impl AsyncWrite + Unpin,
        stderr: impl AsyncWrite + Unpin,
    ) -> Result<Exit> {
        let channel = self.channel().await?;
        start(&channel, argv).await?;
        // No control is sent: the sender is dropped.
        let (_, controls) = mpsc::unbounded_channel();
        relay(channel, stdin, stdout, stderr, controls).await
    }

    /// Runs `argv` as [`Session::exec`] does with this process's standard streams, and returns
    /// how it exited.
    ///
    /// With an empty `argv` and standard input a terminal, the login shell runs in a terminal of
    /// the host: the local terminal is in raw mode until the session ends, on every path, and
    /// the host's follows its size. The session carries `COLORTERM`, and each SIGINT, SIGTERM,
    /// SIGHUP and SIGQUIT this process receives is sent to the command.
    ///
    /// # Errors
    ///
    /// [`Error::Terminal`] and the errors of [`Session::exec`].
    pub async fn attach(&self, argv: &[String]) -> Result<Exit> {
        let channel = self.channel().await?;
        if let Ok(colorterm) = std::env::var("COLORTERM") {
            (channel.set_env(false, "COLORTERM", colorterm).await).map_err(Error::Session)?;
        }
        let (controls, received) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        let stdin = io::stdin();
        let raw = if argv.is_empty() && termios::isatty(&stdin) {
            let size = termios::tcgetwinsize(&stdin).map_err(terminal)?;
            let held = termios::tcgetattr(&stdin).map_err(terminal)?;
            // An unset `TERM` is sent empty, as OpenSSH sends it.
            let term = std::env::var("TERM").unwrap_or_default();
            channel
                .request_pty(
                    false,
                    &term,
                    size.ws_col.into(),
                    size.ws_row.into(),
                    size.ws_xpixel.into(),
                    size.ws_ypixel.into(),
                    &modes(&held),
                )
                .await
                .map_err(Error::Session)?;
            let mut changes = signal(SignalKind::window_change()).map_err(terminal)?;
            let resized = controls.clone();
            tasks.spawn(async move {
                while changes.recv().await.is_some() {
                    // A size that fails to read leaves the host's as it is.
                    if let Ok(size) = termios::tcgetwinsize(io::stdin())
                        && resized.send(Control::Resize(size)).is_err()
                    {
                        break;
                    }
                }
            });
            Some(Raw::enter(held)?)
        } else {
            None
        };
        for (kind, sig) in [
            (SignalKind::interrupt(), Sig::INT),
            (SignalKind::terminate(), Sig::TERM),
            (SignalKind::hangup(), Sig::HUP),
            (SignalKind::quit(), Sig::QUIT),
        ] {
            let mut received = signal(kind).map_err(terminal)?;
            let forwarded = controls.clone();
            tasks.spawn(async move {
                while received.recv().await.is_some() {
                    if forwarded.send(Control::Signal(sig.clone())).is_err() {
                        break;
                    }
                }
            });
        }
        drop(controls);
        start(&channel, argv).await?;
        let input = threaded(io::stdin()).map_err(terminal)?;
        let exit = relay(
            channel,
            input,
            tokio::io::stdout(),
            tokio::io::stderr(),
            received,
        )
        .await;
        drop(raw);
        exit
    }

    /// Ends the connection.
    ///
    /// # Errors
    ///
    /// [`Error::Session`].
    pub async fn close(self) -> Result<()> {
        self.handle
            .disconnect(Disconnect::ByApplication, "", "")
            .await
            .map_err(Error::Session)
    }

    /// Opens a session channel.
    async fn channel(&self) -> Result<Channel<Msg>> {
        self.handle
            .channel_open_session()
            .await
            .map_err(Error::Session)
    }
}

/// How a command on a host exited.
#[derive(Debug, Clone)]
pub enum Exit {
    /// It exited with this status.
    Status(u32),
    /// This signal ended it.
    Signal(Sig),
}

impl Exit {
    /// Returns the exit code a shell reports of the command: its status, or 128 plus the
    /// signal's number on this platform; 255, as OpenSSH's `ssh` exits without a status, for a
    /// status beyond a byte or a signal this platform does not number.
    pub fn code(&self) -> u8 {
        match self {
            Exit::Status(status) => u8::try_from(*status).unwrap_or(u8::MAX),
            Exit::Signal(sig) => number(sig)
                .and_then(|number| u8::try_from(128 + number.as_raw()).ok())
                .unwrap_or(u8::MAX),
        }
    }
}

/// Returns this platform's signal of `sig`, named as RFC 4254 names it.
fn number(sig: &Sig) -> Option<Signal> {
    Some(match sig {
        Sig::ABRT => Signal::ABORT,
        Sig::ALRM => Signal::ALARM,
        Sig::FPE => Signal::FPE,
        Sig::HUP => Signal::HUP,
        Sig::ILL => Signal::ILL,
        Sig::INT => Signal::INT,
        Sig::KILL => Signal::KILL,
        Sig::PIPE => Signal::PIPE,
        Sig::QUIT => Signal::QUIT,
        Sig::SEGV => Signal::SEGV,
        Sig::TERM => Signal::TERM,
        Sig::USR1 => Signal::USR1,
        Sig::Custom(name) if name == "USR2" => Signal::USR2,
        Sig::Custom(_) => return None,
    })
}

/// Returns the configuration of a session: its keepalives, with russh's algorithms.
fn config() -> client::Config {
    client::Config {
        keepalive_interval: Some(ALIVE),
        keepalive_max: ALIVE_MAX,
        ..client::Config::default()
    }
}

/// The client's handler: it accepts the host key it holds and no other.
struct HostKey(PublicKey);

impl client::Handler for HostKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        presented: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(matches!(
            presented,
            PublicKeyOrCertificate::PublicKey { key, .. } if key.key_data() == self.0.key_data()
        ))
    }
}

/// What a session sends its command besides input.
#[derive(Debug)]
enum Control {
    /// A signal for the command.
    Signal(Sig),
    /// The terminal's new size.
    Resize(Winsize),
}

/// Asks the host to run `argv` on `channel`, or the login shell when it is empty, quoting each
/// word for the user's shell.
async fn start(channel: &Channel<Msg>, argv: &[String]) -> Result<()> {
    let started = if argv.is_empty() {
        channel.request_shell(true).await
    } else {
        let command = shlex::try_join(argv.iter().map(String::as_str))?;
        channel.exec(true, command).await
    };
    started.map_err(Error::Session)
}

/// Carries `stdin` to the command on `channel`, its output to `stdout` and `stderr`, and each of
/// `controls`, until the host closes the channel, and returns how the command exited.
///
/// The end of `stdin` sends the command's end of input. An input that fails to read or to send
/// ends the input as its end does, as when the command exits before reading it all.
async fn relay(
    channel: Channel<Msg>,
    mut stdin: impl AsyncRead + Unpin,
    mut stdout: impl AsyncWrite + Unpin,
    mut stderr: impl AsyncWrite + Unpin,
    mut controls: mpsc::UnboundedReceiver<Control>,
) -> Result<Exit> {
    let (mut read, write) = channel.split();
    let mut writer = write.make_writer();
    let sent = async {
        tokio::io::copy(&mut stdin, &mut writer).await?;
        writer.shutdown().await
    };
    tokio::pin!(sent);
    let (mut sending, mut controlling) = (true, true);
    let mut exit = None;
    loop {
        tokio::select! {
            // A failed input ends the input, as its end does.
            _ = &mut sent, if sending => sending = false,
            control = controls.recv(), if controlling => match control {
                Some(Control::Signal(sig)) => write.signal(sig).await.map_err(Error::Session)?,
                Some(Control::Resize(size)) => write
                    .window_change(
                        size.ws_col.into(),
                        size.ws_row.into(),
                        size.ws_xpixel.into(),
                        size.ws_ypixel.into(),
                    )
                    .await
                    .map_err(Error::Session)?,
                None => controlling = false,
            },
            message = read.wait() => match message {
                Some(ChannelMsg::Data { data }) => write_all(&mut stdout, &data).await?,
                Some(ChannelMsg::ExtendedData { data, ext: STDERR }) => {
                    write_all(&mut stderr, &data).await?;
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    exit = Some(Exit::Status(exit_status));
                }
                Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                    exit = Some(Exit::Signal(signal_name));
                }
                Some(ChannelMsg::Failure) => return Err(Error::Request),
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            },
        }
    }
    exit.ok_or(Error::Lost)
}

/// Writes `data` to `output` and flushes it, so a terminal shows it at once.
async fn write_all(output: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> Result<()> {
    output.write_all(data).await.map_err(Error::Output)?;
    output.flush().await.map_err(Error::Output)
}

/// Returns `error` of the local terminal as [`Error::Terminal`].
fn terminal(error: impl Into<io::Error>) -> Error {
    Error::Terminal(error.into())
}

/// Returns the control characters of `held`, the local terminal's modes, as SSH's terminal modes,
/// as OpenSSH sends them with a terminal's request.
fn modes(held: &Termios) -> Vec<(Pty, u32)> {
    [
        (Pty::VINTR, SpecialCodeIndex::VINTR),
        (Pty::VQUIT, SpecialCodeIndex::VQUIT),
        (Pty::VERASE, SpecialCodeIndex::VERASE),
        (Pty::VKILL, SpecialCodeIndex::VKILL),
        (Pty::VEOF, SpecialCodeIndex::VEOF),
        (Pty::VEOL, SpecialCodeIndex::VEOL),
        (Pty::VEOL2, SpecialCodeIndex::VEOL2),
        (Pty::VSTART, SpecialCodeIndex::VSTART),
        (Pty::VSTOP, SpecialCodeIndex::VSTOP),
        (Pty::VSUSP, SpecialCodeIndex::VSUSP),
        (Pty::VREPRINT, SpecialCodeIndex::VREPRINT),
        (Pty::VWERASE, SpecialCodeIndex::VWERASE),
        (Pty::VLNEXT, SpecialCodeIndex::VLNEXT),
        (Pty::VDISCARD, SpecialCodeIndex::VDISCARD),
    ]
    .into_iter()
    .map(|(mode, index)| (mode, control(held.special_codes[index])))
    .collect()
}

/// Returns the control character `code` as SSH encodes it.
fn control(code: u8) -> u32 {
    if code == VDISABLE {
        SSH_VDISABLE
    } else {
        code.into()
    }
}

/// The local terminal in raw mode, restored to the modes it held when dropped.
struct Raw {
    held: Termios,
}

impl Raw {
    /// Puts standard input's terminal, which holds `held`, in raw mode.
    fn enter(held: Termios) -> Result<Raw> {
        let mut raw = held.clone();
        raw.make_raw();
        termios::tcsetattr(io::stdin(), OptionalActions::Drain, &raw).map_err(terminal)?;
        Ok(Raw { held })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // A terminal that fails to restore has gone, and holds no mode to restore.
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Drain, &self.held);
    }
}

/// Returns a stream of what `input` yields, read on a thread of its own and carried through a
/// socket pair. A blocking read is never cancelled: the thread waits on `input`, and the process
/// exits while `input` stays open. The stream ends with `input`.
fn threaded(mut input: impl io::Read + Send + 'static) -> io::Result<UnixStream> {
    let (mut writer, reader) = std::os::unix::net::UnixStream::pair()?;
    std::thread::spawn(move || io::copy(&mut input, &mut writer));
    reader.set_nonblocking(true)?;
    UnixStream::from_std(reader)
}

#[cfg(test)]
mod tests;
