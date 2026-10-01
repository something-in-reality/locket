//! The cycle's behaviour, in process: an operator authors the fixture cluster under a generated
//! root and commits it; the builder accepts the commit only signed by that root and descending
//! from the revision last deployed, and reads the same declaration back from the commit's tree.

use std::fs;
use std::path::{Path, PathBuf};

use identity::{Root, Seed};
use lock::{Declaration, Error, Manifest, Nixpkgs, ObjectId, Repository};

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
        revision: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f"
            .parse()
            .expect("an object id"),
        hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc="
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

/// Seals the intakes and locks the cluster in `dir` under `root`.
fn author(root: &Seed<Root>, dir: &Path) -> Declaration {
    let repository = Repository::discover(dir).expect("the repository");
    for (source, plaintext) in INTAKES {
        repository
            .secret(root, source, plaintext)
            .expect("an intake");
    }
    Manifest::open(dir.join("clusters/dev"))
        .expect("the manifest")
        .lock(root, ObjectId::null(gix::hash::Kind::Sha1), nixpkgs())
        .expect("the lock")
}

/// Writes the tree of `commit` in the repository at `repository` into `into`, as a checkout does.
fn read_back(repository: &Path, commit: ObjectId, into: &Path) {
    let repo = gix::open(repository).expect("the repository");
    let tree = repo
        .find_commit(commit)
        .expect("the commit")
        .tree()
        .expect("its tree");
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse()
        .breadthfirst(&mut recorder)
        .expect("the traversal");
    for entry in recorder.records {
        if entry.mode.is_blob() {
            let path = into.join(entry.filepath.to_string());
            fs::create_dir_all(path.parent().expect("a directory")).expect("directories");
            let blob = repo.find_object(entry.oid).expect("the blob");
            fs::write(path, &blob.data).expect("the file");
        }
    }
}

#[test]
fn committed_cluster_verifies_and_reads_back_as_authored() {
    let root = Seed::<Root>::generate();
    let dir = checkout();
    let authored = author(&root, dir.path());
    let repository = Repository::discover(dir.path()).expect("the repository");
    let head = repository.commit(&root, "lock").expect("the commit");

    repository
        .verify(head, root.id(), None)
        .expect("the builder accepts the root's commit");

    let tree = tempfile::tempdir().expect("a directory");
    read_back(dir.path(), head, tree.path());
    let read = Declaration::open(tree.path().join("clusters/dev")).expect("the committed tree");
    assert_eq!(read, authored);
    for (host, _) in authored.hosts() {
        assert_eq!(
            serde_json::to_string(&read.input(host).expect("the input")).expect("JSON"),
            serde_json::to_string(&authored.input(host).expect("the input")).expect("JSON"),
        );
    }

    // The worktree is the commit's tree, which the root signed: committing again is the head.
    assert_eq!(repository.commit(&root, "lock").expect("the commit"), head);
}

#[test]
fn builder_refuses_a_head_that_rolls_back_or_another_signer() {
    let root = Seed::<Root>::generate();
    let dir = checkout();
    author(&root, dir.path());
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
        matches!(refusal, Error::Ancestry { head, base } if head == first && base == second),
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
