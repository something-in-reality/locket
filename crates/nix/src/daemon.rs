//! [`Daemon`]: a client of nix's daemon, speaking its worker protocol over the daemon's socket.
//!
//! Each operation writes its request and reads the frames the daemon sends while it works, which
//! follow onto `tracing` as nix's structured log does, until the daemon reports the operation
//! done or refused. A stream the daemon reads goes framed beside that reading.

use std::fmt;
use std::io;
use std::path::Path;
use std::process::Stdio;

use sha2::{Digest as _, Sha256};
use strum::{FromRepr, IntoStaticStr};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufStream};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

use crate::error::{Error, Result};
use crate::log::{ActivityType, Event, Field, Log, ResultType};
use crate::nar_hash::NarHash;
use crate::path_info::PathInfo;
use crate::store_path::StorePath;
use crate::wire::{self, Request};

/// The daemon's socket.
const SOCKET: &str = "/nix/var/nix/daemon-socket/socket";

/// The number a client opens with.
const CLIENT_MAGIC: u64 = 0x6e69_7863;

/// The number the daemon answers with.
const DAEMON_MAGIC: u64 = 0x6478_696f;

/// The protocol this client speaks, 1.38: the major version above the low byte, the minor in it.
const PROTOCOL: u64 = 0x126;

/// A message the daemon logs.
const STDERR_NEXT: u64 = 0x6f6c_6d67;

/// The end of an operation's frames: the operation succeeded.
const STDERR_LAST: u64 = 0x616c_7473;

/// The end of an operation's frames: the operation failed, and why.
const STDERR_ERROR: u64 = 0x6378_7470;

/// An activity began.
const STDERR_START_ACTIVITY: u64 = 0x5354_5254;

/// An activity ended.
const STDERR_STOP_ACTIVITY: u64 = 0x5354_4f50;

/// An activity reported a result.
const STDERR_RESULT: u64 = 0x5253_4c54;

/// nix's `lvlError`, the verbosity of a message the daemon logs that nix renders as an error.
const ERROR: u8 = 0;

/// nix's `lvlInfo`, the verbosity of any other message the daemon logs.
const INFO: u8 = 3;

/// The prefix nix renders an error's message with.
const ERROR_PREFIX: &str = "error:";

/// The handshake's answer of a daemon that trusts this client.
const TRUSTED: u64 = 1;

/// The verbosity at which the daemon forwards a build's output: nix's `lvlError`, which a client
/// with `verbose-build` on sends.
const VERBOSE_BUILD: u64 = 0;

/// The content addressing of a tree: its NAR, hashed with SHA-256.
const RECURSIVE_SHA256: &str = "fixed:r:sha256";

/// The operations this client asks the daemon for, by their numbers in the protocol.
#[derive(Debug, Clone, Copy)]
#[repr(u64)]
enum Op {
    AddToStore = 7,
    AddTempRoot = 11,
    SetOptions = 19,
    AddIndirectRoot = 12,
    QueryPathInfo = 26,
    NarFromPath = 38,
    AddToStoreNar = 39,
    BuildPathsWithResults = 46,
}

/// How a build ended, by the number the protocol writes and the name nix gives each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRepr, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[repr(u64)]
enum Status {
    Built = 0,
    Substituted = 1,
    AlreadyValid = 2,
    PermanentFailure = 3,
    InputRejected = 4,
    OutputRejected = 5,
    TransientFailure = 6,
    CachedFailure = 7,
    TimedOut = 8,
    MiscFailure = 9,
    DependencyFailed = 10,
    LogLimitExceeded = 11,
    NotDeterministic = 12,
    ResolvesToAlreadyValid = 13,
    NoSubstituters = 14,
}

impl Status {
    /// Returns whether the build left its outputs valid.
    fn succeeded(self) -> bool {
        matches!(
            self,
            Status::Built
                | Status::Substituted
                | Status::AlreadyValid
                | Status::ResolvesToAlreadyValid
        )
    }
}

/// A connection the daemon's protocol runs over: its socket, or a process's standard streams.
trait Connection: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Connection for T {}

/// A connection, buffered both ways.
type Stream = BufStream<Box<dyn Connection>>;

/// Runs `$body` as one operation over the connection `$daemon` holds, bound to `$stream`. An
/// operation that succeeds, that the daemon refuses, whose build fails, or whose NAR fails to read
/// returns the connection; any other end, dropping the operation among them, closes it, and an operation on
/// a closed connection fails with [`Error::Daemon`].
macro_rules! operation {
    ($daemon:expr, |$stream:ident| $body:expr) => {{
        let mut $stream = $daemon
            .stream
            .take()
            .ok_or_else(|| Error::Daemon(io::ErrorKind::NotConnected.into()))?;
        let result: Result<_> = async { $body }.await;
        if matches!(
            result,
            Ok(_) | Err(Error::Refused { .. } | Error::Build { .. } | Error::Source(_))
        ) {
            $daemon.stream = Some($stream);
        }
        result
    }};
}

/// A connection to nix's daemon, which holds the store, after the worker protocol's handshake.
///
/// [`Daemon::connect`] dials the daemon's socket and [`Daemon::spawn`] starts a daemon over a
/// store of its own, each through the protocol's handshake. Each operation holds the connection
/// while it runs. An operation the daemon completes or refuses, whose build fails, or whose NAR
/// fails to read, leaves the connection ready for the next; any other failure, or dropping the operation, closes it, and
/// every later operation fails with [`Error::Daemon`].
///
/// # Examples
///
/// Copy one path from one store to another:
///
/// ```no_run
/// use nix::{Daemon, StorePath};
///
/// # async fn copy(path: StorePath, mut to: Daemon) -> nix::Result<()> {
/// let mut from = Daemon::connect().await?;
/// let info = from.query_path_info(&path).await?.expect("a valid path");
/// let (nar, sink) = tokio::io::simplex(64 * 1024);
/// let (sent, added) = tokio::join!(from.nar_from_path(&info, sink), to.add_to_store_nar(&info, nar));
/// sent?;
/// added?;
/// # Ok(())
/// # }
/// ```
pub struct Daemon {
    stream: Option<Stream>,
    trusted: bool,
    _process: Option<Child>,
}

impl Daemon {
    /// Connects to the daemon at its socket, `/nix/var/nix/daemon-socket/socket`, and performs the
    /// handshake.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] when the socket refuses the connection, and whatever
    /// `Daemon::handshake` refuses.
    pub async fn connect() -> Result<Daemon> {
        let stream = UnixStream::connect(SOCKET).await.map_err(Error::Daemon)?;
        Daemon::handshake(stream).await
    }

    /// Spawns `nix daemon --stdio` over the store at `store` and performs the handshake over its
    /// standard streams, as nix's `ssh-ng` store reaches a daemon. The connection holds the
    /// daemon's process, which is killed when the connection drops. Public for the tests of the
    /// crates that hold nix's values, each of which runs a store of its own.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] when `nix` fails to start, and whatever `Daemon::handshake` refuses.
    pub async fn spawn(store: impl AsRef<Path>) -> Result<Daemon> {
        #[expect(
            clippy::disallowed_methods,
            reason = "this crate is where every program of nix's is spawned"
        )]
        let mut process = Command::new("nix")
            .args(["--extra-experimental-features", "nix-command"])
            .args(["daemon", "--stdio", "--store"])
            .arg(store.as_ref())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(Error::Daemon)?;
        let stdout = process.stdout.take().expect("standard output is piped");
        let stdin = process.stdin.take().expect("standard input is piped");
        let daemon = Daemon::handshake(tokio::io::join(stdout, stdin)).await?;
        Ok(Daemon {
            _process: Some(process),
            ..daemon
        })
    }

    /// Performs the handshake with a daemon over `stream`: both sides' greetings and versions, the
    /// daemon's version of nix and whether it trusts this client, and the frames it sends before
    /// its first operation.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] when the stream fails to transfer, and [`Error::Protocol`] when the
    /// daemon answers outside the worker protocol or speaks a protocol older than 1.38.
    pub(crate) async fn handshake(
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    ) -> Result<Daemon> {
        let connection: Box<dyn Connection> = Box::new(stream);
        let mut stream = BufStream::new(connection);
        Request::default()
            .number(CLIENT_MAGIC)
            .number(PROTOCOL)
            .write(&mut stream)
            .await?;
        let magic = wire::number(&mut stream).await?;
        if magic != DAEMON_MAGIC {
            return Err(Error::Protocol {
                expected: "the worker protocol's greeting",
                found: format!("{magic:#x}"),
            });
        }
        let protocol = wire::number(&mut stream).await?;
        if protocol >> 8 != PROTOCOL >> 8 || protocol < PROTOCOL {
            return Err(Error::Protocol {
                expected: "the worker protocol 1.38 or newer",
                found: format!("{}.{}", protocol >> 8, protocol & 0xff),
            });
        }
        // The client's protocol features, an empty list, then the daemon's.
        Request::default()
            .strings::<[&str; 0]>([])
            .write(&mut stream)
            .await?;
        wire::strings(&mut stream).await?;
        // The obsolete CPU affinity and space reservation, both unset.
        Request::default()
            .number(0)
            .number(0)
            .write(&mut stream)
            .await?;
        // The daemon's version of nix, then whether it trusts this client.
        wire::string(&mut stream).await?;
        let trusted = wire::number(&mut stream).await? == TRUSTED;
        stderr(&mut stream).await?;
        Ok(Daemon {
            stream: Some(stream),
            trusted,
            _process: None,
        })
    }

    /// Returns what the store records of `store_path`, or `None` when the store lacks it.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`], [`Error::Protocol`] and [`Error::Refused`] when the daemon fails to
    /// answer.
    pub async fn query_path_info(&mut self, store_path: &StorePath) -> Result<Option<PathInfo>> {
        operation!(self, |stream| {
            Request::new(Op::QueryPathInfo as u64)
                .bytes(store_path.to_string())
                .write(&mut stream)
                .await?;
            stderr(&mut stream).await?;
            match wire::number(&mut stream).await? {
                0 => Ok(None),
                1 => Ok(Some(path_info(&mut stream, store_path.clone()).await?)),
                found => Err(Error::Protocol {
                    expected: "whether the path is valid",
                    found: found.to_string(),
                }),
            }
        })
    }

    /// Writes the NAR of the path `path_info` describes into `sink`, held to its size and hash,
    /// and shuts `sink` down.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`], [`Error::Protocol`] and [`Error::Refused`] when the daemon fails to
    /// answer, [`Error::Sink`] when `sink` fails, and [`Error::NarHash`] when the NAR hashes to
    /// other than the store records.
    pub async fn nar_from_path(
        &mut self,
        path_info: &PathInfo,
        mut sink: impl AsyncWrite + Unpin,
    ) -> Result<()> {
        let found: Result<()> = operation!(self, |stream| {
            Request::new(Op::NarFromPath as u64)
                .bytes(path_info.store_path.to_string())
                .write(&mut stream)
                .await?;
            stderr(&mut stream).await?;
            let mut nar = (&mut stream).take(path_info.nar_size);
            let mut hasher = Sha256::new();
            let mut buffer = vec![0; wire::FRAME];
            loop {
                let len = nar.read(&mut buffer).await.map_err(Error::Daemon)?;
                if len == 0 {
                    break;
                }
                hasher.update(&buffer[..len]);
                sink.write_all(&buffer[..len]).await.map_err(Error::Sink)?;
            }
            if nar.limit() != 0 {
                return Err(Error::Daemon(io::ErrorKind::UnexpectedEof.into()));
            }
            // A NAR that fails its hash may outrun its recorded size, so the mismatch closes the
            // connection with the bytes left unread.
            let found = NarHash::from(<[u8; 32]>::from(hasher.finalize()));
            if found != path_info.nar_hash {
                return Err(Error::NarHash {
                    store_path: path_info.store_path.clone(),
                    expected: path_info.nar_hash,
                    found,
                });
            }
            Ok(())
        });
        sink.shutdown().await.map_err(Error::Sink)?;
        found
    }

    /// Adds the path `path_info` describes to the store from `nar`, its NAR, which the daemon
    /// holds to the size and hash `path_info` records. A path the store holds already stays as
    /// it is.
    ///
    /// The path carries no signature, so the daemon adds it only for a client it trusts, as it
    /// trusts the root user; a connection the daemon withholds trust from refuses before it reads
    /// `nar`.
    ///
    /// # Errors
    ///
    /// [`Error::Trust`] when the daemon withholds its trust from this client, [`Error::Source`]
    /// when `nar` fails to read, which leaves the path out of the store, [`Error::Refused`] when the daemon refuses the path, including a
    /// NAR other than the one `path_info` describes, and [`Error::Daemon`] and
    /// [`Error::Protocol`] when the daemon fails to answer.
    pub async fn add_to_store_nar(
        &mut self,
        path_info: &PathInfo,
        nar: impl AsyncRead + Unpin,
    ) -> Result<()> {
        if !self.trusted {
            return Err(Error::Trust {
                store_path: path_info.store_path.clone(),
            });
        }
        let request = Request::new(Op::AddToStoreNar as u64)
            .bytes(path_info.store_path.to_string()) // path
            .bytes("") // deriver
            .bytes(hex::encode(path_info.nar_hash.as_bytes())) // narHash
            .strings(path_info.references.iter().map(ToString::to_string)) // references
            .number(0) // registrationTime, which the daemon stamps
            .number(path_info.nar_size) // narSize
            .number(0) // ultimate
            .strings::<[&str; 0]>([]) // sigs
            .bytes("") // ca
            .number(0) // repair
            .number(1); // dontCheckSigs
        operation!(self, |stream| framed(&mut stream, request, nar).await)
    }

    /// Keeps `store_path`, held in the store or yet to be added, from the garbage collector while
    /// the connection lasts.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`], [`Error::Protocol`] and [`Error::Refused`] when the daemon fails to
    /// answer.
    pub async fn add_temp_root(&mut self, store_path: &StorePath) -> Result<()> {
        let request = Request::new(Op::AddTempRoot as u64).bytes(store_path.to_string());
        operation!(self, |stream| acknowledged(&mut stream, request).await)
    }

    /// Sets the settings of this connection's operations, as a nix client does before its first:
    /// nix's defaults for the settings the protocol carries, `max-jobs` as `auto` sets it, and
    /// each of `overrides` by its name, as `--option <name> <value>`, or a flag such as
    /// `--builders`, passes one.
    ///
    /// # Errors
    ///
    /// [`Error::Restricted`] when `overrides` names a setting and the daemon withholds its trust
    /// from this client, and [`Error::Daemon`], [`Error::Protocol`] and [`Error::Refused`] when
    /// the daemon fails to answer.
    pub async fn set_options<'a>(
        &mut self,
        overrides: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<()> {
        let overrides: Vec<(&str, &str)> = overrides.into_iter().collect();
        if let Some((setting, _)) = overrides.first()
            && !self.trusted
        {
            return Err(Error::Restricted {
                setting: (*setting).to_owned(),
            });
        }
        let jobs = std::thread::available_parallelism().map_or(1, |jobs| jobs.get() as u64);
        let request = Request::new(Op::SetOptions as u64)
            .number(0) // keepFailed
            .number(0) // keepGoing
            .number(0) // tryFallback
            .number(u64::from(INFO)) // verbosity
            .number(jobs) // maxBuildJobs
            .number(0) // maxSilentTime
            .number(1) // useBuildHook, which the daemon ignores
            .number(VERBOSE_BUILD) // verboseBuild
            .number(0) // logType, which the daemon ignores
            .number(0) // printBuildTrace, which the daemon ignores
            .number(0) // buildCores: every core
            .number(1) // useSubstitutes
            .number(overrides.len() as u64);
        let request = overrides.iter().fold(request, |request, (name, value)| {
            request.bytes(name).bytes(value)
        });
        operation!(self, |stream| {
            request.write(&mut stream).await?;
            stderr(&mut stream).await?;
            Ok(())
        })
    }

    /// Adds `nar` to the store as the path `name`, addressed by the SHA-256 hash of the NAR, and
    /// returns what the store records of it.
    pub(crate) async fn add_to_store(&mut self, name: &str, nar: &[u8]) -> Result<PathInfo> {
        let request = Request::new(Op::AddToStore as u64)
            .bytes(name) // name
            .bytes(RECURSIVE_SHA256) // camStr
            .strings::<[&str; 0]>([]) // refs
            .number(0); // repair
        operation!(self, |stream| {
            framed(&mut stream, request, nar).await?;
            let store_path = wire::store_path(&mut stream).await?;
            path_info(&mut stream, store_path).await
        })
    }

    /// Builds the output `output` of the derivation `drv_path`.
    ///
    /// A build nix reports failed is [`Error::Build`]: each derivation that failed with its
    /// status and nix's reason, the errors the daemon logged, among them each failed dependency's,
    /// and the last lines of the build's log that name an error or a signal.
    pub(crate) async fn build_paths_with_results(
        &mut self,
        drv_path: &StorePath,
        output: &str,
    ) -> Result<()> {
        // The output as the protocol names one, `<drv>!<output>`, built in the normal mode.
        let request = Request::new(Op::BuildPathsWithResults as u64)
            .strings([format!("{drv_path}!{output}")])
            .number(0);
        operation!(self, |stream| {
            request.write(&mut stream).await?;
            let log = stderr(&mut stream).await?;
            let results = wire::number(&mut stream).await?;
            let mut failures = Vec::new();
            for _ in 0..results {
                let built = wire::string(&mut stream).await?;
                let status = wire::number(&mut stream).await?;
                let status = Status::from_repr(status).ok_or_else(|| Error::Protocol {
                    expected: "a build's status",
                    found: status.to_string(),
                })?;
                let message = wire::string(&mut stream).await?;
                // The times built, whether the output was nondeterministic, and the start and stop
                // times.
                for _ in 0..4 {
                    wire::number(&mut stream).await?;
                }
                // The user and system CPU time, each when measured.
                for _ in 0..2 {
                    if wire::number(&mut stream).await? == 1 {
                        wire::number(&mut stream).await?;
                    }
                }
                // Each built output's realisation, by output.
                let outputs = wire::number(&mut stream).await?;
                for _ in 0..2 * outputs {
                    wire::bytes(&mut stream).await?;
                }
                if !status.succeeded() {
                    let status: &'static str = status.into();
                    failures.push(format!("{built}: {status}: {message}"));
                }
            }
            if failures.is_empty() {
                Ok(())
            } else {
                failures.push(log.message());
                Err(Error::Build {
                    message: failures.join("\n").trim_end().to_owned(),
                })
            }
        })
    }

    /// Registers the link at `link`, an absolute path, as a garbage collector root while it points
    /// into the store.
    pub(crate) async fn add_indirect_root(&mut self, link: &Path) -> Result<()> {
        let request =
            Request::new(Op::AddIndirectRoot as u64).bytes(link.as_os_str().as_encoded_bytes());
        operation!(self, |stream| acknowledged(&mut stream, request).await)
    }
}

impl fmt::Debug for Daemon {
    /// Writes whether the daemon trusts this client.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Daemon")
            .field("trusted", &self.trusted)
            .finish_non_exhaustive()
    }
}

/// Writes `request`, reads the frames the daemon sends until it reports the operation done, and
/// reads its acknowledgement, a number that carries nothing else.
async fn acknowledged(stream: &mut Stream, request: Request) -> Result<()> {
    request.write(stream).await?;
    stderr(stream).await?;
    wire::number(stream).await?;
    Ok(())
}

/// Writes `request`, then sends `source` framed while reading the frames the daemon sends back,
/// until the stream has ended and the daemon reports the operation done or refused. A source
/// that fails ends the stream, which the daemon refuses as cut short, and the failure is
/// [`Error::Source`].
async fn framed(
    stream: &mut Stream,
    request: Request,
    source: impl AsyncRead + Unpin,
) -> Result<()> {
    request.write(stream).await?;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (sent, done) = tokio::join!(wire::frames(source, &mut writer), stderr(&mut reader));
    match (sent?, done) {
        (Ok(()), done) => done.map(drop),
        (Err(source), Ok(_) | Err(Error::Refused { .. })) => Err(Error::Source(source)),
        (Err(_), Err(error)) => Err(error),
    }
}

/// Reads what the store records of `store_path`, after the path itself.
async fn path_info(
    reader: &mut (impl AsyncRead + Unpin),
    store_path: StorePath,
) -> Result<PathInfo> {
    wire::bytes(reader).await?;
    let hash = wire::string(reader).await?;
    let nar_hash = hex::decode(&hash)
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .map(NarHash::from)
        .ok_or(Error::Protocol {
            expected: "a NAR hash in hexadecimal",
            found: hash,
        })?;
    let references = wire::strings(reader)
        .await?
        .iter()
        .map(|reference| reference.parse())
        .collect::<Result<_>>()?;
    wire::number(reader).await?;
    let nar_size = wire::number(reader).await?;
    wire::number(reader).await?;
    wire::strings(reader).await?;
    wire::bytes(reader).await?;
    Ok(PathInfo {
        store_path,
        nar_hash,
        nar_size,
        references,
    })
}

/// Reads the frames the daemon sends while it works onto the operation's log, until it reports
/// the operation done, and returns the log, or the refusal.
async fn stderr(reader: &mut (impl AsyncRead + Unpin)) -> Result<Log> {
    let mut log = Log::new();
    loop {
        match wire::number(reader).await? {
            STDERR_LAST => return Ok(log),
            STDERR_ERROR => return Err(refusal(reader).await?),
            STDERR_NEXT => {
                let msg = wire::string(reader).await?;
                let error = anstream::adapter::strip_str(&msg)
                    .to_string()
                    .starts_with(ERROR_PREFIX);
                log.event(Event::Msg {
                    level: if error { ERROR } else { INFO },
                    msg: msg.trim_end().to_owned(),
                });
            }
            STDERR_START_ACTIVITY => {
                let id = wire::number(reader).await?;
                let level = u8::try_from(wire::number(reader).await?).unwrap_or(u8::MAX);
                let kind = ActivityType::from(wire::number(reader).await?);
                let text = wire::string(reader).await?;
                fields(reader).await?;
                let parent = wire::number(reader).await?;
                log.event(Event::Start {
                    id,
                    parent,
                    level,
                    kind,
                    text,
                });
            }
            STDERR_STOP_ACTIVITY => {
                let id = wire::number(reader).await?;
                log.event(Event::Stop { id });
            }
            STDERR_RESULT => {
                let id = wire::number(reader).await?;
                let kind = ResultType::from(wire::number(reader).await?);
                let fields = fields(reader).await?;
                log.event(Event::Result { id, kind, fields });
            }
            found => {
                return Err(Error::Protocol {
                    expected: "a frame of the daemon's log",
                    found: format!("{found:#x}"),
                });
            }
        }
    }
}

/// Reads the fields of an activity or a result: each an integer or a string.
async fn fields(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<Field>> {
    let count = wire::number(reader).await?;
    let mut fields = Vec::new();
    for _ in 0..count {
        match wire::number(reader).await? {
            0 => fields.push(Field::Integer(wire::number(reader).await?)),
            1 => fields.push(Field::Text(wire::string(reader).await?)),
            found => {
                return Err(Error::Protocol {
                    expected: "a field's type, integer or string",
                    found: found.to_string(),
                });
            }
        }
    }
    Ok(fields)
}

/// Reads the error that ends a refused operation: its message and the trace beneath it, stripped
/// of their styling.
async fn refusal(reader: &mut (impl AsyncRead + Unpin)) -> Result<Error> {
    wire::string(reader).await?;
    wire::number(reader).await?;
    wire::string(reader).await?;
    let mut message = wire::string(reader).await?;
    wire::number(reader).await?;
    for _ in 0..wire::number(reader).await? {
        wire::number(reader).await?;
        message.push('\n');
        message.push_str(&wire::string(reader).await?);
    }
    Ok(Error::Refused {
        message: anstream::adapter::strip_str(&message).to_string(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use tokio::io::DuplexStream;

    use super::*;

    /// Returns a connection to a daemon whose answers are `answers` after its handshake, and the
    /// daemon's end, which holds the connection open.
    async fn daemon(answers: Request) -> (Daemon, DuplexStream) {
        let (client, mut server) = tokio::io::duplex(1 << 16);
        Request::default()
            .number(DAEMON_MAGIC)
            .number(PROTOCOL)
            .strings::<[&str; 0]>([])
            .bytes("2.34.0")
            .number(TRUSTED)
            .number(STDERR_LAST)
            .write(&mut server)
            .await
            .expect("the handshake's answers");
        answers.write(&mut server).await.expect("the answers");
        let daemon = Daemon::handshake(client).await.expect("the handshake");
        (daemon, server)
    }

    /// Returns whether `result` is the refusal of a closed connection.
    fn closed<T: fmt::Debug>(result: Result<T>) -> bool {
        matches!(result, Err(Error::Daemon(error)) if error.kind() == io::ErrorKind::NotConnected)
    }

    // An operation the daemon answers outside the protocol, and one dropped before it ends, each
    // close the connection, and every later operation fails as not connected.
    #[tokio::test]
    async fn broken_or_dropped_operation_closes_the_connection() {
        let store_path: StorePath = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello"
            .parse()
            .expect("a store path");

        let (mut broken, _server) = daemon(Request::default().number(0x1234)).await;
        let refusal = broken.query_path_info(&store_path).await;
        assert!(
            matches!(refusal, Err(Error::Protocol { .. })),
            "{refusal:?}"
        );
        assert!(closed(broken.query_path_info(&store_path).await));
        assert!(closed(broken.add_temp_root(&store_path).await));

        let (mut dropped, _server) = daemon(Request::default()).await;
        tokio::time::timeout(
            Duration::from_millis(10),
            dropped.query_path_info(&store_path),
        )
        .await
        .expect_err("an operation the daemon never answers");
        assert!(closed(dropped.query_path_info(&store_path).await));
    }

    // Settings reach the daemon as nix's own client sends them, the protocol's fields and then each
    // override by name, and the connection serves the next operation.
    #[tokio::test]
    async fn settings_carry_each_override_by_name() {
        use tokio::io::AsyncReadExt as _;

        let (mut daemon, mut server) = daemon(
            Request::default()
                .number(STDERR_LAST)
                .number(STDERR_LAST)
                .number(1),
        )
        .await;
        let builders = "ssh-ng://builder@127.0.0.1:31022 aarch64-linux";
        daemon
            .set_options([("builders", builders), ("builders-use-substitutes", "true")])
            .await
            .expect("the settings");
        let jobs = std::thread::available_parallelism().map_or(1, |jobs| jobs.get() as u64);
        let mut expected = Vec::new();
        Request::new(19)
            .number(0)
            .number(0)
            .number(0)
            .number(3)
            .number(jobs)
            .number(0)
            .number(1)
            .number(0)
            .number(0)
            .number(0)
            .number(0)
            .number(1)
            .number(2)
            .bytes("builders")
            .bytes(builders)
            .bytes("builders-use-substitutes")
            .bytes("true")
            .write(&mut expected)
            .await
            .expect("the expected request");
        // The client's handshake: its greeting, its protocol, its features and two obsolete numbers.
        let mut handshake = [0; 40];
        server
            .read_exact(&mut handshake)
            .await
            .expect("the handshake");
        let mut sent = vec![0; expected.len()];
        server.read_exact(&mut sent).await.expect("the request");
        assert_eq!(sent, expected);
        let store_path: StorePath = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello"
            .parse()
            .expect("a store path");
        daemon
            .add_temp_root(&store_path)
            .await
            .expect("the next operation");
    }

    // A NAR that fails its recorded hash closes the connection: the daemon's copy may be longer
    // than the recorded size, and its rest is never read.
    #[tokio::test]
    async fn nar_failing_its_hash_closes_the_connection() {
        let path_info = PathInfo {
            store_path: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello"
                .parse()
                .expect("a store path"),
            nar_hash: NarHash::from([0; 32]),
            nar_size: 4,
            references: BTreeSet::new(),
        };
        let (mut daemon, _server) = daemon(
            Request::default()
                .number(STDERR_LAST)
                .bytes("nar, and more"),
        )
        .await;
        let refusal = daemon.nar_from_path(&path_info, tokio::io::sink()).await;
        assert!(matches!(refusal, Err(Error::NarHash { .. })), "{refusal:?}");
        assert!(closed(daemon.query_path_info(&path_info.store_path).await));
    }
}
