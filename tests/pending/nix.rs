//! `nix` and the store's operations, each test named as the rule it states.
//!
//! `builder` is the store host and the first builder of its platform, and `host` the host whose
//! system it makes; `log`, `blob` and the test's own component run on both, and `nix` on
//! `builder`. Its programs are the stand-in [`Store`]: a store that holds a set of paths, a build
//! that makes [`OUT`] or fails as nix does, and the roots it is told of. The store's own
//! operations run the real `nix-store` of the dev shell, as `nix-store`'s commands state them,
//! each on a store of its own with no substituter. `nix` is declared with the memory and grants
//! its `component.toml` states; it is built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

mod common;

use std::collections::BTreeSet;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{TEST, granted, once, place, source, within, worlds};
use kernel::Command;
use kernel::test::{Locket, Output};
use nix_store::store::{NIX_STORE, nix_store};
use schema::Event as _;
use schema::declaration::{Built, Signed, Use, World};
use schema::nix::{Build, BuildStage, Derivation, StorePath};
use tokio::io::AsyncWriteExt as _;

/// The store host and builder.
const BUILDER: &str = "builder";

/// The host whose system the builder makes.
const HOST: &str = "host";

/// The hosts.
const HOSTS: [&str; 2] = [BUILDER, HOST];

/// The builder's component.
const NIX: &str = "nix";

/// The derivation of [`HOST`]'s system.
const DRV: &str = "/nix/store/dddddddddddddddddddddddddddddddd-nixos-system-host.drv";

/// The system the stand-in builds it to.
const OUT: &str = "/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-nixos-system-host";

/// The line of nix's log the stand-in's failed build ends with.
const FAILED: &str = "error: builder for '/nix/store/dddddddddddddddddddddddddddddddd-nixos-system-host.drv' failed with exit code 1";

/// The derivations the tests build with the real nix: `c` refers to `b` and `b` to `a`.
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
}
"#;

/// The builder's stand-in store, which its `nix` and `nix-store` reach. Clones share it.
#[derive(Debug, Clone, Default)]
struct Store(Arc<Mutex<Held>>);

/// What a stand-in store holds, and what it was told.
#[derive(Debug, Default)]
struct Held {
    /// The paths it holds.
    paths: BTreeSet<String>,
    /// Whether each build fails.
    fails: bool,
    /// Each command, its program first.
    commands: Vec<Vec<String>>,
}

impl Store {
    /// Returns a store that holds `paths`, whose builds fail where `fails`.
    fn new(paths: &[&str], fails: bool) -> Store {
        let held = Held {
            paths: paths.iter().map(|&path| path.to_owned()).collect(),
            fails,
            commands: Vec::new(),
        };
        Store(Arc::new(Mutex::new(held)))
    }

    /// Runs `command` as nix does on this store.
    fn run(&self, command: &Command) -> Output {
        let mut held = self.0.lock().expect("the store");
        let words: Vec<&str> = command.arguments.iter().map(String::as_str).collect();
        let mut recorded = vec![command.program.clone()];
        recorded.extend(command.arguments.iter().cloned());
        held.commands.push(recorded);
        let flag = |flag: &str| words.contains(&flag);
        let paths = || words.iter().filter(|word| word.starts_with("/nix/store/"));
        let ok = |stdout: String| Output {
            stdout: stdout.into_bytes(),
            ..Output::default()
        };
        match command.program.as_str() {
            "nix" if flag("build") && held.fails => Output {
                stderr: format!(r#"@nix {{"action":"msg","level":0,"msg":"{FAILED}"}}"#).into(),
                status: 1,
                ..Output::default()
            },
            "nix" if flag("build") => {
                held.paths.insert(OUT.to_owned());
                ok(String::new())
            }
            "nix-store" if flag("--print-invalid") => {
                let invalid = paths().filter(|path| !held.paths.contains(**path));
                ok(invalid.map(|path| format!("{path}\n")).collect())
            }
            _ => ok(String::new()),
        }
    }

    /// Returns how many commands named each of `words`.
    fn count(&self, words: &[&str]) -> usize {
        let held = self.0.lock().expect("the store");
        let named = |command: &&Vec<String>| {
            words
                .iter()
                .all(|word| command.iter().any(|argument| argument == word))
        };
        held.commands.iter().filter(named).count()
    }
}

/// A test locket running `nix` on [`BUILDER`].
type Test = common::Test;

/// Returns the running test locket with `nix` on [`BUILDER`] as its `component.toml` states it,
/// whose programs are `store`'s.
async fn built(store: &Store) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let mut builder = Locket::builder().seed(13);
    for host in HOSTS {
        builder = builder.host(host);
    }
    for program in ["nix", NIX_STORE] {
        let store = store.clone();
        builder = builder.program(program, move |command, _| {
            std::future::ready(store.run(&command))
        });
    }
    let builder = builder
        .stores(&[BUILDER])
        .builders(&[BUILDER])
        .principal(TEST, &HOSTS, World::default())
        .edit(TEST, |test| {
            test.grants.topics = granted(&[
                (Signed::TOPIC, &[Use::Read, Use::Produce]),
                (Build::TOPIC, &[Use::Read]),
            ]);
        });
    let locket = place(builder, NIX, &source(NIX), &[BUILDER], &[])
        .build()
        .await;
    within(60, locket.running()).await;
    Test::new(locket, directory, ())
}

impl Test {
    /// States [`OUT`], made by [`DRV`] on the builder's platform, as [`HOST`]'s system at the
    /// next serial, and publishes the declaration signed.
    async fn state(&mut self) {
        self.declare(|declaration| {
            let platform = declaration.hosts[BUILDER].platform;
            let host = declaration.hosts.get_mut(HOST).expect("the host");
            host.system = Some(Built {
                path: StorePath(OUT.into()),
                derivation: Derivation {
                    path: StorePath(DRV.into()),
                    platform,
                },
            });
        });
        self.publish(&self.signed()).await;
    }

    /// Returns the newest build of [`DRV`].
    async fn build(&self) -> Option<Build> {
        let value = self.newest(&Build::TOPIC, DRV).await?;
        Some(schema::decode(&value).expect("a build"))
    }

    /// Returns the newest build of [`DRV`] once one of the declaration's serial has ended.
    async fn ended(&self) -> Build {
        let serial = self.declaration.serial;
        let ended = |build: &Option<Build>| matches!(build, Some(Build { serial: of, stage: BuildStage::Done(_), .. }) if *of == serial);
        once(|| self.build(), ended).await.expect("a build")
    }

    /// Returns every build of [`DRV`], in order.
    async fn builds(&self) -> Vec<Build> {
        let events = self.events(&Build::TOPIC).await;
        let of = events.into_iter().filter(|event| event.key == DRV);
        let decode = |value: Vec<u8>| schema::decode(&value).expect("a build");
        of.filter_map(|event| event.value).map(decode).collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_builder_of_a_platform_makes_what_the_declaration_states_once_roots_it_and_publishes_it_built_for_its_serial()
 {
    let store = Store::new(&[], false);
    let mut test = built(&store).await;
    test.state().await;
    let build = test.ended().await;
    assert_eq!(build.stage, BuildStage::Done(Ok(())));
    let realised = format!("{DRV}^*");
    assert_eq!(store.count(&["nix", "build", &realised]), 1);
    let root = format!("/nix/var/nix/gcroots/locket/built-{}", "b".repeat(32));
    assert!(store.count(&["--add-root", &root, OUT]) > 0, "it is rooted");
    let stages: Vec<BuildStage> = test
        .builds()
        .await
        .into_iter()
        .map(|build| build.stage)
        .collect();
    assert_eq!(stages, [BuildStage::Building, BuildStage::Done(Ok(()))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_fails_is_published_with_nix_s_last_lines_and_begun_again_at_the_next_serial_alone()
 {
    let store = Store::new(&[], true);
    let mut test = built(&store).await;
    test.state().await;
    let build = test.ended().await;
    assert_eq!(build.stage, BuildStage::Done(Err(FAILED.into())));
    test.publish(&test.signed()).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(store.count(&["nix", "build"]), 1);
    assert_eq!(store.count(&["--add-root"]), 0);
    test.state().await;
    let again = test.ended().await;
    assert_eq!(again.serial, build.serial + 1);
    assert_eq!(store.count(&["nix", "build"]), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_the_builder_holds_is_rooted_and_not_built() {
    let store = Store::new(&[OUT], false);
    let mut test = built(&store).await;
    test.state().await;
    let rooted = {
        let store = store.clone();
        move || std::future::ready(store.count(&["--add-root", OUT]))
    };
    once(rooted, |rooted| *rooted > 0).await;
    assert_eq!(store.count(&["nix", "build"]), 0);
    assert!(test.builds().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    worlds(&[(NIX, source(NIX))]).await;
}

/// How a run of the real nix ended.
#[derive(Debug)]
struct Ran {
    success: bool,
    stdout: Vec<u8>,
    stderr: String,
}

/// The real nix: its configuration, caches, store and temporary files in a directory of its own,
/// and no substituter.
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

    /// Runs `program` with `arguments` on its store, fed `stdin`, and prints it and how it
    /// ended.
    async fn run(&self, program: &str, arguments: &[String], stdin: &[u8]) -> Ran {
        let mut process = tokio::process::Command::new(program);
        process
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("NIX_CONF_DIR", self.path("conf"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("TMPDIR", self.path("tmp"))
            .args(arguments)
            .args(["--store", &self.path("store")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = process.spawn().expect("nix starts");
        let mut input = child.stdin.take().expect("its standard input");
        let stdin = stdin.to_vec();
        let fed = tokio::spawn(async move {
            drop(input.write_all(&stdin).await);
        });
        let output = within(300, child.wait_with_output())
            .await
            .expect("nix runs");
        drop(fed.await);
        let ran = Ran {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        println!(
            "$ {} {}\n{}\n{}",
            program,
            arguments.join(" "),
            output.status,
            ran.stderr
        );
        ran
    }

    /// Runs `nix-store` with `arguments` on its store, fed `stdin`.
    async fn store(&self, arguments: &[&str], stdin: &[u8]) -> Ran {
        let arguments = arguments.iter().map(|&argument| argument.to_owned());
        let command = nix_store(arguments);
        self.run(&command.program, &command.arguments, stdin).await
    }

    /// Builds `attribute` of `closure.nix`, and returns its output's path.
    async fn build(&self, attribute: &str) -> StorePath {
        let file = self.path("closure.nix");
        let arguments = [
            "build",
            "--impure",
            "--no-link",
            "--print-out-paths",
            "--file",
            &file,
            attribute,
        ];
        let arguments = arguments.iter().map(|&argument| argument.to_owned());
        let command = nix_store::proc::nix(arguments);
        let ran = self.run(&command.program, &command.arguments, &[]).await;
        assert!(ran.success, "`{attribute}` builds");
        String::from_utf8_lossy(&ran.stdout)
            .trim()
            .parse()
            .expect("a store path")
    }

    /// Returns those of `paths` its store does not hold.
    async fn missing(&self, paths: &[&str]) -> Vec<StorePath> {
        let words = ["--check-validity", "--print-invalid"]
            .into_iter()
            .chain(paths.iter().copied());
        let ran = self.store(&words.collect::<Vec<_>>(), &[]).await;
        assert!(ran.success, "the store answers");
        nix_store::store::paths(&ran.stdout).expect("store paths")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closure_one_store_exports_is_imported_whole_by_another_each_path_after_its_references() {
    let (source, target) = (Nix::new(), Nix::new());
    let c = source.build("c").await;
    let requisites = source.store(&["--query", "--requisites", &c.0], &[]).await;
    let closure = nix_store::store::paths(&requisites.stdout).expect("store paths");
    assert_eq!(closure.len(), 3);
    let paths: Vec<&str> = closure.iter().rev().map(|path| path.0.as_str()).collect();
    let exported = source
        .store(&[&["--export"], paths.as_slice()].concat(), &[])
        .await;
    assert!(exported.success);
    let all: Vec<&str> = closure.iter().map(|path| path.0.as_str()).collect();
    assert_eq!(target.missing(&all).await.len(), 3);
    assert!(target.store(&["--import"], &exported.stdout).await.success);
    assert_eq!(target.missing(&all).await, []);
    assert!(
        target.store(&["--import"], &exported.stdout).await.success,
        "again, it adds nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_of_a_path_whose_references_the_store_lacks_is_refused() {
    let (source, target) = (Nix::new(), Nix::new());
    let c = source.build("c").await;
    let exported = source.store(&["--export", &c.0], &[]).await;
    assert!(exported.success);
    assert!(!target.store(&["--import"], &exported.stdout).await.success);
    assert_eq!(target.missing(&[&c.0]).await, [c]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_substitution_passes_over_a_path_no_substituter_holds() {
    let (source, target) = (Nix::new(), Nix::new());
    let c = source.build("c").await;
    let ran = target
        .store(&["--realise", "--ignore-unknown", &c.0], &[])
        .await;
    assert!(ran.success, "{}", ran.stderr);
    assert_eq!(target.missing(&[&c.0]).await, [c]);
}
