//! Test fixtures, behind the `test-utils` feature: derivations and systems at given store paths,
//! stores prepared with nix's own programs, [`TempStore`], a store nix's daemon serves, and
//! [`Store`], an in-memory store that speaks the worker protocol.

mod store;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tempfile::TempDir;

pub use self::store::Store;
use crate::{
    Daemon, Derivation, FileSystemObject, Output, PathInfo, StorePath, System, Tree, command,
};

/// A store in a temporary directory, served by `nix daemon --stdio` over its standard streams.
#[derive(Debug)]
pub struct TempStore {
    /// The connection to the daemon serving the store.
    pub daemon: Daemon,
    root: PathBuf,
    _dir: TempDir,
}

impl TempStore {
    /// Returns a new empty store and a connection to the daemon serving it.
    ///
    /// # Panics
    ///
    /// Panics if the directory cannot be created or the daemon fails to start.
    pub async fn new() -> TempStore {
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path().canonicalize().expect("the directory's path");
        TempStore {
            daemon: Daemon::spawn(&root).await.expect("the daemon"),
            root,
            _dir: dir,
        }
    }

    /// Returns the store's root, the canonical path nix's `--store` takes.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Adds `contents` to `daemon`'s store, then a path named `referrer` of the same NAR that refers to
/// `referred`, and returns what the store records of the referrer.
///
/// # Panics
///
/// Panics if the daemon fails.
pub async fn referrer(
    daemon: &mut Daemon,
    contents: &FileSystemObject,
    referred: &StorePath,
) -> PathInfo {
    let tree = Tree::add(daemon, contents).await.expect("the contents");
    let queried = daemon.query_path_info(tree.store_path()).await;
    let contents = queried.expect("the query").expect("the contents' path");
    let mut nar = Vec::new();
    daemon
        .nar_from_path(&contents, &mut nar)
        .await
        .expect("the NAR");
    let referrer = PathInfo {
        store_path: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-referrer"
            .parse()
            .expect("a store path"),
        references: BTreeSet::from([referred.clone()]),
        ca: None,
        ..contents
    };
    let added = daemon.add_to_store_nar(&referrer, nar.as_slice()).await;
    added.expect("the referrer");
    let queried = daemon.query_path_info(&referrer.store_path).await;
    queried.expect("the query").expect("the referrer's path")
}

/// Copies the path `path_info` describes from `from`'s store to `to`'s, as its NAR.
///
/// # Panics
///
/// Panics if either daemon fails.
pub async fn copy(from: &mut Daemon, to: &mut Daemon, path_info: &PathInfo) {
    let (nar, sink) = tokio::io::simplex(1 << 16);
    let (sent, added) = tokio::join!(
        from.nar_from_path(path_info, sink),
        to.add_to_store_nar(path_info, nar)
    );
    sent.expect("the NAR sent");
    added.expect("the NAR added");
}

/// Returns the directories this machine's store holds.
///
/// # Panics
///
/// Panics if the store cannot be read.
pub fn held_directories() -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(StorePath::DIR)
        .expect("this machine's store")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.is_dir() && path.to_string_lossy().parse::<StorePath>().is_ok())
}

/// Returns the derivation of `drv_path` whose `out` output is `out_path`.
#[must_use]
pub fn derivation<T: Output>(drv_path: StorePath, out_path: StorePath) -> Derivation<T> {
    Derivation::new(drv_path, out_path)
}

/// Returns the system whose toplevel is `toplevel`.
#[must_use]
pub fn system(toplevel: StorePath) -> System {
    System::from(&derivation(toplevel.clone(), toplevel))
}

/// Instantiates `expression`, one derivation, into the store at `store` with `nix-instantiate`.
///
/// # Panics
///
/// Panics if `nix-instantiate` or `nix-store` fails.
#[must_use]
pub fn instantiate<T: Output>(store: &Path, expression: &str) -> Derivation<T> {
    let mut instantiate = Command::new("nix-instantiate");
    instantiate
        .arg("--store")
        .arg(store)
        .args(["--expr", expression]);
    let drv_path = one(&mut instantiate);
    let out_path = one(nix_store().arg("--store").arg(store).args([
        "--query",
        "--outputs",
        &drv_path.to_string(),
    ]));
    derivation(drv_path, out_path)
}

/// Returns the closure of `path` in the store at `store`, as `nix-store --query --requisites`
/// lists it.
///
/// # Panics
///
/// Panics if `nix-store` fails.
#[must_use]
pub fn requisites(store: &Path, path: &StorePath) -> BTreeSet<StorePath> {
    printed(nix_store().arg("--store").arg(store).args([
        "--query",
        "--requisites",
        &path.to_string(),
    ]))
}

/// Returns every store path the store at `store` holds, as `nix path-info --all` lists them.
///
/// # Panics
///
/// Panics if `nix` fails.
#[must_use]
pub fn held(store: &Path) -> BTreeSet<StorePath> {
    let mut nix = command::with_features(command::NIX_COMMAND);
    nix.args(["path-info", "--all", "--store"]).arg(store);
    printed(&mut nix)
}

/// Adds `path` to this machine's store with `nix-store --add`, and returns its store path.
///
/// # Panics
///
/// Panics if `nix-store` fails.
#[must_use]
pub fn add(path: &Path) -> StorePath {
    one(nix_store().arg("--add").arg(path))
}

/// Returns the `nix-store` command.
fn nix_store() -> Command {
    Command::new("nix-store")
}

/// Runs `command` and returns the one store path it prints.
fn one(command: &mut Command) -> StorePath {
    let mut printed = printed(command);
    let path = printed.pop_first().expect("a store path");
    assert!(
        printed.is_empty(),
        "{command:?} printed more than one store path"
    );
    path
}

/// Runs `command` and returns the store paths it prints, one per line.
fn printed(command: &mut Command) -> BTreeSet<StorePath> {
    let output = command.stderr(Stdio::inherit()).output().expect("runs");
    assert!(output.status.success(), "{command:?}: {}", output.status);
    String::from_utf8(output.stdout)
        .expect("utf-8")
        .lines()
        .map(|line| line.parse().expect("a store path"))
        .collect()
}
