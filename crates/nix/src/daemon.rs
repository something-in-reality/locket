//! [`Daemon`]: a client of nix's daemon, speaking its worker protocol over the daemon's socket.
//!
//! Each operation writes its request and reads the frames the daemon sends while it works, which
//! follow onto `tracing` as nix's structured log does, until the daemon reports the operation
//! done or refused. A stream the daemon reads goes framed beside that reading.

use std::fmt;
use std::path::Path;

use sha2::{Digest as _, Sha256};
use strum::{FromRepr, IntoStaticStr};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufStream};
use tokio::net::UnixStream;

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

/// The verbosity a message the daemon logs carries: the daemon sends its text alone.
const INFO: u8 = 3;

/// The content addressing of a tree: its NAR, hashed with SHA-256.
const RECURSIVE_SHA256: &str = "fixed:r:sha256";

/// The operations this client asks the daemon for, by their numbers in the protocol.
#[derive(Debug, Clone, Copy)]
#[repr(u64)]
enum Op {
    AddToStore = 7,
    AddTempRoot = 11,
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

/// A connection to nix's daemon, which holds the store, after the worker protocol's handshake.
///
/// [`Daemon::connect`] dials the daemon's socket, and [`Daemon::handshake`] speaks the protocol
/// over any stream, as `nix daemon --stdio` serves it. Each operation takes the connection for its
/// duration, and a refused operation leaves it ready for the next.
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
    stream: BufStream<Box<dyn Connection>>,
    version: String,
}

impl Daemon {
    /// Connects to the daemon at its socket, `/nix/var/nix/daemon-socket/socket`, and shakes
    /// hands.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] when the socket refuses the connection, and whatever
    /// [`Daemon::handshake`] refuses.
    pub async fn connect() -> Result<Daemon> {
        let stream = UnixStream::connect(SOCKET).await.map_err(Error::Daemon)?;
        Daemon::handshake(stream).await
    }

    /// Shakes hands with a daemon over `stream`: both sides' greetings and versions, the
    /// daemon's version of nix, and the frames it sends before its first operation.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`] when the stream fails to transfer, and [`Error::Protocol`] when the
    /// daemon answers outside the worker protocol or speaks a protocol older than 1.38.
    pub async fn handshake(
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
        // This client asks for no protocol features, and reads the daemon's.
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
        let version = wire::string(&mut stream).await?;
        wire::number(&mut stream).await?;
        let mut daemon = Daemon { stream, version };
        daemon.finish(&mut Log::new()).await?;
        Ok(daemon)
    }

    /// Returns what the store records of `store_path`, or `None` when the store lacks it.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`], [`Error::Protocol`] and [`Error::Refused`] when the daemon fails to
    /// answer.
    pub async fn query_path_info(&mut self, store_path: &StorePath) -> Result<Option<PathInfo>> {
        self.send(Request::new(Op::QueryPathInfo as u64).bytes(store_path.to_string()))
            .await?;
        self.finish(&mut Log::new()).await?;
        match self.number().await? {
            0 => Ok(None),
            1 => Ok(Some(self.path_info(store_path.clone()).await?)),
            found => Err(Error::Protocol {
                expected: "whether the path is valid",
                found: found.to_string(),
            }),
        }
    }

    /// Writes the NAR of the path `path_info` describes into `sink`, held to its size and hash,
    /// and shuts `sink` down.
    ///
    /// The daemon sends the NAR whole, so a sink that fails leaves the rest read and discarded.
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
        self.send(Request::new(Op::NarFromPath as u64).bytes(path_info.store_path.to_string()))
            .await?;
        self.finish(&mut Log::new()).await?;
        let mut nar = (&mut self.stream).take(path_info.nar_size);
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; wire::FRAME];
        let mut written = Ok(());
        loop {
            let len = nar.read(&mut buffer).await.map_err(Error::Daemon)?;
            if len == 0 {
                break;
            }
            hasher.update(&buffer[..len]);
            if written.is_ok() {
                written = sink.write_all(&buffer[..len]).await;
            }
        }
        if nar.limit() != 0 {
            return Err(Error::Daemon(std::io::ErrorKind::UnexpectedEof.into()));
        }
        written.map_err(Error::Sink)?;
        sink.shutdown().await.map_err(Error::Sink)?;
        let found = NarHash::from(<[u8; 32]>::from(hasher.finalize()));
        if found != path_info.nar_hash {
            return Err(Error::NarHash {
                store_path: path_info.store_path.clone(),
                expected: path_info.nar_hash,
                found,
            });
        }
        Ok(())
    }

    /// Adds the path `path_info` describes to the store from `nar`, its NAR, which the daemon
    /// holds to the size and hash `path_info` records. A path the store holds already stays as
    /// it is.
    ///
    /// The path carries no signature: the daemon adds it for a client it trusts, as it trusts
    /// the root user.
    ///
    /// # Errors
    ///
    /// [`Error::Source`] when `nar` fails to read, [`Error::Refused`] when the daemon refuses the
    /// path, including a NAR other than the one `path_info` describes, and [`Error::Daemon`] and
    /// [`Error::Protocol`] when the daemon fails to answer.
    pub async fn add_to_store_nar(
        &mut self,
        path_info: &PathInfo,
        nar: impl AsyncRead + Unpin,
    ) -> Result<()> {
        // The path, no deriver, the NAR's hash, the references, a registration time the daemon
        // stamps, the NAR's size, no ultimate trust, signatures or content address, no repair, and
        // no signature check.
        let request = Request::new(Op::AddToStoreNar as u64)
            .bytes(path_info.store_path.to_string())
            .bytes("")
            .bytes(hex::encode(path_info.nar_hash.as_bytes()))
            .strings(path_info.references.iter().map(ToString::to_string))
            .number(0)
            .number(path_info.nar_size)
            .number(0)
            .strings::<[&str; 0]>([])
            .bytes("")
            .number(0)
            .number(1);
        self.framed(request, nar).await
    }

    /// Adds `nar` to the store as the path `name`, addressed by the SHA-256 hash of the NAR, and
    /// returns what the store records of it.
    pub(crate) async fn add_to_store(&mut self, name: &str, nar: &[u8]) -> Result<PathInfo> {
        // The name, the content addressing, no references, and no repair.
        let request = Request::new(Op::AddToStore as u64)
            .bytes(name)
            .bytes(RECURSIVE_SHA256)
            .strings::<[&str; 0]>([])
            .number(0);
        self.framed(request, nar).await?;
        let store_path = wire::store_path(&mut self.stream).await?;
        self.path_info(store_path).await
    }

    /// Builds the output `output` of the derivation `drv_path`.
    pub(crate) async fn build_paths_with_results(
        &mut self,
        drv_path: &StorePath,
        output: &str,
    ) -> Result<()> {
        // The output as the protocol names one, `<drv>!<output>`, built in the normal mode.
        let derived_path = format!("{drv_path}!{output}");
        self.send(
            Request::new(Op::BuildPathsWithResults as u64)
                .strings([&derived_path])
                .number(0),
        )
        .await?;
        self.finish(&mut Log::new()).await?;
        let results = self.number().await?;
        let mut failures = Vec::new();
        for _ in 0..results {
            let built = wire::string(&mut self.stream).await?;
            let status = self.number().await?;
            let status = Status::from_repr(status).ok_or_else(|| Error::Protocol {
                expected: "a build's status",
                found: status.to_string(),
            })?;
            let message = wire::string(&mut self.stream).await?;
            // The times built, whether the output was nondeterministic, and the start and stop
            // times.
            for _ in 0..4 {
                self.number().await?;
            }
            // The user and system CPU time, each when measured.
            for _ in 0..2 {
                if self.number().await? == 1 {
                    self.number().await?;
                }
            }
            // Each built output's realisation, by output.
            let outputs = self.number().await?;
            for _ in 0..2 * outputs {
                wire::bytes(&mut self.stream).await?;
            }
            if !status.succeeded() {
                let status: &'static str = status.into();
                failures.push(format!("{built}: {status}: {message}"));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Error::Refused {
                message: failures.join("\n"),
            })
        }
    }

    /// Keeps `store_path` from the garbage collector while the connection lasts.
    pub(crate) async fn add_temp_root(&mut self, store_path: &StorePath) -> Result<()> {
        self.send(Request::new(Op::AddTempRoot as u64).bytes(store_path.to_string()))
            .await?;
        self.finish(&mut Log::new()).await?;
        self.number().await?;
        Ok(())
    }

    /// Registers the link at `link`, an absolute path, as a garbage collector root while it points
    /// into the store.
    pub(crate) async fn add_indirect_root(&mut self, link: &Path) -> Result<()> {
        self.send(
            Request::new(Op::AddIndirectRoot as u64).bytes(link.as_os_str().as_encoded_bytes()),
        )
        .await?;
        self.finish(&mut Log::new()).await?;
        self.number().await?;
        Ok(())
    }

    /// Writes `request`.
    async fn send(&mut self, request: Request) -> Result<()> {
        request.write(&mut self.stream).await
    }

    /// Reads a number.
    async fn number(&mut self) -> Result<u64> {
        wire::number(&mut self.stream).await
    }

    /// Reads what the store records of `store_path`, after the path itself.
    async fn path_info(&mut self, store_path: StorePath) -> Result<PathInfo> {
        let stream = &mut self.stream;
        wire::bytes(stream).await?;
        let hash = wire::string(stream).await?;
        let nar_hash = hex::decode(&hash)
            .ok()
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .map(NarHash::from)
            .ok_or(Error::Protocol {
                expected: "a NAR hash in hexadecimal",
                found: hash,
            })?;
        let references = wire::strings(stream)
            .await?
            .iter()
            .map(|reference| reference.parse())
            .collect::<Result<_>>()?;
        wire::number(stream).await?;
        let nar_size = wire::number(stream).await?;
        wire::number(stream).await?;
        wire::strings(stream).await?;
        wire::bytes(stream).await?;
        Ok(PathInfo {
            store_path,
            nar_hash,
            nar_size,
            references,
        })
    }

    /// Writes `request`, then sends `source` framed while reading the frames the daemon sends
    /// back, until the daemon reports the operation done.
    async fn framed(&mut self, request: Request, source: impl AsyncRead + Unpin) -> Result<()> {
        self.send(request).await?;
        let mut log = Log::new();
        let (mut reader, mut writer) = tokio::io::split(&mut self.stream);
        let (sent, finished) = tokio::join!(
            wire::frames(source, &mut writer),
            stderr(&mut reader, &mut log)
        );
        sent?;
        finished
    }

    /// Reads the frames the daemon sends while it works, until it reports the operation done.
    async fn finish(&mut self, log: &mut Log) -> Result<()> {
        stderr(&mut self.stream, log).await
    }
}

impl fmt::Debug for Daemon {
    /// Writes the daemon's version of nix.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Daemon")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// Reads the frames the daemon sends while it works onto `log`, until it reports the operation
/// done, or refused.
async fn stderr(reader: &mut (impl AsyncRead + Unpin), log: &mut Log) -> Result<()> {
    loop {
        match wire::number(reader).await? {
            STDERR_LAST => return Ok(()),
            STDERR_ERROR => return Err(refusal(reader).await?),
            STDERR_NEXT => {
                let msg = wire::string(reader).await?;
                log.event(Event::Msg {
                    level: INFO,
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
