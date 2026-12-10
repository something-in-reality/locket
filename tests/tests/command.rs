//! The `locket` command on the test locket, each test named as the rule it states.
//!
//! The command runs in process as its library, on a [`Machine`] of the test's: its kernel is the
//! test locket's operator, on the locket's network in memory, under its key, with its programs and
//! vendors; its root, its state, its release and the locket's files are under a directory of the
//! test's own. The hosts the files state are kernels of the test locket that wait for a
//! declaration, each running the native components. The release is a few of the tree's
//! components, built first by `nix/gate` and read from `target/wasm32-wasip3/release`, beside
//! their `world.wit`, `deps/` and `component.toml`.
//!
//! The machine's `nix` is a stand-in: it reads the locket's files as nix does, prints each host's
//! configuration as the test sets it, and exports nothing. Every host's `nix` fails every build as
//! nix does, and its `nix-store` holds every path; a Mac's `readlink` and `launchctl` answer as a
//! Mac that runs [`DARWIN`] and runs no activation; every host's sshd echoes its standard input.
//! The vendors `cloudflare` and `google-cloud` reach are the stand-ins of [`vendors`]. The machine
//! is no host, unless a test names it as one, with programs of its own.

mod common;
mod vendors;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{copy, name, source, wasm, within};
use expect_test::expect;
use futures::FutureExt as _;
use identity::{Credential, Names, Root, Seed};
use kernel::Command as Program;
use kernel::Directories;
use kernel::test::{Locket, Output, Programs};
use locket_cli::watch::{self, Shown};
use locket_cli::{
    Address, Consent, Exit, Kernels, Machine, Operator, Refusal, Release, Within, files, ssh,
};
use log::Offset;
use manifest::{Membership, SecretFile};
use schema::Event as _;
use schema::declaration::{Declaration, Setting, Signed};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::vendors::{Cloudflare, Google, PROJECT, SERVICE_ACCOUNT_KEY};

/// The host of the log, which builds.
const EXETER: &str = "exeter";

/// The locket's name, as the test locket's keys derive by it.
const LOCKET: &str = "test";

/// The Mac a deploy brings in.
const MAC: &str = "mac";

/// The system the Mac is brought in on, which it runs.
const DARWIN: &str = "/nix/store/2c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-darwin-system-mac";

/// The derivation of a host's system, as the stand-in evaluates it.
fn derivation(host: &str) -> String {
    format!("/nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-{host}.drv")
}

/// The store path of a host's system, as the stand-in evaluates it.
fn system(host: &str) -> String {
    format!("/nix/store/3c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-{host}")
}

/// Returns `locket.toml` of the locket [`LOCKET`] with `hosts`, each `[hosts.<host>]` table's
/// body by its name.
fn locket(hosts: &[(&str, &str)]) -> String {
    let mut text = format!("[locket]\nname = \"{LOCKET}\"\n");
    for (host, body) in hosts {
        text.push_str(&format!("\n[hosts.{host}]\n{body}\n"));
    }
    text
}

/// The body of `exeter`: the host of the log and the objects, which builds, of the modules
/// `modules` and users `users`.
fn exeter(modules: &str, users: &str) -> String {
    format!(
        "platform = \"x86_64-linux\"\nroles = [\"log\", \"object\", \"builder\"]\n\
         modules = [{modules}]\nusers = [{users}]"
    )
}

/// Returns what nix evaluates of the host `host` on `platform`, which states `hostnames` and reads
/// `secrets`.
fn configuration(host: &str, platform: &str, hostnames: Value, secrets: Value) -> Value {
    json!({
        "configuration": host,
        "system": { "path": system(host), "derivation": derivation(host) },
        "platform": platform,
        "hostnames": hostnames,
        "secrets": secrets,
        "firewall": { "tcp": [], "udp": [] },
    })
}

/// What the stand-in evaluates: each host's configuration, by its name.
type Evaluation = Arc<Mutex<BTreeMap<String, Value>>>;

/// Returns the stand-in `nix` of the machine the command runs on: it prints the attribute
/// `locket` of the flake it is asked of, each locket's file as nix reads it and each host as
/// `evaluation` holds it ([`common::nix::locket`]); its `nix-store` prints each path asked of it
/// as its closure, and exports nothing.
fn operator_nix(
    evaluation: Evaluation,
) -> impl Fn(Program, Vec<u8>) -> std::future::Ready<Output> + Clone + Send + Sync + 'static {
    move |command: Program, _| {
        let arguments = &command.arguments;
        let flake = arguments
            .iter()
            .find_map(|argument| argument.split_once('#'));
        let printed = match (command.program.as_str(), flake) {
            ("nix", Some((directory, attribute))) => {
                let evaluation = evaluation.lock().expect("the evaluation");
                common::nix::locket(Path::new(directory), attribute, &evaluation)
            }
            ("nix-store", _) if arguments.first().is_some_and(|first| first == "--query") => {
                let paths = arguments
                    .iter()
                    .filter(|argument| argument.starts_with("/nix/store/"));
                paths.map(|path| format!("{path}\n")).collect()
            }
            _ => String::new(),
        };
        std::future::ready(Output {
            stdout: printed.into(),
            ..Output::default()
        })
    }
}

/// Returns the output of each host's `nix`: each build fails as nix fails it, and anything else is
/// answered with nothing.
fn nix(command: Program, _: Vec<u8>) -> std::future::Ready<Output> {
    let building =
        (command.arguments.iter()).any(|argument| argument == "build" || argument == "--realise");
    let output = if building {
        let message = format!(
            "error: builder for '{}' failed with exit code 1",
            derivation(EXETER)
        );
        let error = json!({ "action": "msg", "level": 0, "msg": message });
        Output {
            stderr: format!("@nix {error}").into(),
            status: 1,
            ..Output::default()
        }
    } else {
        Output::default()
    };
    std::future::ready(output)
}

/// Returns the output of a Mac's `readlink` and `launchctl`: the Mac runs [`DARWIN`], and its
/// activation's job has never run.
fn mac(command: Program, _: Vec<u8>) -> std::future::Ready<Output> {
    let stdout = match command.program.as_str() {
        "readlink" => format!("{DARWIN}\n{DARWIN}\n"),
        _ => "state = not running\nlast exit code = (never exited)\n".to_owned(),
    };
    std::future::ready(Output {
        stdout: stdout.into(),
        ..Output::default()
    })
}

/// Returns the output of a host's sshd: its standard input, echoed.
fn sshd(_: Program, stdin: Vec<u8>) -> std::future::Ready<Output> {
    std::future::ready(Output {
        stdout: stdin,
        ..Output::default()
    })
}

/// A test locket, the command's directory beside it, and the programs of the machine the command
/// runs on, its name and its platform.
struct Test {
    locket: Arc<Locket>,
    evaluation: Evaluation,
    cloudflare: Arc<Mutex<Cloudflare>>,
    directory: tempfile::TempDir,
    programs: Programs,
    name: String,
    system: String,
}

/// Returns the test locket of `hosts`, each waiting for a declaration, with the components
/// `release` as the command's release and every host's, and `files` as `locket.toml`; each host
/// evaluates as nix evaluates it with no hostname and no secret.
async fn built(hosts: &[&str], release: &[&str], files: &str) -> Test {
    let evaluation: Evaluation = Arc::default();
    let cloudflare = Arc::new(Mutex::new(Cloudflare::default()));
    let google = Arc::new(Mutex::new(Google::default()));
    let mut builder = Locket::builder()
        .seed(18)
        .program("nix", nix)
        .program("nix-store", |_, _| std::future::ready(Output::default()))
        .program("readlink", mac)
        .program("launchctl", mac)
        .program(&ssh_daemon(), sshd);
    for host in hosts {
        builder = builder.undeclared(host);
    }
    for name in release {
        builder = builder.component(name, wasm(name), &[]);
    }
    let account = cloudflare.clone();
    builder = builder.vendor("api.cloudflare.com", move |request| {
        let answer = account.lock().expect("the account").answer(&request);
        async move { answer }
    });
    for host in [
        "oauth2.googleapis.com",
        "compute.googleapis.com",
        "storage.googleapis.com",
    ] {
        let project = google.clone();
        builder = builder.vendor(host, move |request| {
            let answer = project.lock().expect("the project").answer(&request);
            async move { answer }
        });
    }
    let locket = Arc::new(builder.build().await);
    let programs = Programs::default();
    let operated = operator_nix(evaluation.clone());
    for program in ["nix", "nix-store"] {
        let operated = operated.clone();
        programs.insert(program, operated);
    }
    let test = Test {
        locket,
        evaluation,
        cloudflare,
        directory: tempfile::tempdir().expect("a temporary directory"),
        programs,
        name: "operator".to_owned(),
        system: "x86_64-linux".to_owned(),
    };
    for host in hosts {
        let none = json!({ "services": [], "users": {} });
        test.evaluate(host, configuration(host, "x86_64-linux", json!({}), none));
        let root = test.locket.directories(host).root;
        for directory in ["run/secrets", "nix/store", "var/log/locket"] {
            std::fs::create_dir_all(root.join(directory)).expect("the host's directory");
        }
    }
    for name in release {
        let to = test.release().components.join(name);
        std::fs::create_dir_all(&to).expect("the component's directory");
        for file in ["world.wit", manifest::Component::FILE] {
            std::fs::copy(source(name).join(file), to.join(file)).expect("the file is copied");
        }
        copy(&source(name).join("deps"), &to.join("deps"));
        std::fs::copy(wasm(name), to.join(locket_cli::release::WASM)).expect("the WebAssembly");
    }
    for directory in ["locket", "images", "nix/store"] {
        std::fs::create_dir_all(test.root().join(directory)).expect("the directory");
    }
    test.write("locket.toml", files);
    test
}

/// Returns the path of the hosts' sshd, as `ssh` runs it.
fn ssh_daemon() -> String {
    ::ssh::sshd().display().to_string()
}

impl Test {
    /// Has the stand-in print `configuration` of the host `host`.
    fn evaluate(&self, host: &str, configuration: Value) {
        let mut evaluation = self.evaluation.lock().expect("the evaluation");
        evaluation.insert(host.to_owned(), configuration);
    }

    /// Returns the command's root: a path a grant names is under it.
    fn root(&self) -> PathBuf {
        self.directory.path().join("root")
    }

    /// Returns the locket's directory.
    fn files(&self) -> PathBuf {
        self.root().join("locket")
    }

    /// Returns the release.
    fn release(&self) -> Release {
        Release {
            components: self.directory.path().join("release"),
            images: Some(self.root().join("images")),
        }
    }

    /// Returns the state directory `state` of the command's kernels.
    fn state(&self, state: &str) -> PathBuf {
        self.directory.path().join(state)
    }

    /// Writes `text` as the file `path` of the locket's directory.
    fn write(&self, path: &str, text: &str) {
        let file = self.files().join(path);
        std::fs::create_dir_all(file.parent().expect("a directory")).expect("the directory");
        std::fs::write(file, text).expect("the file");
    }

    /// Writes `text` as the membership of the machine the command runs on, where a host's
    /// system installs it under the command's root.
    fn member(&self, text: &str) {
        let file = self.root().join(Membership::PATH.trim_start_matches('/'));
        std::fs::create_dir_all(file.parent().expect("a directory")).expect("the directory");
        std::fs::write(file, text).expect("the membership");
    }

    /// Returns the key: the test locket's root seed.
    fn key(&self) -> Seed<Root> {
        Seed::<Root>::from_words(&self.locket.root().words()).expect("a seed")
    }

    /// Returns the machine the command runs on, its kernels' state in `state`.
    fn machine(&self, state: &str) -> Machine {
        let test = Arc::clone(&self.locket);
        let kernels: Kernels = Arc::new(move |_, _, _, components, directories| {
            let test = Arc::clone(&test);
            async move { Ok(test.operator(components, directories).await) }.boxed()
        });
        Machine {
            name: self.name.clone(),
            system: self.system.clone(),
            proc: Arc::new(self.programs.clone()),
            directories: Directories {
                root: self.root(),
                state: self.state(state),
            },
            release: self.release(),
            kernels,
        }
    }

    /// Returns where the command finds the locket: the files `-C` names, or where `unnamed`, the
    /// files' directory as the current one.
    fn within(&self, unnamed: bool) -> Within {
        match unnamed {
            true => Within::Current(self.files()),
            false => Within::Named(self.files()),
        }
    }

    /// Returns the operator of the locket `locket`, found as `within` finds it, its kernels'
    /// state in `state`.
    async fn operator(
        &self,
        within: &Within,
        locket: Option<&str>,
        state: &str,
    ) -> anyhow::Result<Operator> {
        let machine = self.machine(state);
        let locket = locket.map(name);
        let address = within.address(&machine, locket.as_ref()).await?;
        Ok(Operator::new(&self.key(), address, machine))
    }

    /// Runs `status` of the locket the files state, its kernels' state in `state`.
    async fn status(&self, found: &Within, state: &str) -> anyhow::Result<(Exit, String)> {
        let operator = self.operator(found, None, state).await?;
        let mut out = Vec::new();
        let exit = within(30, watch::status(&operator, Shown::default(), &mut out)).await?;
        let shown = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
        Ok((exit, shown.replace(identity::VERSION, "<version>")))
    }

    /// Runs `deploy` of the locket `locket`, or the one the files state, with `consent`, its
    /// kernels' state in `state`; returns how it ended and what it wrote, without colour.
    async fn deploy(
        &self,
        locket: Option<&str>,
        state: &str,
        consent: Consent,
    ) -> (anyhow::Result<Exit>, String) {
        let mut out = Vec::new();
        let locket = locket.map(name);
        let (root, found) = (self.key(), self.within(false));
        let deploy = locket_cli::deploy(
            &root,
            &found,
            locket.as_ref(),
            self.machine(state),
            consent,
            &mut out,
        );
        let exit = within(90, deploy).await;
        let out = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
        println!("{out}");
        (exit, out)
    }

    /// Runs `diff` of the one locket, its kernel's state in `state`.
    async fn diff(&self, state: &str) -> (anyhow::Result<Exit>, String) {
        self.deploy(None, state, Consent::Diff).await
    }

    /// Runs `deploy --yes` of the one locket, its kernel's state in `state`.
    async fn consent(&self, state: &str) -> (anyhow::Result<Exit>, String) {
        self.deploy(None, state, Consent::Yes).await
    }

    /// Returns each declaration published, as `exeter`'s kernel reads them.
    async fn published(&self) -> Vec<Declaration> {
        let log = self.locket.host(EXETER).log().clone();
        let events = log.range(&Signed::TOPIC, Offset::from(0), 4096).await;
        let events = events.expect("the log answers");
        let declaration = |event: &log::Event| {
            let signed: Signed = schema::decode(event.value.as_deref()?).ok()?;
            schema::decode(&signed.declaration).ok()
        };
        events.iter().filter_map(declaration).collect()
    }

    /// Returns the serial of the declaration `host`'s kernel applies.
    fn serial(&self, host: &str) -> Option<u64> {
        self.locket.host(host).declaration().map(|held| held.serial)
    }
}

/// Returns `error`'s refusal.
fn refusal(error: anyhow::Error) -> Refusal {
    error.downcast::<Refusal>().expect("a refusal")
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_of_a_first_deploy_shows_the_declaration_and_what_is_built_and_changes_nothing() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let (exit, shown) = test.diff("state").await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    assert!(shown.contains("+ host exeter: x86_64-linux\n"), "{shown}");
    assert!(shown.contains("+ component nix: on exeter\n"), "{shown}");
    assert!(
        shown.contains("+ topic locket:declaration@2: keeps every event\n"),
        "{shown}"
    );
    let build = format!(
        "+ build system of exeter: {} on x86_64-linux\n",
        derivation(EXETER)
    );
    assert!(shown.contains(&build), "{shown}");
    assert_eq!(test.serial(EXETER), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_of_the_files_is_shown_before_the_operator_s_kernel_starts() {
    let logless = exeter("", "").replace("\"log\", ", "");
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &logless)])).await;
    let (exit, _) = test.consent("state").await;
    let refusal = refusal(exit.expect_err("a refusal"));
    assert!(
        matches!(refusal, Refusal::Manifest(manifest::Error::NoLogs)),
        "{refusal:?}"
    );
    assert!(
        !test.state("state").exists(),
        "the operator's kernel never started"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_consent_nothing_outside_the_locket_changes() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let (exit, _) = test.deploy(None, "state", Consent::Ask).await;
    let refusal = refusal(exit.expect_err("no consent"));
    assert!(
        matches!(refusal, Refusal::Unasked | Refusal::Cancelled),
        "{refusal:?}"
    );
    assert_eq!(test.serial(EXETER), None);
}

// A first deploy states each host's system as its store path and derivation before anything is
// built, publishes serial 1 and hands it to its hosts; the build of the system fails, which ends
// the deploy failed and stands for that serial.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_deploy_publishes_serial_1_naming_each_system_and_a_failed_build_fails_it() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let (exit, shown) = test.consent("state").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed, "{shown}");
    let reason = format!("exeter: the build of {} failed", system(EXETER));
    assert!(shown.contains(&reason), "{shown}");
    let published = test.published().await;
    assert_eq!(
        published.iter().map(|held| held.serial).collect::<Vec<_>>(),
        [1]
    );
    let stated = published[0].hosts[EXETER].system.clone().expect("a system");
    assert_eq!(stated.path.0, system(EXETER));
    assert_eq!(stated.derivation.path.0, derivation(EXETER));
    assert_eq!(test.serial(EXETER), Some(1));
}

// A deploy whose declaration states what the one running states signs it again at the next
// serial where an attempt of the running serial was rejected: the serial is the attempt.
#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_declaration_whose_build_was_rejected_is_signed_again_at_the_next_serial() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let (exit, _) = test.consent("state").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    let (exit, shown) = test.consent("state").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    assert!(
        shown.contains("an attempt of serial 1 was rejected"),
        "{shown}"
    );
    let published = test.published().await;
    assert_eq!(
        published.iter().map(|held| held.serial).collect::<Vec<_>>(),
        [1, 2]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_from_a_second_state_directory_learns_the_declaration_from_a_host() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let (exit, _) = test.consent("first").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    let (exit, shown) = test.diff("second").await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    assert!(shown.contains("= 1 host unchanged\n"), "{shown}");
    assert!(!shown.contains("+ host"), "{shown}");
    let (exit, shown) = test
        .status(&test.within(false), "third")
        .await
        .expect("the status reads");
    assert_eq!(exit, Exit::Failed, "{shown}");
    assert!(shown.contains("exeter: "), "{shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_c_a_host_s_command_reaches_its_locket_by_the_host_s_membership() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let (exit, _) = test.consent("first").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    test.member(&format!("locket = \"{LOCKET}\"\nhost = \"{EXETER}\"\n"));
    let (_, shown) = test
        .status(&test.within(true), "second")
        .await
        .expect("the status reads");
    assert!(shown.contains("exeter: <version>, serial 1"), "{shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_c_a_machine_reaches_only_the_locket_it_is_a_host_of_even_among_the_files() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let within = test.within(true);
    let refused = |locket: Option<&'static str>| {
        let within = within.clone();
        let test = &test;
        async move {
            let refused = test.operator(&within, locket, "state").await;
            refusal(refused.expect_err("a refusal"))
        }
    };
    let unfound = refused(None).await;
    assert!(matches!(unfound, Refusal::Unfound), "{unfound:?}");
    test.member(&format!("locket = \"{LOCKET}\"\nhost = \"{EXETER}\"\n"));
    let foreign = refused(Some("other")).await;
    let Refusal::Foreign { named, member } = foreign else {
        panic!("expected the locket named to be foreign: {foreign:?}");
    };
    assert_eq!((named.as_str(), member.as_str()), ("other", LOCKET));
    assert!(
        !test.state("state").exists(),
        "the operator's kernel never started"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chain_s_command_acts_on_the_locket_it_names() {
    let test = built(&[EXETER], &["nix"], "").await;
    std::fs::remove_file(test.files().join("locket.toml")).expect("removed");
    test.write(
        "chain/one.toml",
        &format!("[hosts.exeter]\n{}", exeter("", "")),
    );
    test.write(
        "chain/two.toml",
        &format!("[hosts.york]\n{}", exeter("", "")),
    );
    test.evaluate(
        "york",
        configuration(
            "york",
            "x86_64-linux",
            json!({}),
            json!({ "services": [], "users": {} }),
        ),
    );
    let (exit, _) = test.diff("state").await;
    let refusal = refusal(exit.expect_err("several lockets"));
    assert!(
        matches!(refusal, Refusal::Manifest(manifest::Error::Several(_))),
        "{refusal:?}"
    );
    let (exit, shown) = test.deploy(Some("one"), "state", Consent::Diff).await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    assert!(shown.contains("+ host exeter: x86_64-linux\n"), "{shown}");
    assert!(!shown.contains("york"), "{shown}");
    assert!(test.state("state").join("one").is_dir());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_file_a_host_reads_is_a_setting_of_its_placer_sealed_to_that_host_alone() {
    let test = built(
        &[EXETER],
        &["nix", "secrets"],
        &locket(&[(EXETER, &exeter("\"base\"", "\"dyl\""))]),
    )
    .await;
    let key = test.key();
    let resend: SecretFile = "modules/base/mail/secrets/resend-key.secret"
        .parse()
        .expect("a sealed file");
    files::seal(&key, &test.files(), &resend, b"re_789").expect("sealed");
    let netrc: SecretFile = "users/dyl/secrets/netrc.secret"
        .parse()
        .expect("a sealed file");
    files::seal(&key, &test.files(), &netrc, b"machine example.org").expect("sealed");
    let secrets = json!({ "services": ["resend-key"], "users": { "dyl": ["netrc"] } });
    test.evaluate(
        EXETER,
        configuration(EXETER, "x86_64-linux", json!({}), secrets),
    );
    let (exit, _) = test.consent("state").await;
    assert_eq!(
        exit.expect("the deploy runs"),
        Exit::Failed,
        "the build fails"
    );
    let published = test.published().await;
    let settings = &published[0].components["secrets"].settings;
    let host = key.child(&name(LOCKET)).child(&name(EXETER));
    let other = key.child(&name(LOCKET)).child(&name("york"));
    let opened = |setting: &str| {
        let Setting::Sealed(sealed) = &settings[setting] else {
            panic!("the setting is sealed");
        };
        assert_eq!(sealed.keys().collect::<Vec<_>>(), [EXETER]);
        let bytes = &sealed[EXETER];
        assert!(Setting::open(&other, "secrets", setting, bytes).is_err());
        Setting::open(&host, "secrets", setting, bytes).expect("it opens on its host")
    };
    assert_eq!(opened("resend-key"), "re_789");
    assert_eq!(opened("dyl/netrc"), "machine example.org");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostname_s_record_waits_for_the_machine_its_provider_makes() {
    let edge = "platform = \"x86_64-linux\"\nroles = [\"edge\"]\nmodules = []\nusers = []\n\
                machine = { google-cloud = { account = \"PROJECT\", zone = \"us-central1-a\", machine-type = \"c4a-standard-1\" } }"
        .replace("PROJECT", PROJECT);
    let test = built(
        &[EXETER, "edge"],
        &["nix", "cloudflare", "google-cloud"],
        &locket(&[(EXETER, &exeter("", "")), ("edge", &edge)]),
    )
    .await;
    let hostnames = json!({ "www.example.org": { "ports": { "443": 8443 }, "records": [] } });
    let none = json!({ "services": [], "users": {} });
    test.evaluate(
        "edge",
        configuration("edge", "x86_64-linux", hostnames, none),
    );
    let account = json!({
        "type": "service_account",
        "client_email": format!("locket@{PROJECT}.iam.gserviceaccount.com"),
        "private_key": SERVICE_ACCOUNT_KEY,
        "token_uri": "https://oauth2.googleapis.com/token",
    });
    test.write(&format!("accounts/google-cloud/{PROJECT}.toml"), "");
    test.write("accounts/cloudflare/example.org.toml", "");
    let key = test.key();
    let token = |vendor: &str| -> SecretFile {
        format!("accounts/{vendor}/token.secret")
            .parse()
            .expect("a sealed file")
    };
    files::seal(
        &key,
        &test.files(),
        &token("google-cloud"),
        account.to_string().as_bytes(),
    )
    .expect("sealed");
    files::seal(
        &key,
        &test.files(),
        &token("cloudflare"),
        b"cloudflare-token",
    )
    .expect("sealed");
    let (exit, shown) = test.diff("state").await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged, "{shown}");
    assert!(
        shown.contains("+ cloudflare example.org: www.example.org -> edge, once it is made\n"),
        "{shown}"
    );
    assert!(shown.contains("google-cloud"), "{shown}");
    let cloudflare = test.cloudflare.lock().expect("the account");
    assert!(cloudflare.records.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_file_a_mac_reads_is_a_setting_of_secrets_on_the_mac_sealed_to_it_alone() {
    let mac =
        "platform = \"aarch64-darwin\"\nroles = [\"builder\"]\nmodules = []\nusers = [\"dyl\"]";
    let test = built(
        &[EXETER, MAC],
        &["nix", "secrets"],
        &locket(&[(EXETER, &exeter("", "")), (MAC, mac)]),
    )
    .await;
    let key = test.key();
    let netrc: SecretFile = "users/dyl/secrets/netrc.secret"
        .parse()
        .expect("a sealed file");
    files::seal(&key, &test.files(), &netrc, b"machine example.org").expect("sealed");
    let secrets = json!({ "services": [], "users": { "dyl": ["netrc"] } });
    test.evaluate(
        MAC,
        configuration(MAC, "aarch64-darwin", json!({}), secrets),
    );
    let (exit, _) = test.consent("state").await;
    assert_eq!(
        exit.expect("the deploy runs"),
        Exit::Failed,
        "the build fails"
    );
    let published = test.published().await;
    let secrets = &published[0].components["secrets"];
    assert!(secrets.runs_on(MAC), "{:?}", secrets.hosts);
    let Setting::Sealed(sealed) = &secrets.settings["dyl/netrc"] else {
        panic!("the setting is sealed");
    };
    assert_eq!(sealed.keys().collect::<Vec<_>>(), [MAC]);
    let host = key.child(&name(LOCKET)).child(&name(MAC));
    let opened = Setting::open(&host, "secrets", "dyl/netrc", &sealed[MAC]);
    assert_eq!(opened.expect("it opens on the Mac"), "machine example.org");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_on_a_mac_the_files_name_brings_it_in_there_and_states_its_system_as_any_other() {
    let body = "platform = \"aarch64-darwin\"\nroles = [\"log\", \"object\", \"builder\"]\n\
                modules = []\nusers = []";
    let mut test = built(&[MAC], &["nix", "nix-darwin"], &locket(&[(MAC, body)])).await;
    let none = json!({ "services": [], "users": {} });
    test.evaluate(MAC, configuration(MAC, "aarch64-darwin", json!({}), none));
    type Run = (Vec<String>, Vec<u8>);
    let ran: Arc<Mutex<Vec<Run>>> = Arc::default();
    for program in ["nix", "sudo"] {
        let ran = Arc::clone(&ran);
        let operated = operator_nix(test.evaluation.clone());
        test.programs
            .insert(program, move |command: Program, stdin: Vec<u8>| {
                let evaluates = command
                    .arguments
                    .iter()
                    .any(|argument| argument.contains('#'));
                if evaluates {
                    return operated(command, stdin);
                }
                let stdout = match command.program.as_str() {
                    "nix" => format!("{DARWIN}\n"),
                    _ => String::new(),
                };
                let words = std::iter::once(command.program).chain(command.arguments);
                let record = (words.collect(), stdin);
                ran.lock().expect("the record").push(record);
                std::future::ready(Output {
                    stdout: stdout.into(),
                    ..Output::default()
                })
            });
    }
    test.name = MAC.to_owned();
    test.system = "aarch64-darwin".to_owned();
    let (exit, shown) = test.consent("state").await;
    let brought: String = shown
        .lines()
        .filter(|line| {
            ["bring in", "brought in", "building its"]
                .iter()
                .any(|of| line.contains(of))
        })
        .map(|line| format!("{line}\n"))
        .collect();
    expect![[r#"
        + bring in mac: this Mac, its system built and activated here
        … mac: building its system, then activating it through sudo
        ✓ mac: brought in on <system>
    "#]]
    .assert_eq(&brought.replace(DARWIN, "<system>"));
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed, "{shown}");
    let ran = ran.lock().expect("the record").clone();
    let programs: Vec<String> = ran
        .iter()
        .map(|(words, _)| words[..2].join(" ").replace(DARWIN, "<system>"))
        .collect();
    assert_eq!(
        programs,
        [
            "nix --extra-experimental-features",
            "sudo /bin/sh",
            "sudo <system>/sw/bin/nix-env",
            "sudo <system>/activate",
        ]
    );
    let names = Names {
        locket: name(LOCKET),
        host: name(MAC),
    };
    let credential = Credential::new(&test.key(), names, None)
        .to_bytes()
        .to_vec();
    let fed: Vec<&[u8]> = ran.iter().map(|(_, stdin)| stdin.as_slice()).collect();
    assert_eq!(fed, [&[][..], &credential[..], &[], &[]]);
    let declaration = test.locket.host(MAC).declaration().expect("a declaration");
    assert_eq!(declaration.serial, 1);
    let stated = declaration.hosts[MAC].system.clone().expect("a system");
    assert_eq!(stated.derivation.path.0, derivation(MAC));
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_reaches_a_host_whose_log_does_not_answer() {
    let york = "platform = \"x86_64-linux\"\nroles = []\nmodules = []\nusers = []";
    let test = built(
        &[EXETER, "york"],
        &["nix"],
        &locket(&[(EXETER, &exeter("", "")), ("york", york)]),
    )
    .await;
    let (exit, _) = test.consent("deploy").await;
    assert_eq!(
        exit.expect("the deploy runs"),
        Exit::Failed,
        "the build fails"
    );
    assert_eq!(test.serial("york"), Some(1));
    assert!(test.locket.stop(EXETER).await, "the log's host stops");
    let operator = test
        .operator(&test.within(false), None, "ssh")
        .await
        .expect("the operator");
    let york = name("york");
    let connection = ssh::connect(&operator, &york);
    let mut connection = within(30, connection).await.expect("york is reached");
    let sent = b"a session without the log";
    within(30, connection.stream.write_all(sent))
        .await
        .expect("the input is written");
    within(30, connection.stream.shutdown())
        .await
        .expect("the input ends");
    let mut read = Vec::new();
    within(30, connection.stream.read_to_end(&mut read))
        .await
        .expect("the output ends");
    assert_eq!(read, sent);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_status_run_at_once_beside_a_diff_from_one_state_directory() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let (exit, _) = test.consent("state").await;
    assert_eq!(
        exit.expect("the deploy runs"),
        Exit::Failed,
        "the build fails"
    );
    let named = test.within(false);
    let ((diff, _), first, second) = tokio::join!(
        test.diff("state"),
        test.status(&named, "state"),
        test.status(&named, "state")
    );
    assert_eq!(diff.expect("the diff runs"), Exit::Converged);
    first.expect("the first status reads");
    second.expect("the second status reads");
}

// Each address of the operator's is its files' or a host's membership; a host's asks itself.
#[tokio::test(flavor = "multi_thread")]
async fn the_files_ask_each_host_they_state() {
    let test = built(&[EXETER], &["nix"], &locket(&[(EXETER, &exeter("", ""))])).await;
    let machine = test.machine("state");
    let address = (test.within(false).address(&machine, None).await).expect("the address");
    assert_eq!(
        address,
        Address {
            locket: name(LOCKET),
            relay: None,
            hosts: vec![name(EXETER)],
        }
    );
}
