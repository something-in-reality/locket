//! The cycle's behaviour, in process: an operator authors the fixture cluster under a generated
//! root and commits it; the builder accepts the commit only signed by that root and descending
//! from the commit last deployed, adds the commit's tree to a store in a temporary directory
//! through `nix daemon --stdio`, reads the same declaration back from it, and follows its lock to
//! the belmont commit it pins.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use identity::{Root, Seed};
use lock::{Declaration, Error, Intake, Manifest, Nixpkgs, ObjectId, Repository};
use nix::{Daemon, Tree};
use tokio::process::Command;

/// The fixture's intakes and their plaintexts.
const INTAKES: [(&str, &[u8]); 2] = [
    (
        "settings/tuning/root/var/lib/secrets/token.secret",
        b"a token for every host\n",
    ),
    (
        "users/dyl/home/.config/git/credentials.secret",
        b"https://dyl:hunter2@github.com\n",
    ),
];

fn fixture() -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixture"]
        .iter()
        .collect()
}

fn nixpkgs() -> Nixpkgs {
    Nixpkgs {
        branch: "nixos-unstable".into(),
        revision: "3ec636362e1816bc2f0888fa0fa2c69f1bc9e504"
            .parse()
            .expect("an object id"),
        hash: "sha256-rZLrzrC6i+jnTAlvPZHogKDulY7WWDEv9hJeHieO7Zw="
            .parse()
            .expect("a NAR hash"),
    }
}

/// Copies the fixture's declaration and tree, and nothing authoring writes, into `to`.
fn copy_declared(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).expect("a directory") {
        let path = entry.expect("an entry").path();
        let target = to.join(path.file_name().expect("a name"));
        let name = path.to_string_lossy();
        if name.ends_with(".secret") || name.ends_with("cluster.lock") || name.ends_with("secrets")
        {
            continue;
        }
        if path.is_dir() {
            fs::create_dir_all(&target).expect("a directory");
            copy_declared(&path, &target);
        } else {
            fs::copy(&path, &target).expect("a copy");
        }
    }
}

/// An operator's checkout of the fixture, with git's identity configured.
fn checkout() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a directory");
    copy_declared(&fixture(), dir.path());
    gix::init(dir.path()).expect("a repository");
    let config = dir.path().join(".git/config");
    let mut text = fs::read_to_string(&config).expect("the config");
    text.push_str("[user]\n\tname = operator\n\temail = operator@belmont\n");
    fs::write(&config, text).expect("the config");
    dir
}

/// Seals the intakes and locks the cluster in `dir` under `root`, pinning `belmont`.
fn author(root: &Seed<Root>, dir: &Path, belmont: ObjectId) -> Declaration {
    let repository = Repository::discover(dir).expect("the repository");
    let workdir = repository.workdir().expect("a working tree");
    for (source, plaintext) in INTAKES {
        source
            .parse::<Intake>()
            .expect("an intake's source")
            .write(root, workdir, plaintext)
            .expect("an intake");
    }
    Manifest::open(dir.join("clusters/dev"))
        .expect("the manifest")
        .lock(root, belmont, nixpkgs())
        .expect("the lock")
}

/// A bare belmont repository holding one commit, and that commit.
fn belmont() -> (tempfile::TempDir, Repository, ObjectId) {
    let dir = tempfile::tempdir().expect("a directory");
    let repository = Repository::init_bare(dir.path()).expect("a repository");
    let repo = gix::open_opts(
        dir.path(),
        gix::open::Options::isolated()
            .config_overrides(["user.name=belmont", "user.email=belmont@belmont"]),
    )
    .expect("the repository");
    let tree = ObjectId::empty_tree(repo.object_hash());
    let commit = repo
        .commit("refs/heads/main", "belmont", tree, None::<ObjectId>)
        .expect("a commit")
        .detach();
    (dir, repository, commit)
}

#[tokio::test]
async fn committed_cluster_verifies_and_reads_back_as_authored() {
    let root = Seed::<Root>::generate();
    let dir = checkout();
    let (_belmont_dir, belmont, pin) = belmont();
    let authored = author(&root, dir.path(), pin);
    let repository = Repository::discover(dir.path()).expect("the repository");
    let head = repository.commit(&root, "lock").expect("the commit");

    let commit = repository
        .verify(head, root.id(), None)
        .expect("the builder accepts the root's commit");
    assert_eq!(commit.id(), head);

    let store = tempfile::tempdir().expect("a directory");
    let root_dir = store.path().canonicalize().expect("the directory's path");
    let mut process = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command"])
        .args(["daemon", "--stdio", "--store"])
        .arg(&root_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("nix runs");
    let stream = tokio::io::join(
        process.stdout.take().expect("standard output is piped"),
        process.stdin.take().expect("standard input is piped"),
    );
    let mut daemon = Daemon::handshake(stream).await.expect("the handshake");
    let tree = Tree::add(
        &mut daemon,
        &commit.tree().await.expect("the commit's tree"),
    )
    .await
    .expect("the tree in the store");
    let base_name = PathBuf::from(tree.store_path())
        .file_name()
        .expect("a store path's name")
        .to_owned();
    let source = root_dir.join("nix/store").join(base_name);
    let read = Declaration::open(source.join("clusters/dev")).expect("the committed tree");
    assert_eq!(read, authored);

    // The commit's lock pins belmont, which the belmont repository holds.
    let dev = "dev".parse().expect("a name");
    let pinned = commit.belmont(&dev, &belmont).expect("the pinned commit");
    assert_eq!(pinned.id(), pin);
    let unfetched_dir = tempfile::tempdir().expect("a directory");
    let unfetched = Repository::init_bare(unfetched_dir.path()).expect("a repository");
    let refusal = commit
        .belmont(&dev, &unfetched)
        .expect_err("a repository lacking the pin");
    assert!(matches!(refusal, Error::Git(_)), "{refusal}");

    // The worktree is the commit's tree, which the root signed: committing again is the head.
    assert_eq!(repository.commit(&root, "lock").expect("the commit"), head);
}

#[test]
fn builder_refuses_a_head_that_rolls_back_or_another_signer() {
    let root = Seed::<Root>::generate();
    let dir = checkout();
    author(&root, dir.path(), ObjectId::null(gix::hash::Kind::Sha1));
    let repository = Repository::discover(dir.path()).expect("the repository");
    let first = repository.commit(&root, "lock").expect("the first commit");

    fs::write(dir.path().join("settings/tuning/root/etc/issue"), "013\n").expect("an edit");
    let second = repository
        .commit(&root, "issue")
        .expect("the second commit");
    repository
        .verify(second, root.id(), Some(first))
        .expect("the second descends from the first");
    repository
        .verify(second, root.id(), Some(second))
        .expect("a head descends from itself");

    let refusal = repository
        .verify(first, root.id(), Some(second))
        .expect_err("a rollback");
    assert!(
        matches!(refusal, Error::Ancestry { head, deployed } if head == first && deployed == second),
        "{refusal}"
    );

    let other = Seed::<Root>::generate();
    fs::write(dir.path().join("settings/tuning/root/etc/issue"), "014\n").expect("an edit");
    let foreign = repository
        .commit(&other, "issue")
        .expect("a commit by another root");
    let refusal = repository
        .verify(foreign, root.id(), Some(second))
        .expect_err("another signer");
    assert!(matches!(refusal, Error::Signature { .. }), "{refusal}");

    let repo = gix::open(dir.path()).expect("the repository");
    let tree = repo
        .find_commit(foreign)
        .expect("the commit")
        .tree_id()
        .expect("its tree");
    let unsigned = repo
        .commit("HEAD", "unsigned", tree, [foreign])
        .expect("an unsigned commit")
        .detach();
    let refusal = repository
        .verify(unsigned, root.id(), Some(second))
        .expect_err("an unsigned head");
    assert!(
        matches!(refusal, Error::Unsigned { commit } if commit == unsigned),
        "{refusal}"
    );

    // A signed commit on top of an unsigned one is a head the builder accepts.
    let signed = repository.commit(&root, "lock").expect("a signed commit");
    assert_ne!(signed, unsigned);
    repository
        .verify(signed, root.id(), Some(second))
        .expect("the signed head descends from the base");
}
