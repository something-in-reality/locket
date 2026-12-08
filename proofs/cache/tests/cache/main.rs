//! nix publishing to and substituting from a binary cache served in the test process, each rule
//! a test.
//!
//! nix is the dev shell's, run with its configuration, caches, stores and temporary files in a
//! directory of each test's, and no substituter but those a command names. What nix sent and how
//! it ended print with `--nocapture`:
//!
//! ```sh
//! nix/cg test --manifest-path proofs/cache/Cargo.toml -- --nocapture
//! ```
//!
//! The snapshots are rewritten with `UPDATE_EXPECT=1` and `CARGO_WORKSPACE_DIR` set to
//! `proofs/cache`, which the root's `.cargo/config.toml` otherwise sets to the root.

mod publish;
mod substitute;
mod surface;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use cache::{Cache, Narinfo, Request};
use hyper::Method;
use tokio::process::{Child, Command};

/// Three derivations in a chain of references, `c` referring to `b` and `b` to `a`, and `large`,
/// whose output is a file of 4 MiB.
const CLOSURE: &str = r#"
let
  link = name: text: derivation {
    inherit name;
    system = builtins.currentSystem;
    builder = "/bin/sh";
    args = [ "-c" "echo ${text} > $out" ];
  };
in rec {
  a = link "a" "a";
  b = link "b" "${a}";
  c = link "c" "${b}";
  large = derivation {
    name = "large";
    system = builtins.currentSystem;
    builder = "/bin/sh";
    args = [ "-c" "s=x; for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22; do s=$s$s; done; echo $s > $out" ];
  };
}
"#;

/// How a nix process ended.
#[derive(Debug)]
struct Ran {
    success: bool,
    stdout: String,
    stderr: String,
}

/// One nix: its configuration, caches, store and temporary files in a directory of its own.
#[derive(Debug)]
struct Nix {
    directory: tempfile::TempDir,
}

impl Nix {
    /// Returns a nix with an empty store, and a `nix.conf` that names no substituter.
    fn new() -> Nix {
        let directory = tempfile::tempdir().expect("a directory");
        for name in [
            "conf", "home", "cache", "config", "data", "state", "tmp", "store",
        ] {
            std::fs::create_dir(directory.path().join(name)).expect("a directory");
        }
        std::fs::write(directory.path().join("conf/nix.conf"), "substituters =\n")
            .expect("nix.conf");
        std::fs::write(directory.path().join("closure.nix"), CLOSURE).expect("closure.nix");
        Nix { directory }
    }

    /// Returns the path `name` of its directory.
    fn path(&self, name: &str) -> String {
        self.directory.path().join(name).display().to_string()
    }

    /// Returns its store: a local store rooted in its directory.
    fn store(&self) -> String {
        self.path("store")
    }

    /// Returns its daemon's socket.
    fn socket(&self) -> String {
        self.path("socket")
    }

    /// Returns `nix <args>` with its configuration, caches and temporary files.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("nix");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("NIX_CONF_DIR", self.path("conf"))
            .env("NIX_DAEMON_SOCKET_PATH", self.socket())
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("TMPDIR", self.path("tmp"))
            .args(["--extra-experimental-features", "nix-command flakes"])
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    /// Runs `nix <args>`, and prints it and how it ended.
    async fn run(&self, args: &[&str]) -> Ran {
        let output = tokio::time::timeout(Duration::from_secs(300), self.command(args).output())
            .await
            .expect("nix ends in time")
            .expect("nix runs");
        let ran = Ran {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        println!(
            "$ nix {}\n{}\n{}{}",
            args.join(" "),
            output.status,
            ran.stdout,
            ran.stderr
        );
        ran
    }

    /// Builds `attribute` of `closure.nix` in its store, and returns its output's path.
    async fn build(&self, attribute: &str) -> String {
        let (store, file) = (self.store(), self.path("closure.nix"));
        let ran = self
            .run(&[
                "build",
                "--store",
                &store,
                "--impure",
                "--no-link",
                "--print-out-paths",
                "--file",
                &file,
                attribute,
            ])
            .await;
        assert!(ran.success, "`{attribute}` builds");
        ran.stdout.trim().to_owned()
    }

    /// Starts its daemon on its store, with `options` as its configuration's.
    async fn daemon(&self, options: &[(&str, &str)]) -> Child {
        let store = self.store();
        let mut args = vec!["daemon", "--store", &store];
        for (name, value) in options {
            args.extend(["--option", name, value]);
        }
        let child = self.command(&args).spawn().expect("the daemon starts");
        let socket = PathBuf::from(self.socket());
        tokio::time::timeout(Duration::from_secs(30), async {
            while !socket.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the daemon listens");
        child
    }

    /// Empties its cache of narinfos, which nix keeps under `XDG_CACHE_HOME`.
    fn forget(&self) {
        let cache = self.directory.path().join("cache");
        std::fs::remove_dir_all(&cache).expect("the cache is removed");
        std::fs::create_dir(&cache).expect("a directory");
    }

    /// Returns the bytes of the file `path` in its store.
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(format!("{}{path}", self.store())).ok()
    }
}

/// A store holding the closure: `c`, `b`, `a` and `large`, built by its nix.
#[derive(Debug)]
struct Source {
    nix: Nix,
    a: String,
    b: String,
    c: String,
    large: String,
}

impl Source {
    /// Builds the closure in a new store.
    async fn build() -> Source {
        let nix = Nix::new();
        let c = nix.build("c").await;
        let b = nix.build("b").await;
        let a = nix.build("a").await;
        let large = nix.build("large").await;
        Source {
            nix,
            a,
            b,
            c,
            large,
        }
    }

    /// Copies `paths` with their closures to `url`.
    async fn copy(&self, url: &str, paths: &[&str]) -> Ran {
        let store = self.nix.store();
        let mut args = vec!["copy", "--store", &store, "--to", url];
        args.extend(paths);
        self.nix.run(&args).await
    }

    /// Returns each path's hash labelled with its name, and the NAR's and the deriver's hash of
    /// each narinfo `cache` holds labelled with the name of its path.
    fn labels(&self, cache: &Cache) -> Vec<(String, String)> {
        let names = [
            (&self.a, "a"),
            (&self.b, "b"),
            (&self.c, "c"),
            (&self.large, "large"),
        ];
        let mut labels: Vec<(String, String)> = names
            .iter()
            .map(|(path, name)| (hash(path), format!("<{name}>")))
            .collect();
        for text in cache.narinfos().values() {
            let narinfo = text.parse::<Narinfo>().expect("a narinfo");
            let name = names
                .iter()
                .find(|(path, _)| hash(path) == narinfo.hash)
                .map_or("?", |(_, name)| name);
            let nar = narinfo.nar.split('.').next().unwrap_or_default().to_owned();
            labels.push((nar, format!("<nar of {name}>")));
            if let Some((_, deriver)) = Narinfo::fields(text).find(|(key, _)| *key == "Deriver") {
                labels.push((hash(deriver), format!("<drv of {name}>")));
            }
        }
        labels
    }
}

/// Returns the step of nix's a request belongs to: the cache's info, a narinfo read, a NAR read
/// or checked, a NAR written, then a narinfo written.
fn step(request: &Request) -> u8 {
    let narinfo = request.target.ends_with(".narinfo");
    match (&request.method, narinfo) {
        _ if request.target == "/nix-cache-info" => 0,
        (&Method::GET | &Method::HEAD, true) => 1,
        (&Method::GET | &Method::HEAD, false) => 2,
        (&Method::PUT, false) => 3,
        _ => 4,
    }
}

/// Returns where the one request `method target` is among `requests`.
fn position(requests: &[Request], method: &Method, target: &str) -> usize {
    let at: Vec<usize> = requests
        .iter()
        .enumerate()
        .filter(|(_, request)| request.method == *method && request.target == target)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(at.len(), 1, "one {method} {target}");
    at[0]
}

/// Returns the hash part of a store path.
fn hash(path: &str) -> String {
    path.trim_start_matches("/nix/store/")
        .split('-')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Writes `requests` one a line, each hash replaced by its label, ordered by [`step`] and by
/// line within a step: nix makes the requests of one step concurrently. Prints them first in the
/// order they were answered.
fn render(requests: &[Request], labels: &[(String, String)]) -> String {
    let label = |request: &Request| {
        let mut line = request.to_string();
        for (hash, label) in labels {
            line = line.replace(hash, label);
        }
        line
    };
    let mut lines: Vec<(u8, String)> = Vec::new();
    for request in requests {
        let line = label(request);
        println!("answered: {line}");
        lines.push((step(request), line));
    }
    lines.sort();
    let mut rendered = String::new();
    for (_, line) in lines {
        writeln!(rendered, "{line}").expect("a string");
    }
    rendered
}
