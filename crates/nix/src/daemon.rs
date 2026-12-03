//! [`Daemon`], a client of nix's worker protocol.
//!
//! Each operation writes its request, then reads the daemon's log frames onto `tracing` until the
//! daemon reports the operation done or refused. A stream the daemon reads is sent framed
//! alongside.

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
use crate::log::{ActivityType, Building, Event, Field, Log, ResultType};
use crate::nar_hash::NarHash;
use crate::path_info::PathInfo;
use crate::store_path::StorePath;
use crate::wire::{self, Op, Request};

/// The number a client opens with.
pub(crate) const CLIENT_MAGIC: u64 = 0x6e69_7863;

/// The number the daemon answers with.
pub(crate) const DAEMON_MAGIC: u64 = 0x6478_696f;

/// The protocol version this client speaks, 1.38: the major above the low byte, the minor in it.
pub(crate) const PROTOCOL: u64 = 0x126;

/// A message the daemon logs.
const STDERR_NEXT: u64 = 0x6f6c_6d67;

/// The end of an operation's frames: the operation succeeded.
pub(crate) const STDERR_LAST: u64 = 0x616c_7473;

/// The end of an operation's frames: the operation failed, and why.
pub(crate) const STDERR_ERROR: u64 = 0x6378_7470;

/// An activity began.
pub(crate) const STDERR_START_ACTIVITY: u64 = 0x5354_5254;

/// An activity ended.
pub(crate) const STDERR_STOP_ACTIVITY: u64 = 0x5354_4f50;

/// An activity reported a result.
pub(crate) const STDERR_RESULT: u64 = 0x5253_4c54;

/// nix's `lvlError`.
const ERROR: u8 = 0;

/// nix's `lvlInfo`.
const INFO: u8 = 3;

/// The prefix nix renders an error's message with.
const ERROR_PREFIX: &str = "error:";

/// The handshake's answer of a daemon that trusts this client.
pub(crate) const TRUSTED: u64 = 1;

/// The content addressing of a tree: its NAR, hashed with SHA-256.
const RECURSIVE_SHA256: &str = "fixed:r:sha256";

/// How a build ended, as nix's `BuildResult::Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRepr, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[repr(u64)]
pub(crate) enum Status {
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
    pub(crate) fn succeeded(self) -> bool {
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

/// Runs `$body` as one operation on `$daemon`'s connection, bound to `$stream`, keeping the
/// connection only if the daemon answered to the end (see [`Daemon`]).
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
/// Each operation holds the connection while it runs. An operation the daemon answers to the end,
/// done or refused, leaves the connection ready for the next; any other failure, or dropping the
/// operation, closes it.
///
/// # Errors
///
/// Every operation returns [`Error::Daemon`] if the connection fails or is closed,
/// [`Error::Protocol`] if the daemon answers outside the worker protocol, and [`Error::Refused`]
/// if the daemon refuses the operation.
///
/// # Examples
///
/// Copy one path from one store to another:
///
/// ```no_run
/// use nix::{Daemon, StorePath};
///
/// # async fn copy(path: StorePath, mut to: Daemon) -> nix::Result<()> {
/// let mut from = Daemon::connect(Daemon::SOCKET).await?;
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
    /// The socket of this machine's daemon.
    pub const SOCKET: &str = "/nix/var/nix/daemon-socket/socket";

    /// Connects to the daemon at `socket`, such as [`Daemon::SOCKET`].
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] if the connection fails, and [`Error::Protocol`] if the daemon does not
    /// speak protocol 1.38 or later.
    pub async fn connect(socket: impl AsRef<Path>) -> Result<Daemon> {
        let stream = UnixStream::connect(socket).await.map_err(Error::Daemon)?;
        Daemon::handshake(stream).await
    }

    /// Spawns `nix daemon --stdio` over the store at `store` and connects over its standard
    /// streams, as nix's `ssh-ng` store does.
    ///
    /// The daemon's process is killed when the connection drops.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] if `nix` fails to start or the connection fails, and [`Error::Protocol`]
    /// if the daemon does not speak protocol 1.38 or later.
    pub async fn spawn(store: impl AsRef<Path>) -> Result<Daemon> {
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

    /// Performs the worker protocol's handshake over `stream`.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] if the stream fails, and [`Error::Protocol`] if the daemon does not speak
    /// protocol 1.38 or later.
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

    /// Returns what the store records of `store_path`, or `None` if the store lacks it.
    ///
    /// # Errors
    ///
    /// The errors of every operation; see [`Daemon`].
    pub async fn query_path_info(&mut self, store_path: &StorePath) -> Result<Option<PathInfo>> {
        operation!(self, |stream| {
            Request::new(Op::QueryPathInfo)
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

    /// Writes the NAR of the path `path_info` describes into `sink`, checked against its size and
    /// hash, and shuts `sink` down.
    ///
    /// # Errors
    ///
    /// The errors of every operation, [`Error::Sink`] if `sink` fails, and [`Error::NarHash`] if
    /// the NAR does not match `path_info`.
    pub async fn nar_from_path(
        &mut self,
        path_info: &PathInfo,
        mut sink: impl AsyncWrite + Unpin,
    ) -> Result<()> {
        let found: Result<()> = operation!(self, |stream| {
            Request::new(Op::NarFromPath)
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
            // A NAR that fails its hash may outrun its size, so the mismatch closes the connection.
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

    /// Adds the path `path_info` describes to the store from its NAR, `nar`, which the daemon
    /// checks against `path_info`. A path the store holds already is left as it is.
    ///
    /// The daemon takes the path's content address and signatures as given, without checking a
    /// signature, so only a trusted client, such as root, may add it.
    ///
    /// # Errors
    ///
    /// The errors of every operation, [`Error::Trust`] if the daemon does not trust this client,
    /// and [`Error::Source`] if `nar` fails to read. Neither adds the path.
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
        let request = Request::new(Op::AddToStoreNar)
            .bytes(path_info.store_path.to_string()) // path
            .bytes("") // deriver
            .bytes(hex::encode(path_info.nar_hash.as_bytes())) // narHash
            .strings(path_info.references.iter().map(ToString::to_string)) // references
            .number(0) // registrationTime, which the daemon stamps
            .number(path_info.nar_size) // narSize
            .number(0) // ultimate
            .strings(&path_info.signatures) // sigs
            .bytes(
                path_info
                    .ca
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            ) // ca
            .number(0) // repair
            .number(1); // dontCheckSigs
        operation!(self, |stream| framed(&mut stream, request, nar).await)
    }

    /// Roots `store_path`, present or yet to be added, against the garbage collector while the
    /// connection lasts.
    ///
    /// # Errors
    ///
    /// The errors of every operation; see [`Daemon`].
    pub async fn add_temp_root(&mut self, store_path: &StorePath) -> Result<()> {
        let request = Request::new(Op::AddTempRoot).bytes(store_path.to_string());
        operation!(self, |stream| acknowledged(&mut stream, request).await)
    }

    /// Adds `nar` to the store as `name`, content-addressed by the NAR's SHA-256, and returns what
    /// the store records of it.
    pub(crate) async fn add_to_store(&mut self, name: &str, nar: &[u8]) -> Result<PathInfo> {
        let request = Request::new(Op::AddToStore)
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

    /// Builds output `output` of derivation `drv_path`, calling `building` with each progress of
    /// the `Builds` activity the daemon reports and each build log line.
    ///
    /// A failed build is [`Error::Build`].
    pub(crate) async fn build_paths_with_results(
        &mut self,
        drv_path: &StorePath,
        output: &str,
        building: impl FnMut(Building),
    ) -> Result<()> {
        // `<drv>!<output>`, built in normal mode.
        let request = Request::new(Op::BuildPathsWithResults)
            .strings([format!("{drv_path}!{output}")])
            .number(0);
        operation!(self, |stream| {
            request.write(&mut stream).await?;
            let mut log = stderr_reporting(&mut stream, building).await?;
            let results = wire::number(&mut stream).await?;
            let mut failed = false;
            for _ in 0..results {
                let built = wire::string(&mut stream).await?;
                let status = wire::number(&mut stream).await?;
                let status = Status::from_repr(status).ok_or_else(|| Error::Protocol {
                    expected: "a build's status",
                    found: status.to_string(),
                })?;
                let message = wire::string(&mut stream).await?;
                // timesBuilt, isNonDeterministic, startTime, stopTime.
                for _ in 0..4 {
                    wire::number(&mut stream).await?;
                }
                // cpuUser and cpuSystem, each optional.
                for _ in 0..2 {
                    if wire::number(&mut stream).await? == 1 {
                        wire::number(&mut stream).await?;
                    }
                }
                // builtOutputs: each output's name and realisation.
                let outputs = wire::number(&mut stream).await?;
                for _ in 0..2 * outputs {
                    wire::bytes(&mut stream).await?;
                }
                if !status.succeeded() {
                    let status: &'static str = status.into();
                    failed = true;
                    log.event(Event::Msg {
                        level: ERROR,
                        msg: format!("{built}: {status}: {}", message.trim_end()),
                    });
                }
            }
            if failed {
                Err(Error::Build {
                    message: log.message(),
                })
            } else {
                Ok(())
            }
        })
    }

    /// Registers the absolute path `link` as an indirect garbage collector root.
    pub(crate) async fn add_indirect_root(&mut self, link: &Path) -> Result<()> {
        let request = Request::new(Op::AddIndirectRoot).bytes(link.as_os_str().as_encoded_bytes());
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

/// Writes `request`, reads the log until the operation is done, then its acknowledgement.
async fn acknowledged(stream: &mut Stream, request: Request) -> Result<()> {
    request.write(stream).await?;
    stderr(stream).await?;
    wire::number(stream).await?;
    Ok(())
}

/// Writes `request`, then sends `source` framed while reading the log until the operation is done
/// or refused.
///
/// A failing source ends the stream early, which the daemon refuses; the failure is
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
    let signatures = wire::strings(reader).await?.into_iter().collect();
    let ca = wire::string(reader).await?;
    let ca = (!ca.is_empty()).then(|| ca.parse()).transpose()?;
    Ok(PathInfo {
        store_path,
        nar_hash,
        nar_size,
        references,
        ca,
        signatures,
    })
}

/// Reads the daemon's log frames until the operation is done, returning the log or the refusal.
async fn stderr(reader: &mut (impl AsyncRead + Unpin)) -> Result<Log> {
    stderr_reporting(reader, |_| {}).await
}

/// Reads the daemon's log frames as [`stderr`] does, calling `building` with each progress of the
/// `Builds` activity and each build log line they report.
async fn stderr_reporting(
    reader: &mut (impl AsyncRead + Unpin),
    mut building: impl FnMut(Building),
) -> Result<Log> {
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
                if let Some(reported) = log.event(Event::Result { id, kind, fields }) {
                    building(reported);
                }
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

/// Reads the error that ends a refused operation: its message and trace, stripped of styling.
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
            ca: None,
            signatures: BTreeSet::new(),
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
