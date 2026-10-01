//! Commit assembly against stock git: `tests/commit/signed.toml` holds the commit git and
//! ssh-keygen made of `tests/commit/tree/` under the known-answer root's key, once, offline, and
//! `Repository::commit` reproduces it byte for byte. What belmont publishes is what stock git
//! writes and verifies.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use identity::{Root, Seed};
use lock::{ObjectId, Repository};
use serde::Deserialize;

/// The known-answer root: the bytes 0 to 31.
const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The fixture git produced.
#[derive(Deserialize)]
struct Signed {
    date: String,
    tree: String,
    commit: String,
    object: String,
}

fn here() -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "commit"]
        .iter()
        .collect()
}

/// Copies `from` into `to`, keeping links as links and each file's mode.
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("a directory");
    for entry in fs::read_dir(from).expect("a directory") {
        let entry = entry.expect("an entry");
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().expect("a file type");
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&path).expect("a link"), &target)
                .expect("a link");
        } else if kind.is_dir() {
            copy(&path, &target);
        } else {
            fs::copy(&path, &target).expect("a copy");
        }
    }
}

#[test]
fn commit_is_byte_for_byte_what_git_writes() {
    let signed: Signed =
        toml::from_str(&fs::read_to_string(here().join("signed.toml")).expect("the fixture"))
            .expect("the fixture's grammar");

    let dir = tempfile::tempdir().expect("a directory");
    copy(&here().join("tree"), dir.path());
    fs::write(dir.path().join("ignored.txt"), "ignored\n").expect("an ignored file");
    fs::create_dir_all(dir.path().join("build")).expect("an ignored directory");
    fs::write(dir.path().join("build/out.o"), "o\n").expect("an ignored file");
    fs::create_dir_all(dir.path().join("empty")).expect("an empty directory");
    gix::init(dir.path()).expect("a repository");
    let config = dir.path().join(".git/config");
    let mut text = fs::read_to_string(&config).expect("the config");
    write!(
        text,
        "[user]\n\tname = operator\n\temail = operator@belmont\n\
         [gitoxide \"commit\"]\n\tauthorDate = {date}\n\tcommitterDate = {date}\n",
        date = signed.date
    )
    .expect("a String takes every write");
    fs::write(&config, text).expect("the config");

    let seed = tempfile::tempdir().expect("a directory");
    fs::write(seed.path().join("root.seed"), ROOT).expect("the root seed file");
    let root = Seed::<Root>::load(seed.path().join("root.seed")).expect("the root");

    let id = Repository::discover(dir.path())
        .expect("the repository")
        .commit(&root, "lock")
        .expect("the commit");
    let repo = gix::open(dir.path()).expect("the repository");
    let commit = repo.find_commit(id).expect("the commit");
    assert_eq!(
        commit.tree_id().expect("its tree").to_string(),
        signed.tree,
        "the tree differs from git's `git add -A`"
    );
    assert_eq!(
        String::from_utf8(commit.data.clone()).expect("a text object"),
        signed.object
    );
    assert_eq!(id, signed.commit.parse::<ObjectId>().expect("an object id"));
    Repository::discover(dir.path())
        .expect("the repository")
        .verify(id, root.id(), None)
        .expect("the commit verifies");
}
