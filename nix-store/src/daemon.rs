//! [`Daemon`], a client of nix's worker protocol.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::io::{AsyncRead, AsyncWrite};
use sha2::{Digest as _, Sha256};

use crate::error::{Error, Result};
use crate::path_info::PathInfo;
use crate::wire::{self, Op, Request};

/// The number a client opens with.
pub(crate) const CLIENT_MAGIC: u64 = 0x6e69_7863;

/// The number the daemon answers with.
pub(crate) const DAEMON_MAGIC: u64 = 0x6478_696f;

/// The protocol version this client speaks, 1.38: the major above the low byte, the minor in it.
pub(crate) const PROTOCOL: u64 = 0x126;

/// A message the daemon logs.
pub(crate) const STDERR_NEXT: u64 = 0x6f6c_6d67;

/// The end of an operation's frames: the operation succeeded.
pub(crate) const STDERR_LAST: u64 = 0x616c_7473;

/// The end of an operation's frames: the operation failed, and why.
pub(crate) const STDERR_ERROR: u64 = 0x6378_7470;

/// An activity began.
const STDERR_START_ACTIVITY: u64 = 0x5354_5254;

/// An activity ended.
const STDERR_STOP_ACTIVITY: u64 = 0x5354_4f50;

/// An activity reported a result.
const STDERR_RESULT: u64 = 0x5253_4c54;

/// The handshake's answer of a daemon that trusts this client.
const TRUSTED: u64 = 1;

/// The statuses of a build that left its outputs valid, of nix's `BuildResult::Status`: built,
/// substituted, already valid, and resolved to already valid.
const SUCCEEDED: [u64; 4] = [0, 1, 2, 13];

/// A connection to nix's daemon after the worker protocol's handshake, over the daemon's output
/// `R` and input `W`: its socket, or the standard streams of `nix-daemon --stdio`.
///
/// Each operation writes its request, then reads the daemon's log frames until the daemon reports
/// it done or refused. An operation the daemon answers to the end leaves the connection ready for
/// the next; one that fails on the connection, or is dropped, leaves it unsynced, and every later
/// operation fails with [`Error::Unsynced`].
///
/// # Errors
///
/// Every operation returns [`Error::Daemon`] where the connection fails, [`Error::Protocol`] where
/// the daemon answers outside the worker protocol, [`Error::Unsynced`] after an unfinished
/// operation, and [`Error::Refused`] where the daemon refuses the operation.
pub struct Daemon<R, W> {
    reader: R,
    writer: W,
    trusted: bool,
    synced: bool,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Daemon<R, W> {
    /// Performs the worker protocol's handshake over the daemon's output `reader` and input
    /// `writer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Daemon`] where the connection fails, and [`Error::Protocol`] where the
    /// daemon does not speak protocol 1.38 or a later 1.x.
    pub async fn handshake(mut reader: R, mut writer: W) -> Result<Daemon<R, W>> {
        Request::default()
            .number(CLIENT_MAGIC)
            .number(PROTOCOL)
            .write(&mut writer)
            .await
            .map_err(Error::Daemon)?;
        let magic = wire::number(&mut reader).await.map_err(Error::Daemon)?;
        if magic != DAEMON_MAGIC {
            return Err(Error::Protocol(format!("greeting {magic:#x}")));
        }
        let protocol = wire::number(&mut reader).await.map_err(Error::Daemon)?;
        if protocol >> 8 != PROTOCOL >> 8 || protocol < PROTOCOL {
            return Err(Error::Protocol(format!(
                "protocol {}.{}, where 1.38 or a later 1.x is spoken",
                protocol >> 8,
                protocol & 0xff
            )));
        }
        let trusted = async {
            // The client's protocol features, none, then the daemon's.
            Request::default()
                .strings::<[&str; 0]>([])
                .write(&mut writer)
                .await?;
            wire::strings(&mut reader).await?;
            // The obsolete CPU affinity and space reservation, both unset.
            Request::default()
                .number(0)
                .number(0)
                .write(&mut writer)
                .await?;
            // The daemon's version of nix, then whether it trusts this client.
            wire::string(&mut reader).await?;
            wire::number(&mut reader).await
        };
        let trusted = trusted.await.map_err(Error::Daemon)? == TRUSTED;
        stderr(&mut reader, &mut Log::default()).await?;
        Ok(Daemon {
            reader,
            writer,
            trusted,
            synced: true,
        })
    }

    /// Returns which of `paths` the store holds as valid paths.
    ///
    /// # Errors
    ///
    /// The errors of every operation; see [`Daemon`].
    pub async fn query_valid_paths(&mut self, paths: &[String]) -> Result<BTreeSet<String>> {
        self.begin()?;
        let request = Request::new(Op::QueryValidPaths).strings(paths).number(0);
        let result = async {
            request
                .write(&mut self.writer)
                .await
                .map_err(Error::Daemon)?;
            stderr(&mut self.reader, &mut Log::default()).await?;
            let valid = wire::strings(&mut self.reader)
                .await
                .map_err(Error::Daemon)?;
            Ok(valid.into_iter().collect())
        };
        let result = result.await;
        self.settle(result)
    }

    /// Returns what the store records of `path`, or `None` where it lacks it.
    ///
    /// # Errors
    ///
    /// The errors of every operation; see [`Daemon`].
    pub async fn query_path_info(&mut self, path: &str) -> Result<Option<PathInfo>> {
        self.begin()?;
        let request = Request::new(Op::QueryPathInfo).string(path);
        let result = async {
            request
                .write(&mut self.writer)
                .await
                .map_err(Error::Daemon)?;
            stderr(&mut self.reader, &mut Log::default()).await?;
            match wire::number(&mut self.reader)
                .await
                .map_err(Error::Daemon)?
            {
                0 => Ok(None),
                1 => Ok(Some(path_info(&mut self.reader, path).await?)),
                found => Err(Error::Protocol(format!("validity {found}"))),
            }
        };
        let result = result.await;
        self.settle(result)
    }

    /// Roots `path`, held or yet to be added, against the garbage collector while the connection
    /// lasts.
    ///
    /// # Errors
    ///
    /// The errors of every operation; see [`Daemon`].
    pub async fn add_temp_root(&mut self, path: &str) -> Result<()> {
        self.begin()?;
        let request = Request::new(Op::AddTempRoot).string(path);
        let result = async {
            request
                .write(&mut self.writer)
                .await
                .map_err(Error::Daemon)?;
            stderr(&mut self.reader, &mut Log::default()).await?;
            wire::number(&mut self.reader)
                .await
                .map_err(Error::Daemon)?;
            Ok(())
        };
        let result = result.await;
        self.settle(result)
    }

    /// Adds the path `info` describes to the store from its NAR, `nar`, which the daemon checks
    /// against `info`. A path the store holds is left as it is.
    ///
    /// The daemon takes the path's content address as given, without a signature, so only a
    /// client it trusts, such as root's, adds a path.
    ///
    /// # Errors
    ///
    /// The errors of every operation, [`Error::Untrusted`] where the daemon does not trust this
    /// client, and [`Error::Source`] where `nar` fails to read. Neither adds the path.
    pub async fn add_to_store_nar(
        &mut self,
        info: &PathInfo,
        nar: impl AsyncRead + Unpin,
    ) -> Result<()> {
        if !self.trusted {
            return Err(Error::Untrusted);
        }
        self.begin()?;
        let request = Request::new(Op::AddToStoreNar)
            .string(&info.path)
            .string(info.deriver.as_deref().unwrap_or_default())
            .string(hex::encode(info.nar_hash))
            .strings(&info.references)
            .number(0) // registrationTime, which the daemon stamps
            .number(info.nar_size)
            .number(0) // ultimate
            .strings::<[&str; 0]>([]) // signatures
            .string(info.content_address.as_deref().unwrap_or_default())
            .number(0) // repair
            .number(1); // dontCheckSigs
        let result = async {
            request
                .write(&mut self.writer)
                .await
                .map_err(Error::Daemon)?;
            let mut log = Log::default();
            let (sent, done) = futures::join!(
                wire::frames(nar, &mut self.writer),
                stderr(&mut self.reader, &mut log),
            );
            match (sent.map_err(Error::Daemon)?, done) {
                (Ok(()), done) => done,
                (Err(source), Ok(()) | Err(Error::Refused(_))) => Err(Error::Source(source)),
                (Err(_), Err(error)) => Err(error),
            }
        };
        let result = result.await;
        self.settle(result)
    }

    /// Returns a reader of the NAR of the path `info` describes, which fails where the NAR is not
    /// `info`'s.
    ///
    /// The connection is synced again once the reader has read the NAR to its end.
    ///
    /// # Errors
    ///
    /// The errors of every operation; see [`Daemon`]. The reader fails with
    /// [`io::ErrorKind::InvalidData`] where the NAR's SHA-256 is not `info`'s.
    pub async fn nar_from_path(&mut self, info: &PathInfo) -> Result<Nar<'_, R, W>> {
        self.begin()?;
        let request = Request::new(Op::NarFromPath).string(&info.path);
        let started = async {
            request
                .write(&mut self.writer)
                .await
                .map_err(Error::Daemon)?;
            stderr(&mut self.reader, &mut Log::default()).await
        };
        if let Err(error) = started.await {
            return self.settle(Err(error));
        }
        Ok(Nar {
            daemon: self,
            remaining: info.nar_size,
            hasher: Sha256::new(),
            expected: info.nar_hash,
        })
    }

    /// Realises every output of the derivation at `derivation`, whose closure the store holds.
    /// An output the store holds is not built again.
    ///
    /// # Errors
    ///
    /// The errors of every operation, and [`Error::Build`] with nix's message where the build
    /// fails.
    pub async fn build(&mut self, derivation: &str) -> Result<()> {
        self.begin()?;
        let request = Request::new(Op::BuildPathsWithResults)
            .strings([format!("{derivation}!*")])
            .number(0); // bmNormal
        let result = async {
            request
                .write(&mut self.writer)
                .await
                .map_err(Error::Daemon)?;
            let mut log = Log::default();
            match stderr(&mut self.reader, &mut log).await {
                Err(Error::Refused(message)) => return Err(Error::Build(log.failure(&message))),
                done => done?,
            }
            let failures = build_results(&mut self.reader)
                .await
                .map_err(Error::Daemon)?;
            match failures.as_slice() {
                [] => Ok(()),
                failures => Err(Error::Build(log.failure(&failures.join("\n")))),
            }
        };
        let result = result.await;
        self.settle(result)
    }

    /// Returns the store path of each output of the derivation at `derivation`, by the output's
    /// name, where it is known.
    ///
    /// # Errors
    ///
    /// The errors of every operation; see [`Daemon`].
    pub async fn outputs(&mut self, derivation: &str) -> Result<BTreeMap<String, String>> {
        self.begin()?;
        let request = Request::new(Op::QueryDerivationOutputMap).string(derivation);
        let result = async {
            request
                .write(&mut self.writer)
                .await
                .map_err(Error::Daemon)?;
            stderr(&mut self.reader, &mut Log::default()).await?;
            let read = async {
                let mut outputs = BTreeMap::new();
                for _ in 0..wire::number(&mut self.reader).await? {
                    let name = wire::string(&mut self.reader).await?;
                    let path = wire::string(&mut self.reader).await?;
                    if !path.is_empty() {
                        outputs.insert(name, path);
                    }
                }
                Ok(outputs)
            };
            read.await.map_err(Error::Daemon)
        };
        let result = result.await;
        self.settle(result)
    }

    /// Starts an operation on a synced connection.
    fn begin(&mut self) -> Result<()> {
        if !self.synced {
            return Err(Error::Unsynced);
        }
        self.synced = false;
        Ok(())
    }

    /// Ends an operation with `result`: the connection is synced where the daemon answered it to
    /// the end.
    fn settle<T>(&mut self, result: Result<T>) -> Result<T> {
        self.synced = matches!(
            result,
            Ok(_) | Err(Error::Refused(_) | Error::Build(_) | Error::Source(_))
        );
        result
    }
}

impl<R, W> fmt::Debug for Daemon<R, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Daemon")
            .field("trusted", &self.trusted)
            .field("synced", &self.synced)
            .finish_non_exhaustive()
    }
}

/// The NAR of a store path as the daemon sends it, checked against the path's SHA-256.
///
/// Created by [`Daemon::nar_from_path`]. It ends at the NAR's end, where it syncs its connection.
pub struct Nar<'a, R, W> {
    daemon: &'a mut Daemon<R, W>,
    remaining: u64,
    hasher: Sha256,
    expected: [u8; 32],
}

impl<R: AsyncRead + Unpin, W> AsyncRead for Nar<'_, R, W> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            if !this.daemon.synced {
                let found: [u8; 32] = this.hasher.finalize_reset().into();
                if found != this.expected {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "NAR is not the path's: its SHA-256 differs",
                    )));
                }
                this.daemon.synced = true;
            }
            return Poll::Ready(Ok(0));
        }
        let len = buf
            .len()
            .min(usize::try_from(this.remaining).unwrap_or(usize::MAX));
        let polled = Pin::new(&mut this.daemon.reader).poll_read(cx, &mut buf[..len]);
        let Poll::Ready(Ok(read)) = polled else {
            return polled;
        };
        if read == 0 {
            return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
        }
        this.hasher.update(&buf[..read]);
        this.remaining -= read as u64;
        Poll::Ready(Ok(read))
    }
}

impl<R, W> fmt::Debug for Nar<'_, R, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Nar")
            .field("remaining", &self.remaining)
            .finish_non_exhaustive()
    }
}

/// What an operation's log frames report of a failure: nix's error messages, stripped of
/// styling, such as a dependency's failed build.
#[derive(Debug, Default)]
struct Log {
    messages: Vec<String>,
}

impl Log {
    /// The prefix nix writes an error's message with.
    const ERROR: &str = "error:";

    /// Returns the message of a failure whose own message is `message`: the error messages
    /// logged before it, then it.
    fn failure(&self, message: &str) -> String {
        let lines = self
            .messages
            .iter()
            .map(String::as_str)
            .chain([message.trim_end()]);
        lines.collect::<Vec<_>>().join("\n")
    }
}

/// Reads what the store records of `path`, after the answer that it is valid.
async fn path_info(reader: &mut (impl AsyncRead + Unpin), path: &str) -> Result<PathInfo> {
    let read = async {
        let deriver = wire::string(reader).await?;
        let hash = wire::string(reader).await?;
        let references = wire::strings(reader).await?;
        wire::number(reader).await?; // registrationTime
        let nar_size = wire::number(reader).await?;
        wire::number(reader).await?; // ultimate
        wire::strings(reader).await?; // signatures
        let content_address = wire::string(reader).await?;
        Ok::<_, io::Error>((deriver, hash, references, nar_size, content_address))
    };
    let (deriver, hash, references, nar_size, content_address) =
        read.await.map_err(Error::Daemon)?;
    let nar_hash = hex::decode(&hash)
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .ok_or_else(|| Error::Protocol(format!("NAR hash `{hash}`")))?;
    Ok(PathInfo {
        path: path.to_owned(),
        deriver: (!deriver.is_empty()).then_some(deriver),
        nar_hash,
        nar_size,
        references: references.into_iter().collect(),
        content_address: (!content_address.is_empty()).then_some(content_address),
    })
}

/// Reads the results of `BuildPathsWithResults`, protocol 1.38's encoding, and returns the
/// message of each build that failed.
async fn build_results(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<String>> {
    let mut failures = Vec::new();
    for _ in 0..wire::number(reader).await? {
        wire::string(reader).await?; // the derived path
        let status = wire::number(reader).await?;
        let message = wire::string(reader).await?;
        // timesBuilt, isNonDeterministic, startTime, stopTime.
        for _ in 0..4 {
            wire::number(reader).await?;
        }
        // cpuUser and cpuSystem, each optional.
        for _ in 0..2 {
            if wire::number(reader).await? == 1 {
                wire::number(reader).await?;
            }
        }
        // builtOutputs: each output's id and realisation.
        for _ in 0..wire::number(reader).await? {
            wire::string(reader).await?;
            wire::string(reader).await?;
        }
        if !SUCCEEDED.contains(&status) {
            failures.push(strip(&message));
        }
    }
    Ok(failures)
}

/// Reads the daemon's log frames until the operation is done, keeping its messages in `log`.
///
/// # Errors
///
/// Returns [`Error::Refused`] with nix's message where the operation failed.
async fn stderr(reader: &mut (impl AsyncRead + Unpin), log: &mut Log) -> Result<()> {
    loop {
        match wire::number(reader).await.map_err(Error::Daemon)? {
            STDERR_LAST => return Ok(()),
            STDERR_ERROR => return Err(Error::Refused(refusal(reader).await?)),
            STDERR_NEXT => {
                let message = strip(&wire::string(reader).await.map_err(Error::Daemon)?);
                if message.starts_with(Log::ERROR) {
                    log.messages.push(message);
                }
            }
            STDERR_START_ACTIVITY => {
                let read = async {
                    // id, level, type, text, fields, parent.
                    wire::number(reader).await?;
                    wire::number(reader).await?;
                    wire::number(reader).await?;
                    wire::string(reader).await?;
                    fields(reader).await?;
                    wire::number(reader).await
                };
                read.await.map_err(Error::Daemon)?;
            }
            STDERR_STOP_ACTIVITY => {
                wire::number(reader).await.map_err(Error::Daemon)?;
            }
            STDERR_RESULT => {
                let read = async {
                    // id, type, fields.
                    wire::number(reader).await?;
                    wire::number(reader).await?;
                    fields(reader).await
                };
                read.await.map_err(Error::Daemon)?;
            }
            found => return Err(Error::Protocol(format!("log frame {found:#x}"))),
        }
    }
}

/// Reads the fields of an activity or a result: each an integer or a string.
async fn fields(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<()> {
    for _ in 0..wire::number(reader).await? {
        match wire::number(reader).await? {
            0 => drop(wire::number(reader).await?),
            1 => drop(wire::string(reader).await?),
            found => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("field type {found}"),
                ));
            }
        }
    }
    Ok(())
}

/// Reads the error that ends a refused operation: its message and its traces.
async fn refusal(reader: &mut (impl AsyncRead + Unpin)) -> Result<String> {
    let read = async {
        // type, level, name, message, position, then each trace's position and message.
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
        Ok::<_, io::Error>(message)
    };
    Ok(strip(&read.await.map_err(Error::Daemon)?))
}

/// Returns `message` without its ANSI styling and trailing whitespace.
fn strip(message: &str) -> String {
    anstream::adapter::strip_str(message)
        .to_string()
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;
    use futures::io::{AsyncReadExt as _, Cursor};

    use super::*;

    const PATH: &str = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello";

    /// Returns a connection to a daemon whose answers after the handshake are `answers`, and what
    /// it is sent.
    fn daemon(answers: Request) -> Daemon<Cursor<Vec<u8>>, Vec<u8>> {
        let mut bytes = Request::default()
            .number(DAEMON_MAGIC)
            .number(0x127)
            .strings::<[&str; 0]>([])
            .string("2.35.6")
            .number(TRUSTED)
            .number(STDERR_LAST)
            .into_bytes();
        bytes.extend(answers.into_bytes());
        block_on(Daemon::handshake(Cursor::new(bytes), Vec::new())).expect("the handshake")
    }

    // The handshake opens with the client's greeting and version, then sends no features and
    // unsets the obsolete options.
    #[test]
    fn handshake_is_the_known_exchange() {
        let daemon = daemon(Request::default());
        let sent = Request::default()
            .number(CLIENT_MAGIC)
            .number(PROTOCOL)
            .number(0)
            .number(0)
            .number(0)
            .into_bytes();
        assert_eq!(daemon.writer, sent);
        assert!(daemon.trusted);
    }

    // A daemon of another major version, or older than 1.38, is refused.
    #[test]
    fn handshake_refuses_other_versions() {
        for version in [0x125, 0x226] {
            let bytes = Request::default()
                .number(DAEMON_MAGIC)
                .number(version)
                .into_bytes();
            let refused = block_on(Daemon::handshake(Cursor::new(bytes), Vec::new()));
            assert!(matches!(refused, Err(Error::Protocol(_))), "{refused:?}");
        }
    }

    // A path's info reads after the log frames, its hash in hexadecimal and its empty strings as
    // none; an activity and a message in the log are read past.
    #[test]
    fn path_info_reads_the_store_record() {
        let mut daemon = daemon(
            Request::default()
                .number(STDERR_START_ACTIVITY)
                .number(1)
                .number(3)
                .number(109)
                .string("querying")
                .number(1)
                .number(1)
                .string("field")
                .number(0)
                .number(STDERR_NEXT)
                .string("\x1b[33mwarning:\x1b[0m slow\n")
                .number(STDERR_STOP_ACTIVITY)
                .number(1)
                .number(STDERR_LAST)
                .number(1)
                .string("")
                .string(hex::encode([7; 32]))
                .strings([PATH])
                .number(1_700_000_000)
                .number(120)
                .number(0)
                .strings(["cache:c2ln"])
                .string("")
                .number(STDERR_LAST)
                .number(0),
        );
        let info = block_on(daemon.query_path_info(PATH)).expect("the info");
        let expected = PathInfo {
            path: PATH.to_owned(),
            deriver: None,
            nar_hash: [7; 32],
            nar_size: 120,
            references: BTreeSet::from([PATH.to_owned()]),
            content_address: None,
        };
        assert_eq!(info, Some(expected));
        assert_eq!(
            block_on(daemon.query_path_info(PATH)).expect("the answer"),
            None
        );
    }

    // A refusal is nix's message and traces, stripped of styling; the connection stays synced.
    #[test]
    fn refusal_keeps_the_connection() {
        let mut daemon = daemon(
            Request::default()
                .number(STDERR_ERROR)
                .string("Error")
                .number(0)
                .string("Error")
                .string("\x1b[31;1merror:\x1b[0m path is not valid")
                .number(0)
                .number(1)
                .number(0)
                .string("while adding")
                .number(STDERR_LAST)
                .number(1),
        );
        let refused = block_on(daemon.add_temp_root(PATH));
        match refused {
            Err(Error::Refused(message)) => {
                assert_eq!(message, "error: path is not valid\nwhile adding");
            }
            other => panic!("expected a refusal, found {other:?}"),
        }
        block_on(daemon.add_temp_root(PATH)).expect("the next operation");
    }

    // A failed build is its message; a successful one reads its outputs' realisations past.
    #[test]
    fn build_reports_each_failure() {
        let result = |status: u64, message: &str| {
            Request::default()
                .string("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello.drv!*")
                .number(status)
                .string(message)
                .number(1)
                .number(0)
                .number(10)
                .number(20)
                .number(1)
                .number(5)
                .number(0)
                .number(1)
                .string("sha256:abc!out")
                .string("{}")
                .into_bytes()
        };
        let mut answers = Request::default()
            .number(STDERR_LAST)
            .number(1)
            .into_bytes();
        answers.extend(result(0, ""));
        answers.extend(
            Request::default()
                .number(STDERR_LAST)
                .number(1)
                .into_bytes(),
        );
        answers.extend(result(3, "builder for 'hello.drv' failed with exit code 1"));
        let mut bytes = Request::default()
            .number(DAEMON_MAGIC)
            .number(PROTOCOL)
            .strings::<[&str; 0]>([])
            .string("2.35.6")
            .number(TRUSTED)
            .number(STDERR_LAST)
            .into_bytes();
        bytes.extend(answers);
        let mut daemon =
            block_on(Daemon::handshake(Cursor::new(bytes), Vec::new())).expect("the handshake");
        let drv = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-hello.drv";
        block_on(daemon.build(drv)).expect("a build");
        match block_on(daemon.build(drv)) {
            Err(Error::Build(message)) => {
                assert_eq!(message, "builder for 'hello.drv' failed with exit code 1");
            }
            other => panic!("expected a failed build, found {other:?}"),
        }
    }

    // A NAR is read to its size and checked against its hash; one that differs fails and leaves
    // the connection unsynced, and an unfinished read does too.
    #[test]
    fn nar_is_checked_against_its_hash() {
        let nar = b"nar bytes".to_vec();
        let info = PathInfo {
            path: PATH.to_owned(),
            deriver: None,
            nar_hash: Sha256::digest(&nar).into(),
            nar_size: nar.len() as u64,
            references: BTreeSet::new(),
            content_address: None,
        };
        let answers = |nar: &[u8]| {
            let mut bytes = Request::default().number(STDERR_LAST).into_bytes();
            bytes.extend_from_slice(nar);
            bytes
        };
        let mut bytes = Request::default()
            .number(DAEMON_MAGIC)
            .number(PROTOCOL)
            .strings::<[&str; 0]>([])
            .string("2.35.6")
            .number(TRUSTED)
            .number(STDERR_LAST)
            .into_bytes();
        bytes.extend(answers(&nar));
        bytes.extend(answers(b"nar bytez"));
        let mut daemon =
            block_on(Daemon::handshake(Cursor::new(bytes), Vec::new())).expect("the handshake");
        block_on(async {
            let mut read = Vec::new();
            let mut reader = daemon.nar_from_path(&info).await.expect("the NAR");
            reader
                .read_to_end(&mut read)
                .await
                .expect("the NAR read whole");
            assert_eq!(read, nar);
            let mut reader = daemon.nar_from_path(&info).await.expect("the second NAR");
            let failed = reader
                .read_to_end(&mut Vec::new())
                .await
                .expect_err("a NAR that differs");
            assert_eq!(failed.kind(), io::ErrorKind::InvalidData);
            let unsynced = daemon.add_temp_root(PATH).await;
            assert!(matches!(unsynced, Err(Error::Unsynced)), "{unsynced:?}");
        });
    }
}
