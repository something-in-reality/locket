//! `Remote` against a local fixture remote: a bare repository in a tempdir
//! holding the crate's fixture data repo on its default branch, reached over
//! `file://`. Both the ref listing and the nix fetcher read that url, so the
//! suite touches no network.

use std::path::{Path, PathBuf};
use std::process::Command;

use identity::Name;
use lock::{Remote, Rev};

/// The default branch the fixture remote publishes.
const MAIN: &str = "main";

/// The identity and settings the fixture's one commit is made under, so the
/// suite is independent of the git configuration around it.
const AUTHORED: [&str; 6] = [
    "-c",
    "user.name=fixture",
    "-c",
    "user.email=fixture@belmont",
    "-c",
    "commit.gpgsign=false",
];

/// A bare repository holding the fixture data repo, the remote that names it,
/// and the revision of its one commit.
fn fixture_remote() -> (tempfile::TempDir, Remote, Rev) {
    let dir = tempfile::tempdir().expect("tempdir");
    let bare = dir.path().join("data.git");
    let work = dir.path().join("work");
    copy(&fixture(), &work);

    git(&work, &["init", "-q", "-b", MAIN, "."]);
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "the fixture data repo"]);
    let rev: Rev = printed(&work, &["rev-parse", "HEAD"])
        .parse()
        .expect("the revision");

    git(dir.path(), &["init", "-q", "--bare", &display(&bare)]);
    git(
        &bare,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{MAIN}")],
    );
    git(&work, &["push", "-q", &url(&bare), MAIN]);

    let remote = Remote::new(url(&bare));
    (dir, remote, rev)
}

/// The crate's committed fixture data repo.
fn fixture() -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixture"]
        .iter()
        .collect()
}

/// The git url a local path is reached at.
fn url(path: &Path) -> String {
    format!("file://{}", display(path))
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Copies every file under `from` into `to`, keeping the layout.
fn copy(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from) {
        let entry = entry.expect("walking the fixture");
        if !entry.file_type().is_file() {
            continue;
        }
        let path = to.join(entry.path().strip_prefix(from).expect("under the fixture"));
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
        std::fs::copy(entry.path(), &path).expect("copying a fixture file");
    }
}

/// Runs git in `dir` and returns its stdout, trimmed.
fn printed(dir: &Path, args: &[&str]) -> String {
    let printed = Command::new("git")
        .args(["-C", &display(dir)])
        .args(AUTHORED)
        .args(args)
        .output()
        .expect("running git");
    assert!(
        printed.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&printed.stderr)
    );
    String::from_utf8(printed.stdout)
        .expect("git prints utf-8")
        .trim()
        .to_owned()
}

fn git(dir: &Path, args: &[&str]) {
    printed(dir, args);
}

/// The tip of the remote's default branch, listed over the wire: the probe a
/// builder repeats, and the revision its fetch is taken at.
#[test]
fn the_head_is_the_default_branchs_tip() {
    let (_dir, remote, rev) = fixture_remote();
    assert_eq!(remote.head().expect("the tip"), rev);
}

/// A url naming no repository is refused, and the refusal names the url.
#[test]
fn a_url_naming_no_repository_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = url(&dir.path().join("absent.git"));
    let err = format!("{:#}", Remote::new(&url).head().expect_err("no repository"));
    assert!(err.contains(&url), "{err}");
}

/// A fetched revision is the clusters it declares, opened over the tree the
/// fetcher content-addressed — and each one verifies through the same call a
/// working tree takes.
#[test]
fn a_fetched_revision_is_the_clusters_it_declares() {
    let (_dir, remote, rev) = fixture_remote();
    let clusters = remote.fetch(&rev).expect("the revision's clusters");
    let names: Vec<String> = clusters.iter().map(|c| c.name().to_string()).collect();
    assert_eq!(names, ["dev"]);

    let lock = clusters[0].read_lock().expect("the fetched lock verifies");
    assert_eq!(lock.repo(), "https://github.com/012-dev/fixture.git");
    let host: Name = "dev-3".parse().expect("a name");
    assert!(lock.digest(&host).is_ok());
}

/// A revision the remote does not hold is refused where it is fetched, naming
/// what nix reported.
#[test]
fn a_revision_the_remote_does_not_hold_is_refused() {
    let (_dir, remote, _rev) = fixture_remote();
    let absent: Rev = "0".repeat(40).parse().expect("a revision");
    let err = format!("{:#}", remote.fetch(&absent).expect_err("no such revision"));
    assert!(err.contains("nix flake prefetch"), "{err}");
}
