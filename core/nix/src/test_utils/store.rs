//! [`Store`], an in-memory store served over nix's worker protocol, for tests on any platform and
//! inside the build sandbox.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufStream};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::daemon::{
    CLIENT_MAGIC, DAEMON_MAGIC, PROTOCOL, STDERR_ERROR, STDERR_LAST, STDERR_RESULT,
    STDERR_START_ACTIVITY, STDERR_STOP_ACTIVITY, Status, TRUSTED,
};
use crate::error::{Error, Result};
use crate::file_system_object::FileSystemObject;
use crate::log::{ActivityType, ResultType};
use crate::nar_hash::NarHash;
use crate::path_info::PathInfo;
use crate::store_path::StorePath;
use crate::wire::{self, Op, Request};
use crate::{Derivation, Output};

/// A `.drv` file of [`Store`]: the output it builds and what the build gives.
#[derive(Debug, Serialize, Deserialize)]
struct Recipe {
    out: StorePath,
    built: std::result::Result<String, String>,
}

/// An in-memory store served over nix's worker protocol on a Unix socket, for
/// [`Daemon::connect`](crate::Daemon::connect).
///
/// Every path is a regular file. A `.drv` file states its output's path and contents, or the
/// failure its build reports, so a derivation builds the same output in any `Store` holding its
/// closure. A build reports its start and a line of its log, then waits while the store is
/// paused ([`Store::pause`]). The store records each path its builds realised and each path a
/// client added. Clones share the store; the socket closes when the last is dropped.
#[derive(Debug, Clone)]
pub struct Store {
    paths: Arc<Mutex<Paths>>,
    socket: PathBuf,
    paused: Arc<watch::Sender<bool>>,
    _listener: Arc<Listener>,
}

/// What a [`Store`] holds and records.
#[derive(Debug, Default)]
struct Paths {
    held: BTreeMap<StorePath, (PathInfo, Vec<u8>)>,
    built: Vec<StorePath>,
    added: Vec<StorePath>,
}

/// The task that accepts the socket's connections, aborted on drop.
#[derive(Debug)]
struct Listener(AbortHandle);

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Store {
    /// Serves an empty store on the socket `socket` on this runtime.
    ///
    /// # Panics
    ///
    /// Panics if the socket cannot be bound.
    #[must_use]
    pub fn serve(socket: &Path) -> Store {
        let paths = Arc::new(Mutex::new(Paths::default()));
        let paused = Arc::new(watch::Sender::new(false));
        let listener = UnixListener::bind(socket).expect("the store's socket");
        let accepting = {
            let paths = Arc::clone(&paths);
            let paused = paused.subscribe();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let paths = Arc::clone(&paths);
                    let paused = paused.clone();
                    tokio::spawn(async move { drop(connection(stream, &paths, paused).await) });
                }
            })
        };
        Store {
            paths,
            socket: socket.to_owned(),
            paused,
            _listener: Arc::new(Listener(accepting.abort_handle())),
        }
    }

    /// Holds each build, begun or to begin, after it reports its start, until [`Store::resume`].
    pub fn pause(&self) {
        self.paused.send_replace(true);
    }

    /// Lets each build held by [`Store::pause`] go on.
    pub fn resume(&self) {
        self.paused.send_replace(false);
    }

    /// Returns the socket the store is served on.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Adds a regular file named `name` holding `contents` with `references`, and returns its
    /// path, a function of the three.
    ///
    /// # Panics
    ///
    /// Panics if the store lacks a reference.
    pub fn add(
        &self,
        name: &str,
        contents: &[u8],
        references: impl IntoIterator<Item = StorePath>,
    ) -> StorePath {
        let references: BTreeSet<StorePath> = references.into_iter().collect();
        let mut hasher = Sha256::new();
        hasher.update(name);
        hasher.update(contents);
        for reference in &references {
            hasher.update(reference.to_string());
        }
        let store_path = path(name, &hasher.finalize());
        let nar = regular(contents);
        let path_info = PathInfo {
            store_path: store_path.clone(),
            nar_hash: NarHash::from(<[u8; 32]>::from(Sha256::digest(&nar))),
            nar_size: nar.len() as u64,
            references,
            ca: None,
            signatures: BTreeSet::new(),
        };
        self.lock()
            .insert(path_info, nar)
            .expect("the references held");
        store_path
    }

    /// Holds `store_path` as an empty regular file with no references, as a store holds a path
    /// another machine built.
    pub fn hold(&self, store_path: StorePath) {
        let nar = regular(b"");
        let path_info = PathInfo {
            store_path,
            nar_hash: NarHash::from(<[u8; 32]>::from(Sha256::digest(&nar))),
            nar_size: nar.len() as u64,
            references: BTreeSet::new(),
            ca: None,
            signatures: BTreeSet::new(),
        };
        self.lock()
            .insert(path_info, nar)
            .expect("a path without references");
    }

    /// Adds a derivation named `name` whose build gives a file holding `built`, or fails with its
    /// error.
    ///
    /// The output's path is a function of the `.drv` file's.
    pub fn derivation<T: Output>(
        &self,
        name: &str,
        built: std::result::Result<String, String>,
    ) -> Derivation<T> {
        let mut hasher = Sha256::new();
        hasher.update(name);
        match &built {
            Ok(contents) => hasher.update(contents),
            Err(failure) => hasher.update(failure),
        }
        let out = path(name, &hasher.finalize());
        let recipe = Recipe {
            out: out.clone(),
            built,
        };
        let text = serde_json::to_vec(&recipe).expect("a recipe serialises");
        let drv_path = self.add(&format!("{name}.drv"), &text, []);
        Derivation::new(drv_path, out)
    }

    /// Returns the contents of `store_path`, or `None` if the store lacks it.
    #[must_use]
    pub fn contents(&self, store_path: &StorePath) -> Option<Vec<u8>> {
        let paths = self.lock();
        let (_, nar) = paths.held.get(store_path)?;
        Some(contents(nar).expect("a regular file's NAR"))
    }

    /// Returns every path the store holds.
    #[must_use]
    pub fn held(&self) -> BTreeSet<StorePath> {
        self.lock().held.keys().cloned().collect()
    }

    /// Returns each output the store's builds realised, in order.
    #[must_use]
    pub fn built(&self) -> Vec<StorePath> {
        self.lock().built.clone()
    }

    /// Returns each path a client added from its NAR, in order.
    #[must_use]
    pub fn added(&self) -> Vec<StorePath> {
        self.lock().added.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Paths> {
        self.paths.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Paths {
    /// Adds the path `path_info` describes from its NAR, unless held already.
    ///
    /// Refuses a path whose references the store lacks, as nix does.
    fn insert(&mut self, path_info: PathInfo, nar: Vec<u8>) -> std::result::Result<(), String> {
        let store_path = &path_info.store_path;
        if let Some(reference) = path_info
            .references
            .iter()
            .find(|reference| *reference != store_path && !self.held.contains_key(*reference))
        {
            return Err(format!(
                "cannot add path '{store_path}' because it lacks its reference '{reference}'"
            ));
        }
        self.held
            .entry(store_path.clone())
            .or_insert((path_info, nar));
        Ok(())
    }

    /// Builds derivation `drv_path`'s output and returns the build's status and message.
    ///
    /// Refuses a derivation the store lacks.
    fn build(&mut self, drv_path: &StorePath) -> std::result::Result<(Status, String), String> {
        let (_, nar) = self
            .held
            .get(drv_path)
            .ok_or_else(|| format!("path '{drv_path}' is not valid"))?;
        let recipe = contents(nar).and_then(|text| serde_json::from_slice::<Recipe>(&text).ok());
        let recipe = recipe.ok_or_else(|| format!("'{drv_path}' is not a derivation"))?;
        if self.held.contains_key(&recipe.out) {
            return Ok((Status::AlreadyValid, String::new()));
        }
        match recipe.built {
            Ok(contents) => {
                let nar = regular(contents.as_bytes());
                let path_info = PathInfo {
                    store_path: recipe.out.clone(),
                    nar_hash: NarHash::from(<[u8; 32]>::from(Sha256::digest(&nar))),
                    nar_size: nar.len() as u64,
                    references: BTreeSet::new(),
                    ca: None,
                    signatures: BTreeSet::new(),
                };
                self.insert(path_info, nar)?;
                self.built.push(recipe.out);
                Ok((Status::Built, String::new()))
            }
            Err(failure) => Ok((
                Status::PermanentFailure,
                format!("builder for '{drv_path}' failed: {failure}"),
            )),
        }
    }
}

/// Returns the path named `name` whose digest is the first 20 bytes of `hash`.
fn path(name: &str, hash: &[u8]) -> StorePath {
    let digest = nix_base32::to_nix_base32(&hash[..20]);
    format!("{}/{digest}-{name}", StorePath::DIR)
        .parse()
        .expect("a store path")
}

/// Returns the NAR of a regular file holding `contents`.
fn regular(contents: &[u8]) -> Vec<u8> {
    FileSystemObject::Regular {
        executable: false,
        contents: contents.to_vec(),
    }
    .to_nar()
}

/// Returns the contents of the regular file `nar` holds, or `None` if it holds anything else.
fn contents(nar: &[u8]) -> Option<Vec<u8>> {
    let mut reader = nar;
    let mut token = || -> Option<Vec<u8>> {
        let len = usize::try_from(u64::from_le_bytes(reader.get(..8)?.try_into().ok()?)).ok()?;
        let bytes = reader.get(8..8 + len)?.to_vec();
        reader = reader.get(8 + len.next_multiple_of(8)..)?;
        Some(bytes)
    };
    let expected: [&[u8]; 5] = [b"nix-archive-1", b"(", b"type", b"regular", b"contents"];
    for word in expected {
        if token()? != word {
            return None;
        }
    }
    let contents = token()?;
    (token()? == b")").then_some(contents)
}

/// Serves one client from the handshake until it closes the connection, holding each build while
/// `paused` holds.
async fn connection(
    stream: UnixStream,
    paths: &Mutex<Paths>,
    mut paused: watch::Receiver<bool>,
) -> Result<()> {
    let mut stream = BufStream::new(stream);
    if wire::number(&mut stream).await? != CLIENT_MAGIC {
        return Err(Error::Daemon(io::ErrorKind::InvalidData.into()));
    }
    wire::number(&mut stream).await?;
    Request::default()
        .number(DAEMON_MAGIC)
        .number(PROTOCOL)
        .write(&mut stream)
        .await?;
    wire::strings(&mut stream).await?;
    Request::default()
        .strings::<[&str; 0]>([])
        .write(&mut stream)
        .await?;
    wire::number(&mut stream).await?;
    wire::number(&mut stream).await?;
    Request::default()
        .bytes("2.34.0")
        .number(TRUSTED)
        .number(STDERR_LAST)
        .write(&mut stream)
        .await?;
    let lock = || paths.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let Ok(op) = wire::number(&mut stream).await else {
            return Ok(());
        };
        match op {
            op if op == Op::QueryPathInfo as u64 => {
                let store_path = wire::store_path(&mut stream).await?;
                let held = lock().held.get(&store_path).map(|(info, _)| info.clone());
                let answer = Request::default().number(STDERR_LAST);
                let answer = match held {
                    None => answer.number(0),
                    Some(info) => answer
                        .number(1)
                        .bytes("")
                        .bytes(hex::encode(info.nar_hash.as_bytes()))
                        .strings(info.references.iter().map(ToString::to_string))
                        .number(0)
                        .number(info.nar_size)
                        .number(0)
                        .strings(&info.signatures)
                        .bytes(
                            info.ca
                                .as_ref()
                                .map(ToString::to_string)
                                .unwrap_or_default(),
                        ),
                };
                answer.write(&mut stream).await?;
            }
            op if op == Op::NarFromPath as u64 => {
                let store_path = wire::store_path(&mut stream).await?;
                let held = lock().held.get(&store_path).map(|(_, nar)| nar.clone());
                match held {
                    Some(nar) => {
                        Request::default()
                            .number(STDERR_LAST)
                            .write(&mut stream)
                            .await?;
                        stream.write_all(&nar).await.map_err(Error::Daemon)?;
                        stream.flush().await.map_err(Error::Daemon)?;
                    }
                    None => {
                        refuse(&mut stream, &format!("path '{store_path}' is not valid")).await?
                    }
                }
            }
            op if op == Op::AddToStoreNar as u64 => {
                let store_path = wire::store_path(&mut stream).await?;
                wire::bytes(&mut stream).await?;
                let nar_hash = wire::string(&mut stream).await?;
                let references = wire::strings(&mut stream).await?;
                wire::number(&mut stream).await?;
                let nar_size = wire::number(&mut stream).await?;
                wire::number(&mut stream).await?;
                let signatures = wire::strings(&mut stream).await?;
                let ca = wire::string(&mut stream).await?;
                wire::number(&mut stream).await?;
                wire::number(&mut stream).await?;
                let nar = frames(&mut stream).await?;
                let found = hex::encode(Sha256::digest(&nar));
                let refused = if found != nar_hash || nar.len() as u64 != nar_size {
                    Err(format!("hash mismatch importing path '{store_path}'"))
                } else {
                    let references = references.iter().map(|reference| reference.parse());
                    let path_info = PathInfo {
                        store_path: store_path.clone(),
                        nar_hash: NarHash::from(<[u8; 32]>::from(Sha256::digest(&nar))),
                        nar_size,
                        references: references.collect::<Result<_>>()?,
                        ca: (!ca.is_empty()).then(|| ca.parse()).transpose()?,
                        signatures: signatures.into_iter().collect(),
                    };
                    let mut paths = lock();
                    let inserted = paths.insert(path_info, nar);
                    if inserted.is_ok() {
                        paths.added.push(store_path);
                    }
                    inserted
                };
                match refused {
                    Ok(()) => {
                        Request::default()
                            .number(STDERR_LAST)
                            .write(&mut stream)
                            .await?;
                    }
                    Err(message) => refuse(&mut stream, &message).await?,
                }
            }
            op if op == Op::AddTempRoot as u64 || op == Op::AddIndirectRoot as u64 => {
                wire::bytes(&mut stream).await?;
                Request::default()
                    .number(STDERR_LAST)
                    .number(1)
                    .write(&mut stream)
                    .await?;
            }
            op if op == Op::BuildPathsWithResults as u64 => {
                let outputs = wire::strings(&mut stream).await?;
                wire::number(&mut stream).await?;
                let expected = outputs.len() as u64;
                // The activity's id, level, type, text, no fields, and parent.
                Request::default()
                    .number(STDERR_START_ACTIVITY)
                    .number(BUILDS)
                    .number(4)
                    .number(ActivityType::Builds as u64)
                    .bytes("")
                    .number(0)
                    .number(0)
                    .write(&mut stream)
                    .await?;
                builds(&mut stream, [0, expected, 0, 0]).await?;
                for output in &outputs {
                    let drv_path = output
                        .split_once('!')
                        .map_or(output.as_str(), |(drv, _)| drv);
                    line(&mut stream, &format!("building '{drv_path}'")).await?;
                }
                // A store dropped while paused closes the connection.
                if paused.wait_for(|paused| !*paused).await.is_err() {
                    return Ok(());
                }
                let mut results = Vec::new();
                let mut refusal = None;
                let (mut done, mut failed) = (0, 0);
                for output in &outputs {
                    let drv_path = output
                        .split_once('!')
                        .map_or(output.as_str(), |(drv, _)| drv);
                    match lock().build(&drv_path.parse()?) {
                        Ok(result) => {
                            if result.0.succeeded() {
                                done += 1;
                            } else {
                                failed += 1;
                            }
                            results.push((output, result));
                        }
                        Err(message) => refusal = Some(message),
                    }
                    builds(&mut stream, [done, expected, 0, failed]).await?;
                }
                Request::default()
                    .number(STDERR_STOP_ACTIVITY)
                    .number(BUILDS)
                    .write(&mut stream)
                    .await?;
                if let Some(message) = refusal {
                    refuse(&mut stream, &message).await?;
                    continue;
                }
                let mut answer = Request::default()
                    .number(STDERR_LAST)
                    .number(results.len() as u64);
                for (output, (status, message)) in results {
                    answer = answer
                        .bytes(output)
                        .number(status as u64)
                        .bytes(message)
                        .number(1)
                        .number(0)
                        .number(0)
                        .number(0)
                        .number(0)
                        .number(0)
                        .number(0);
                }
                answer.write(&mut stream).await?;
            }
            op => {
                refuse(&mut stream, &format!("operation {op} is not served")).await?;
                return Ok(());
            }
        }
    }
}

/// Reads a framed stream to its end.
async fn frames(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let mut read = Vec::new();
    loop {
        let len = wire::number(reader).await?;
        if len == 0 {
            return Ok(read);
        }
        let start = read.len();
        read.resize(
            start
                + usize::try_from(len)
                    .map_err(io::Error::other)
                    .map_err(Error::Daemon)?,
            0,
        );
        reader
            .read_exact(&mut read[start..])
            .await
            .map_err(Error::Daemon)?;
    }
}

/// The id of the `Builds` activity of each build the store runs.
const BUILDS: u64 = 1;

/// Writes the progress of the `Builds` activity, `[done, expected, running, failed]`, as nix's
/// daemon reports it to a client.
async fn builds(stream: &mut (impl AsyncWrite + Unpin), progress: [u64; 4]) -> Result<()> {
    let mut frames = Request::default()
        .number(STDERR_RESULT)
        .number(BUILDS)
        .number(ResultType::Progress as u64)
        .number(progress.len() as u64);
    for field in progress {
        frames = frames.number(0).number(field);
    }
    frames.write(stream).await
}

/// Writes `text` as a line of the build log, a result of the `Builds` activity.
async fn line(stream: &mut (impl AsyncWrite + Unpin), text: &str) -> Result<()> {
    Request::default()
        .number(STDERR_RESULT)
        .number(BUILDS)
        .number(ResultType::BuildLogLine as u64)
        .number(1)
        .number(1)
        .bytes(text)
        .write(stream)
        .await
}

/// Ends an operation refused with `message`, as nix's daemon writes an error.
async fn refuse(writer: &mut (impl AsyncWrite + Unpin), message: &str) -> Result<()> {
    Request::default()
        .number(STDERR_ERROR)
        .bytes("Error")
        .number(0)
        .bytes("Error")
        .bytes(message)
        .number(0)
        .number(0)
        .write(writer)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::copy;
    use crate::{Building, Builds, Daemon, System};

    // A derivation copied to another store builds there to the output it names, its `Builds`
    // progress reported from none to one built; a failing build reports its error and one failed.
    #[tokio::test]
    async fn derivation_copied_to_another_store_builds_there() {
        let dir = tempfile::tempdir().expect("a directory");
        let (from, to) = (
            Store::serve(&dir.path().join("from")),
            Store::serve(&dir.path().join("to")),
        );
        let derivation: Derivation<System> = from.derivation("system", Ok("built".to_owned()));
        let mut source = Daemon::connect(from.socket()).await.expect("the source");
        let mut target = Daemon::connect(to.socket()).await.expect("the target");
        for path_info in derivation
            .drv_path()
            .closure(&mut source)
            .await
            .expect("the closure")
        {
            copy(&mut source, &mut target, &path_info).await;
        }
        assert_eq!(to.added(), [derivation.drv_path().clone()]);
        let link = dir.path().join("result");
        let mut reported = Vec::new();
        let system = derivation
            .build(&mut target, &link, |building| {
                if let Building::Progress(builds) = building {
                    reported.push(builds);
                }
            })
            .await
            .expect("the build");
        let builds = |done, failed| Builds {
            done,
            expected: 1,
            running: 0,
            failed,
        };
        assert_eq!(reported, [builds(0, 0), builds(1, 0)]);
        assert_eq!(system.store_path(), derivation.out_path());
        assert_eq!(to.built(), [derivation.out_path().clone()]);
        assert_eq!(
            to.contents(derivation.out_path()).as_deref(),
            Some(&b"built"[..])
        );
        assert!(derivation.built(&mut target).await.expect("a query"));

        let failing: Derivation<System> = to.derivation("failing", Err("exit 1".to_owned()));
        let mut reported = Vec::new();
        let failed = failing
            .build(&mut target, &link, |building| {
                if let Building::Progress(builds) = building {
                    reported.push(builds);
                }
            })
            .await;
        assert_eq!(reported.last(), Some(&builds(0, 1)));
        assert!(
            matches!(&failed, Err(Error::Build { message }) if message.contains("exit 1")),
            "{failed:?}"
        );
        assert!(
            target
                .query_path_info(failing.out_path())
                .await
                .expect("the connection kept")
                .is_none()
        );
    }
}
