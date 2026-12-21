//! [`Session`], an SSH connection to a host's sshd.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use russh::client::{self, Handle, Msg};
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, Disconnect, Pty, Sig};
use rustix::process::Signal;
use rustix::termios::{self, OptionalActions, SpecialCodeIndex, Termios, Winsize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, oneshot};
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

/// The number of signals and terminal sizes a session keeps until it sends them to the command.
/// A person sends signals and resizes a terminal far slower than a session sends them, so a full
/// queue holds the next until one is sent.
const CONTROLS: usize = 16;

/// The number of bytes of standard input a session reads at a time.
const INPUT: usize = 32 * 1024;

/// An SSH connection to a host's sshd, authenticated as one of the host's users.
///
/// [`Session::connect`] speaks SSH over any stream to the host's sshd, such as a session opened
/// through the kernels. It accepts only the host key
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
/// # ) -> ssh::Result<()> {
/// let name = |name: &str| name.parse().expect("a name");
/// let keys = ssh::ClientKeys::new(&locket, &name("dev-3"), &name("shell"));
/// let session = ssh::Session::connect(stream, &keys, "root").await?;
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

    /// Runs `argv` on the host, or the user's login shell if `argv` is empty, with this
    /// process's standard streams, and returns how it exited.
    ///
    /// Each word of `argv` is quoted, so the user's shell on the host runs `argv` as given. The
    /// end of standard input closes the command's input. The streams carry bytes unchanged.
    ///
    /// If `argv` is empty and standard input is a terminal, the login shell runs in a terminal on
    /// the host. The local terminal stays in raw mode until the session ends, on every exit path,
    /// and the host's terminal is resized to match it. The session forwards `COLORTERM`, and each
    /// SIGINT, SIGTERM, SIGHUP and SIGQUIT this process receives is sent to the command.
    ///
    /// # Errors
    ///
    /// [`Error::Quote`], [`Error::Session`], [`Error::Terminal`] and [`Error::Closed`].
    pub async fn attach(&self, argv: &[String]) -> Result<Exit> {
        let channel = self.channel().await?;
        if let Ok(colorterm) = std::env::var("COLORTERM") {
            (channel.set_env(false, "COLORTERM", colorterm).await).map_err(Error::Session)?;
        }
        let (controls, received) = mpsc::channel(CONTROLS);
        let mut tasks = JoinSet::new();
        let stdin = io::stdin();
        let raw = if argv.is_empty() && termios::isatty(&stdin) {
            let size = termios::tcgetwinsize(&stdin).map_err(terminal)?;
            let current = termios::tcgetattr(&stdin).map_err(terminal)?;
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
                    &modes(&current),
                )
                .await
                .map_err(Error::Session)?;
            let mut changes = signal(SignalKind::window_change()).map_err(terminal)?;
            let resized = controls.clone();
            tasks.spawn(async move {
                while changes.recv().await.is_some() {
                    // If the size cannot be read, the host's terminal size is left unchanged.
                    if let Ok(size) = termios::tcgetwinsize(io::stdin())
                        && resized.send(Control::Resize(size)).await.is_err()
                    {
                        break;
                    }
                }
            });
            Some(Raw::enter(current)?)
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
                    if forwarded.send(Control::Signal(sig.clone())).await.is_err() {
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
/// The end of `stdin` sends end of input to the command. If sending the input fails, because the
/// command exited before reading all of it, the input is closed as if it had ended.
///
/// # Errors
///
/// [`Error::Terminal`] if reading `stdin` or writing `stdout` or `stderr` fails, and the errors
/// of [`Session::attach`] otherwise.
async fn relay(
    channel: Channel<Msg>,
    mut stdin: impl AsyncRead + Unpin,
    mut stdout: impl AsyncWrite + Unpin,
    mut stderr: impl AsyncWrite + Unpin,
    mut controls: mpsc::Receiver<Control>,
) -> Result<Exit> {
    let (mut read, write) = channel.split();
    let mut writer = write.make_writer();
    let sent = async {
        let mut chunk = vec![0; INPUT];
        loop {
            let length = stdin.read(&mut chunk).await.map_err(Error::Terminal)?;
            if length == 0 {
                break;
            }
            // A command that no longer reads its input ends the sending, as the input's end does.
            if writer.write_all(&chunk[..length]).await.is_err() {
                return Ok(());
            }
        }
        // A command that exited before the input ended takes no end of input.
        drop(writer.shutdown().await);
        Ok::<(), Error>(())
    };
    tokio::pin!(sent);
    let (mut sending, mut controlling) = (true, true);
    let mut exit = None;
    loop {
        tokio::select! {
            biased;
            ended = &mut sent, if sending => {
                sending = false;
                ended?;
            }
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

/// Returns the control characters of `current`, the local terminal's modes, encoded as SSH terminal
/// modes, in the form OpenSSH sends them with a terminal request.
fn modes(current: &Termios) -> Vec<(Pty, u32)> {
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
    .map(|(mode, index)| (mode, control(current.special_codes[index])))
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
    previous: Termios,
}

impl Raw {
    /// Puts the terminal on standard input, whose current modes are `previous`, in raw mode.
    fn enter(previous: Termios) -> Result<Raw> {
        let mut raw = previous.clone();
        raw.make_raw();
        termios::tcsetattr(io::stdin(), OptionalActions::Drain, &raw).map_err(terminal)?;
        Ok(Raw { previous })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // If restoring fails, the terminal is gone and has no modes to restore.
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Drain, &self.previous);
    }
}

/// Returns a stream of the bytes read from `input`, which is read on a separate thread and copied
/// through a socket pair. A blocking read is never cancelled: the thread waits on `input`, and the
/// process can exit while `input` is still open. The stream ends when `input` ends, and with
/// `input`'s error if reading it fails.
fn threaded(mut input: impl io::Read + Send + 'static) -> io::Result<Threaded> {
    let (mut writer, reader) = std::os::unix::net::UnixStream::pair()?;
    let (copied, ended) = oneshot::channel();
    std::thread::spawn(move || {
        let read = io::copy(&mut input, &mut writer);
        drop(writer);
        drop(copied.send(read));
    });
    reader.set_nonblocking(true)?;
    Ok(Threaded {
        reader: UnixStream::from_std(reader)?,
        ended,
    })
}

/// The bytes a thread copies from its input through a socket pair, and how the copying ended,
/// which the thread sends once it closes its end of the pair.
struct Threaded {
    reader: UnixStream,
    ended: oneshot::Receiver<io::Result<u64>>,
}

impl AsyncRead for Threaded {
    /// Reads the bytes copied, and at their end, the error the copying ended with, if it did.
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let filled = buf.filled().len();
        ready!(Pin::new(&mut self.reader).poll_read(cx, buf))?;
        if buf.filled().len() > filled || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        match ready!(Pin::new(&mut self.ended).poll(cx)) {
            Ok(Err(error)) => Poll::Ready(Err(error)),
            // A thread ends without sending how the copying ended only if it panics.
            Ok(Ok(_)) | Err(_) => Poll::Ready(Ok(())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use identity::{Locket, Name, Purpose, Root, Seed};
    use russh::server::{self, Auth, ChannelOpenHandle, VerifiedPublicKey};
    use russh::{ChannelId, Sig};
    use ssh_key::PrivateKey;
    use ssh_key::private::{EcdsaKeypair, EcdsaPrivateKey};
    use ssh_key::public::EcdsaPublicKey;
    use tokio::io::DuplexStream;

    use super::*;

    /// The host whose sshd a test reaches.
    const HOST: Name = Name::from_static("dev-3");

    /// The component that runs the host's sshd.
    const SHELL: Name = Name::from_static("shell");

    /// The one user the stand-in sshd admits.
    const ROOT: &str = "root";

    /// Returns the locket whose operator a test is.
    fn locket() -> Seed<Locket> {
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("64 hex characters");
        root.child(&Name::from_static("dev"))
    }

    /// Returns the host key that [`SHELL`] on `host` derives, as the host's sshd reads it.
    fn host_key(locket: &Seed<Locket>, host: &Name) -> PrivateKey {
        let scalar = locket
            .child(host)
            .component(&SHELL)
            .derive(Purpose::SshHost);
        let key = p256::ecdsa::SigningKey::from_slice(scalar.as_slice()).expect("a scalar");
        let point = key.verifying_key().to_sec1_point(false);
        let Ok(EcdsaPublicKey::NistP256(public)) =
            EcdsaPublicKey::from_sec1_bytes(point.as_bytes())
        else {
            panic!("a P-256 key is a NIST P-256 point");
        };
        let private = EcdsaPrivateKey::from(<[u8; 32]>::from(key.to_bytes()));
        PrivateKey::from(EcdsaKeypair::NistP256 { public, private })
    }

    /// A stand-in for the host's `sshd -i`: it presents its host key, admits [`ROOT`] by the
    /// operator's key alone, and ends each command with `exit`.
    struct Sshd {
        operator: PublicKey,
        exit: Exit,
    }

    impl server::Handler for Sshd {
        type Error = russh::Error;

        async fn auth_publickey(
            &mut self,
            user: &str,
            key: VerifiedPublicKey<'_>,
        ) -> Result<Auth, russh::Error> {
            let admitted = user == ROOT && key.public_key.key_data() == self.operator.key_data();
            Ok(if admitted {
                Auth::Accept
            } else {
                Auth::reject()
            })
        }

        async fn channel_open_session(
            &mut self,
            _: Channel<server::Msg>,
            reply: ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), russh::Error> {
            reply.accept().await;
            Ok(())
        }

        async fn exec_request(
            &mut self,
            channel: ChannelId,
            _: &[u8],
            session: &mut server::Session,
        ) -> Result<(), russh::Error> {
            session.channel_success(channel)?;
            match self.exit.clone() {
                Exit::Status(status) => session.exit_status_request(channel, status)?,
                Exit::Signal(sig) => session.exit_signal_request(channel, sig, false, "", "")?,
            }
            session.eof(channel)?;
            session.close(channel)
        }
    }

    /// Returns a stream to a stand-in sshd that presents `host_key`, admits the operator of
    /// `keys`, and ends each command with `exit`.
    fn sshd(host_key: PrivateKey, keys: &ClientKeys, exit: Exit) -> DuplexStream {
        let (client, served) = tokio::io::duplex(1 << 16);
        let config = server::Config {
            keys: vec![host_key],
            auth_rejection_time: Duration::ZERO,
            ..server::Config::default()
        };
        let sshd = Sshd {
            operator: keys.operator_key().public_key().clone(),
            exit,
        };
        tokio::spawn(async move {
            if let Ok(running) = server::run_stream(Arc::new(config), served, sshd).await {
                // The session ends when the client disconnects, refused or done.
                drop(running.await);
            }
        });
        client
    }

    /// Returns how `argv` exits in a session with a stand-in sshd that ends it with `exit`.
    async fn run(argv: &[&str], exit: Exit) -> Result<Exit> {
        let locket = locket();
        let keys = ClientKeys::new(&locket, &HOST, &SHELL);
        let stream = sshd(host_key(&locket, &HOST), &keys, exit);
        let session = Session::connect(stream, &keys, ROOT).await?;
        let argv: Vec<String> = argv.iter().map(|word| (*word).to_owned()).collect();
        let channel = session.channel().await?;
        start(&channel, &argv).await?;
        let (_, controls) = mpsc::channel(CONTROLS);
        let (input, output, error) = (tokio::io::empty(), tokio::io::sink(), tokio::io::sink());
        relay(channel, input, output, error, controls).await
    }

    #[tokio::test]
    async fn a_host_key_other_than_the_derived_one_is_refused() {
        let locket = locket();
        let keys = ClientKeys::new(&locket, &HOST, &SHELL);
        let another = host_key(&locket, &Name::from_static("dev-4"));
        let stream = sshd(another, &keys, Exit::Status(0));
        let connected = Session::connect(stream, &keys, ROOT).await;
        assert_matches!(connected, Err(Error::HostKey));
    }

    #[tokio::test]
    async fn a_user_the_host_does_not_admit_is_refused_by_name() {
        let locket = locket();
        let keys = ClientKeys::new(&locket, &HOST, &SHELL);
        let stream = sshd(host_key(&locket, &HOST), &keys, Exit::Status(0));
        let connected = Session::connect(stream, &keys, "nobody").await;
        assert_matches!(connected, Err(Error::Refused { user }) if user == "nobody");
    }

    #[tokio::test]
    async fn a_commands_exit_status_is_its_exit_code() {
        let exit = run(&["false"], Exit::Status(3)).await;
        assert_matches!(exit.map(|exit| exit.code()), Ok(3));
    }

    #[tokio::test]
    async fn a_command_ended_by_a_signal_exits_128_plus_its_number() {
        let exit = run(&["sleep", "60"], Exit::Signal(Sig::TERM)).await;
        assert_matches!(exit.map(|exit| exit.code()), Ok(143));
    }
}
