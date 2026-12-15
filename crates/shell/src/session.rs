//! [`Session`], an SSH connection to a host's sshd.

use std::io;
use std::sync::Arc;
use std::time::Duration;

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

use crate::error::{Error, Result};
use crate::keys::ClientKeys;

/// The interval between keepalives while the host sends nothing, OpenSSH's
/// `ServerAliveInterval`. Keepalives are the only way a session with a guest that was reset ends.
const ALIVE: Duration = Duration::from_secs(15);

/// The number of unanswered keepalives after which a session ends, OpenSSH's
/// `ServerAliveCountMax`.
const ALIVE_MAX: usize = 3;

/// The extended data type of standard error (RFC 4254, section 5.2).
const STDERR: u32 = 1;

/// The value of a disabled control character in this platform's `termios`, `_POSIX_VDISABLE`.
const VDISABLE: u8 = if cfg!(target_os = "macos") { 0xff } else { 0 };

/// The value of a disabled control character in SSH's terminal modes (RFC 4254, section 8).
const SSH_VDISABLE: u32 = 255;

/// An SSH connection to a host's sshd, authenticated as one of the host's users.
///
/// [`Session::connect`] speaks SSH over any stream to the host's sshd, such as a session opened
/// through the kernels or a guest's channel from its hypervisor. It accepts only the host key
/// derived from the host's seed, and authenticates with the user key derived from the seed, which
/// the host's sshd authorizes for each user. It therefore reads no `known_hosts`, agent or key
/// file.
///
/// # Examples
///
/// ```no_run
/// use identity::{Locket, Seed};
///
/// # async fn run(
/// #     stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
/// #     locket: Seed<Locket>,
/// # ) -> shell::Result<()> {
/// let keys = shell::ClientKeys::new(&locket, &"dev-3".parse().expect("a name"));
/// let session = shell::Session::connect(stream, &keys, "root").await?;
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
    /// [`Error::HostKey`], [`Error::Session`] and [`Error::Refused`].
    pub async fn connect<S>(stream: S, keys: &ClientKeys, user: &str) -> Result<Session>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let host = HostKey(keys.host_key().clone());
        let mut handle = client::connect_stream(Arc::new(config()), stream, host)
            .await
            .map_err(|source| match source {
                russh::Error::UnknownKey => Error::HostKey,
                source => Error::Session(source),
            })?;
        let key = PrivateKeyWithHashAlg::new(Arc::new(keys.operator_key().clone()), None);
        let authenticated = handle
            .authenticate_publickey(user, key)
            .await
            .map_err(Error::Session)?;
        if !authenticated.success() {
            return Err(Error::Refused {
                user: user.to_owned(),
            });
        }
        Ok(Session { handle })
    }

    /// Runs `argv` on the host, or the user's login shell if `argv` is empty, with `stdin`,
    /// `stdout` and `stderr` as its standard streams, and returns how it exited.
    ///
    /// Each word of `argv` is quoted, so the user's shell on the host runs `argv` as given. The
    /// end of `stdin` closes the command's input. The streams carry bytes unchanged.
    ///
    /// # Errors
    ///
    /// [`Error::Quote`], [`Error::Session`], [`Error::Terminal`] and [`Error::Closed`].
    pub async fn exec(
        &self,
        argv: &[String],
        stdin: impl AsyncRead + Unpin,
        stdout: impl AsyncWrite + Unpin,
        stderr: impl AsyncWrite + Unpin,
    ) -> Result<Exit> {
        let channel = self.channel().await?;
        start(&channel, argv).await?;
        // No control is sent, so the sender is dropped.
        let (_, controls) = mpsc::unbounded_channel();
        relay(channel, stdin, stdout, stderr, controls).await
    }

    /// Runs `argv` like [`Session::exec`] with this process's standard streams, and returns how
    /// it exited.
    ///
    /// If `argv` is empty and standard input is a terminal, the login shell runs in a terminal on
    /// the host. The local terminal stays in raw mode until the session ends, on every exit path,
    /// and the host's terminal is resized to match it. The session forwards `COLORTERM`, and each
    /// SIGINT, SIGTERM, SIGHUP and SIGQUIT this process receives is sent to the command.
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
            // If `TERM` is unset, it is sent empty, as OpenSSH does.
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
                    // If the size cannot be read, the host's terminal size is left unchanged.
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
    /// The command exited with this status.
    Status(u32),
    /// The command was terminated by this signal.
    Signal(Sig),
}

impl Exit {
    /// Returns the exit code a shell reports for the command: its status, or 128 plus the
    /// signal's number on this platform. Returns 255, the code OpenSSH's `ssh` exits with when
    /// there is no status, for a status that does not fit in a byte or a signal that has no
    /// number on this platform.
    pub fn code(&self) -> u8 {
        match self {
            Exit::Status(status) => u8::try_from(*status).unwrap_or(u8::MAX),
            Exit::Signal(sig) => number(sig)
                .and_then(|number| u8::try_from(128 + number.as_raw()).ok())
                .unwrap_or(u8::MAX),
        }
    }
}

/// Returns this platform's signal for `sig`, a signal named as in RFC 4254.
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

/// Returns the configuration of a session: the keepalive settings, with russh's default
/// algorithms.
fn config() -> client::Config {
    client::Config {
        keepalive_interval: Some(ALIVE),
        keepalive_max: ALIVE_MAX,
        ..client::Config::default()
    }
}

/// The client's handler, which accepts only the host key it contains.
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

/// A message a session sends to its command, other than input.
#[derive(Debug)]
enum Control {
    /// A signal for the command.
    Signal(Sig),
    /// The terminal's new size.
    Resize(Winsize),
}

/// Requests that the host run `argv` on `channel`, or the login shell if `argv` is empty, with
/// each word quoted for the user's shell.
async fn start(channel: &Channel<Msg>, argv: &[String]) -> Result<()> {
    let started = if argv.is_empty() {
        channel.request_shell(true).await
    } else {
        let command = shlex::try_join(argv.iter().map(String::as_str))?;
        channel.exec(true, command).await
    };
    started.map_err(Error::Session)
}

/// Copies `stdin` and each of `controls` to the command on `channel`, and the command's output to
/// `stdout` and `stderr`, until the host closes the channel. Returns how the command exited.
///
/// The end of `stdin` sends end of input to the command. If reading or sending the input fails,
/// for example because the command exited before reading all of it, the input is closed as if it
/// had ended.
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
            biased;
            // A failed input closes the input, as its end does.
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
                Some(ChannelMsg::Failure) => return Err(Error::Closed),
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            },
        }
    }
    exit.ok_or(Error::Closed)
}

/// Writes `data` to `output` and flushes it, so a terminal displays it immediately.
async fn write_all(output: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> Result<()> {
    output.write_all(data).await.map_err(Error::Terminal)?;
    output.flush().await.map_err(Error::Terminal)
}

/// Returns `error`, an error of the local terminal, as [`Error::Terminal`].
fn terminal(error: impl Into<io::Error>) -> Error {
    Error::Terminal(error.into())
}

/// Returns the control characters of `held`, the local terminal's modes, encoded as SSH terminal
/// modes, in the form OpenSSH sends them with a terminal request.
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

/// The local terminal in raw mode. Dropping it restores the terminal's previous modes.
struct Raw {
    held: Termios,
}

impl Raw {
    /// Puts the terminal on standard input, whose current modes are `held`, in raw mode.
    fn enter(held: Termios) -> Result<Raw> {
        let mut raw = held.clone();
        raw.make_raw();
        termios::tcsetattr(io::stdin(), OptionalActions::Drain, &raw).map_err(terminal)?;
        Ok(Raw { held })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // If restoring fails, the terminal is gone and has no modes to restore.
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Drain, &self.held);
    }
}

/// Returns a stream of the bytes read from `input`, which is read on a separate thread and copied
/// through a socket pair. A blocking read is never cancelled: the thread waits on `input`, and the
/// process can exit while `input` is still open. The stream ends when `input` ends.
fn threaded(mut input: impl io::Read + Send + 'static) -> io::Result<UnixStream> {
    let (mut writer, reader) = std::os::unix::net::UnixStream::pair()?;
    std::thread::spawn(move || io::copy(&mut input, &mut writer));
    reader.set_nonblocking(true)?;
    UnixStream::from_std(reader)
}
