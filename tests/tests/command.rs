//! The `locket` command on the test locket, each test named as the rule it states.
//!
//! The command runs in process as its library. Its kernel is the test locket's operator: on the
//! locket's network in memory, under its key, with its programs and vendors; its root, its state,
//! its release and the locket's files are under a directory of the test's own. The hosts the
//! files state are kernels of the test locket that wait for a declaration, each running the
//! native components. The release is a few of the tree's components, built first by `nix/gate`
//! and read from `target/wasm32-wasip3/release`, beside their `world.wit`, `deps/` and
//! `component.toml`. The program `nix` of every kernel is one stand-in: it evaluates each host's
//! configuration as the test sets it, copies nothing, and fails every build as nix does; a Mac's
//! `readlink` and `launchctl` answer as a Mac that runs [`DARWIN`] and runs no activation; every
//! host's sshd echoes its standard input. The
//! vendors `cloudflare` and `google-cloud` reach are the stand-ins of [`vendors`]. The machine the
//! command runs on is no host, unless a test names it as one, with programs of its own.

mod common;
mod vendors;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{copy, name, source, wasm, within};
use expect_test::expect;
use futures::FutureExt as _;
use identity::{Credential, Names, Root, Seed};
use kernel::Directories;
use kernel::test::{Locket, Output, Programs};
use locket_cli::files;
use locket_cli::status::Shown;
use locket_cli::{Command, Exit, Machine, Options, Refusal, Release, Within};
use log::Offset;
use manifest::{Membership, SecretFile};
use runtime::Command as Program;
use schema::Event as _;
use schema::declaration::{Declaration, Setting, Signed};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::vendors::{Cloudflare, Google, PROJECT, SERVICE_ACCOUNT_KEY};

/// The store host, which builds.
const EXETER: &str = "exeter";

/// The locket's name, as the test locket's keys derive by it.
const LOCKET: &str = "test";

/// The Mac a deploy brings in.
const MAC: &str = "mac";

/// The system the Mac is brought in on, which it runs.
const DARWIN: &str = "/nix/store/2c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-darwin-system-mac";

/// The derivation of a host's system, as the stand-in evaluates it.
fn system(host: &str) -> String {
    format!("/nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-{host}.drv")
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

/// The body of `exeter`: the store host, which builds, of the modules `modules` and users
/// `users`.
fn exeter(modules: &str, users: &str) -> String {
    format!(
        "platform = \"x86_64-linux\"\nroles = [\"store\", \"builder\"]\n\
         modules = [{modules}]\nusers = [{users}]"
    )
}

/// Returns what nix prints of a configuration of the system [`system`] of `host` on
/// `platform`, which states `network` and reads `secrets`.
fn configuration(host: &str, platform: &str, network: Value, secrets: Value) -> Value {
    json!({
        "system": system(host),
        "platform": platform,
        "requirements": {
            "network": network,
            "firewall": { "tcp": [], "udp": [] },
            "secrets": secrets,
        },
    })
}

/// What the stand-in evaluates: each configuration, by name.
type Evaluation = Arc<Mutex<BTreeMap<String, Value>>>;

/// Returns the stand-in `nix`: it prints of `evaluation` each configuration of a darwin platform
/// as `darwinConfigurations` and each other as `nixosConfigurations`, fails each build as nix
/// does, and answers anything else with nothing.
fn nix(
    evaluation: Evaluation,
) -> impl Fn(Program, Vec<u8>) -> std::future::Ready<Output> + Send + Sync + 'static {
    move |command: Program, _| {
        let arguments = &command.arguments;
        let names = |output: &str| arguments.iter().any(|a| a.ends_with(&format!("#{output}")));
        let printed = |darwin: bool| {
            let evaluation = evaluation.lock().expect("the evaluation");
            let of = evaluation.iter().filter(|(_, configuration)| {
                let platform = configuration["platform"].as_str().unwrap_or_default();
                platform.ends_with("-darwin") == darwin
            });
            let json = Value::Object(
                of.map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            );
            Output {
                stdout: json.to_string().into(),
                ..Output::default()
            }
        };
        let output = if names("nixosConfigurations") {
            printed(false)
        } else if names("darwinConfigurations") {
            printed(true)
        } else if arguments.iter().any(|argument| argument == "build") {
            let message = format!(
                "error: builder for '{}' failed with exit code 1",
                system(EXETER)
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

/// A test locket, the command's directory beside it, and the machine the command runs on.
struct Test {
    locket: Arc<Locket>,
    evaluation: Evaluation,
    cloudflare: Arc<Mutex<Cloudflare>>,
    directory: tempfile::TempDir,
    machine: Machine,
}

/// Returns the test locket of `hosts`, each waiting for a declaration, with the components
/// `release` as the command's release and every host's, and `files` as `locket.toml`; each host
/// evaluates as `nix` evaluates it with no name and no secret.
async fn built(hosts: &[&str], release: &[&str], files: &str) -> Test {
    let evaluation: Evaluation = Arc::default();
    let cloudflare = Arc::new(Mutex::new(Cloudflare::default()));
    let google = Arc::new(Mutex::new(Google::default()));
    let mut builder = Locket::builder()
        .seed(18)
        .program("nix", nix(evaluation.clone()))
        .program("readlink", mac)
        .program("launchctl", mac)
        .program(&ssh::sshd().display().to_string(), sshd);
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
    let test = Test {
        locket,
        evaluation,
        cloudflare,
        directory: tempfile::tempdir().expect("a temporary directory"),
        machine: Machine {
            name: "operator".to_owned(),
            system: "x86_64-linux".to_owned(),
            proc: Arc::new(Programs::default()),
        },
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

impl Test {
    /// Has the stand-in print `configuration` of the configuration `host`.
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
            images: self.root().join("images"),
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

    /// Returns the command of the locket `locket`, its kernels' state in `state`.
    fn command(&self, locket: Option<&str>, state: &str) -> Command {
        let test = Arc::clone(&self.locket);
        Command {
            root: self.key(),
            directory: Within::Named(self.files()),
            locket: locket.map(name),
            release: self.release(),
            directories: Directories {
                root: self.root(),
                state: self.state(state),
            },
            operator: Box::new(move |_, _, _, components, directories| {
                async move { Ok(test.operator(components, directories).await) }.boxed()
            }),
            machine: self.machine.clone(),
            clock: Arc::new(kernel::test::Paused::new(kernel::test::EPOCH)),
        }
    }

    /// Returns the command of the locket `locket` run with no `-C`, in the locket's directory,
    /// its kernels' state in `state`.
    fn unnamed(&self, locket: Option<&str>, state: &str) -> Command {
        Command {
            directory: Within::Current(self.files()),
            ..self.command(locket, state)
        }
    }

    /// Runs `status` of each command `command` returns until every host runs the declaration,
    /// and returns what the last wrote, without colour.
    async fn converged(&self, command: impl Fn() -> Command) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let mut out = Vec::new();
            let status = command().status(Shown::default(), &mut out);
            let exit = within(30, status).await.expect("the status reads");
            let shown = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
            if exit == Exit::Converged {
                return shown;
            }
            assert!(tokio::time::Instant::now() < deadline, "{shown}");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Runs `deploy` of `command` with `options`, and returns how it ended and what it wrote,
    /// without colour.
    async fn deploy(&self, command: Command, options: Options) -> (anyhow::Result<Exit>, String) {
        let mut out = Vec::new();
        let exit = within(90, command.deploy(options, &mut out)).await;
        let out = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
        println!("{out}");
        (exit, out)
    }

    /// Runs `diff` of the one locket, its kernel's state in `state`.
    async fn diff(&self, state: &str) -> (anyhow::Result<Exit>, String) {
        let options = Options {
            diff: true,
            yes: false,
        };
        self.deploy(self.command(None, state), options).await
    }

    /// Runs `deploy --yes` of the one locket, its kernel's state in `state`.
    async fn consent(&self, state: &str) -> (anyhow::Result<Exit>, String) {
        let options = Options {
            diff: false,
            yes: true,
        };
        self.deploy(self.command(None, state), options).await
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
    let test = built(
        &[EXETER],
        &["deploy"],
        &locket(&[(EXETER, &exeter("", ""))]),
    )
    .await;
    let (exit, shown) = test.diff("state").await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    expect![[r#"
        + host exeter: x86_64-linux
        + component blob: on exeter
        + component kernel: on exeter
        + component log: on exeter
        + component proc: on exeter
        + component ssh: on exeter
        + topic locket:backup@1: keeps the newest of each key
        + topic locket:certificate@1: keeps the newest of each key
        + topic locket:component@1: keeps the newest of each key
        + topic locket:dead-letter@1: keeps 30 days
        + topic locket:declaration@1: keeps every event
        + topic locket:derivation@1: keeps 30 days
        + topic locket:diagnostic@1: keeps 30 days
        + topic locket:nar@1: keeps the newest of each key
        + topic locket:narinfo@1: keeps the newest of each key
        + topic locket:position@1: keeps the newest of each key
        + topic locket:run@1: keeps 30 days
        + topic locket:status@1: keeps the newest of each key
        + topic locket:switch@1: keeps 30 days
        + build system of exeter: /nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-exeter.drv on x86_64-linux
    "#]]
    .assert_eq(&shown);
    assert_eq!(test.serial(EXETER), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_of_the_files_is_shown_before_the_operator_s_kernel_starts() {
    let unstored = exeter("", "").replace("\"store\", ", "");
    let test = built(&[EXETER], &["deploy"], &locket(&[(EXETER, &unstored)])).await;
    let (exit, _) = test.consent("state").await;
    let refusal = refusal(exit.expect_err("a refusal"));
    assert!(
        matches!(refusal, Refusal::Manifest(manifest::Error::NoStores)),
        "{refusal:?}"
    );
    assert!(
        !test.state("state").exists(),
        "the operator's kernel never started"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_consent_nothing_outside_the_locket_changes() {
    let test = built(
        &[EXETER],
        &["deploy"],
        &locket(&[(EXETER, &exeter("", ""))]),
    )
    .await;
    let options = Options {
        diff: false,
        yes: false,
    };
    let (exit, _) = test.deploy(test.command(None, "state"), options).await;
    let refusal = refusal(exit.expect_err("no consent"));
    assert!(
        matches!(refusal, Refusal::Unasked | Refusal::Cancelled),
        "{refusal:?}"
    );
    assert_eq!(test.serial(EXETER), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_deploy_hands_its_hosts_serial_1_and_a_failed_build_changes_no_host() {
    let test = built(
        &[EXETER],
        &["deploy", "nix"],
        &locket(&[(EXETER, &exeter("", ""))]),
    )
    .await;
    let (exit, shown) = test.consent("state").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    let reason = format!(
        "build system of exeter: failed on exeter: error: builder for '{}' failed with exit code 1",
        system(EXETER)
    );
    assert!(shown.contains(&reason), "{shown}");
    let published = test.published().await;
    assert_eq!(
        published.iter().map(|held| held.serial).collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(published[0].hosts[EXETER].system, None);
    assert_eq!(test.serial(EXETER), Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_from_a_second_state_directory_learns_the_declaration_from_a_host() {
    let test = built(
        &[EXETER],
        &["deploy", "nix"],
        &locket(&[(EXETER, &exeter("", ""))]),
    )
    .await;
    let (exit, _) = test.consent("first").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    let (exit, shown) = test.diff("second").await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    expect![[r#"
        = 1 host unchanged
        = 6 components unchanged
        = 13 topics unchanged
        = nix reaches filesystem /nix/store read; proc nix; topics locket:declaration@1 read, locket:derivation@1 watch, locket:run@1 produce+read; containers locket:component@1 write
        + build system of exeter: /nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-exeter.drv on x86_64-linux
    "#]]
    .assert_eq(&shown);
    let shown = test.converged(|| test.command(None, "third")).await;
    expect![[r#"
        ✓ exeter: <version>, serial 1, 6 of 6 components running
    "#]]
    .assert_eq(&shown.replace(identity::VERSION, "<version>"));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_c_a_host_s_command_reaches_its_locket_by_the_host_s_membership() {
    let test = built(
        &[EXETER],
        &["deploy", "nix"],
        &locket(&[(EXETER, &exeter("", ""))]),
    )
    .await;
    let (exit, _) = test.consent("first").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    test.member(&format!("locket = \"{LOCKET}\"\nhost = \"{EXETER}\"\n"));
    let shown = test.converged(|| test.unnamed(None, "second")).await;
    expect![[r#"
        ✓ exeter: <version>, serial 1, 6 of 6 components running
    "#]]
    .assert_eq(&shown.replace(identity::VERSION, "<version>"));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_c_a_machine_reaches_only_the_locket_it_is_a_host_of_even_among_the_files() {
    let test = built(
        &[EXETER],
        &["deploy"],
        &locket(&[(EXETER, &exeter("", ""))]),
    )
    .await;
    let refused = |command: Command| async move {
        let mut out = Vec::new();
        let status = command.status(Shown::default(), &mut out).await;
        refusal(status.expect_err("a refusal"))
    };
    let unfound = refused(test.unnamed(None, "state")).await;
    assert!(matches!(unfound, Refusal::Unfound), "{unfound:?}");
    test.member(&format!("locket = \"{LOCKET}\"\nhost = \"{EXETER}\"\n"));
    let foreign = refused(test.unnamed(Some("other"), "state")).await;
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
    let test = built(&[EXETER], &["deploy"], "").await;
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
    let options = Options {
        diff: true,
        yes: false,
    };
    let (exit, shown) = test
        .deploy(test.command(Some("one"), "state"), options)
        .await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    assert!(shown.contains("+ host exeter: x86_64-linux\n"), "{shown}");
    assert!(!shown.contains("york"), "{shown}");
    assert!(test.state("state").join("one").is_dir());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_file_a_host_reads_is_a_setting_of_its_placer_sealed_to_that_host_alone() {
    let test = built(
        &[EXETER],
        &["deploy", "nix", "secrets"],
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
async fn a_name_s_record_waits_for_the_machine_its_provider_makes() {
    let edge = "platform = \"x86_64-linux\"\nroles = [\"edge\"]\nmodules = []\nusers = []\n\
                machine = { google-cloud = { zone = \"us-central1-a\", machine-type = \"c4a-standard-1\" } }";
    let test = built(
        &[EXETER, "edge"],
        &["deploy", "cloudflare", "google-cloud"],
        &locket(&[(EXETER, &exeter("", "")), ("edge", edge)]),
    )
    .await;
    let network = json!({ "www.example.org": { "ports": { "443": 8443 }, "records": [] } });
    let none = json!({ "services": [], "users": {} });
    test.evaluate("edge", configuration("edge", "x86_64-linux", network, none));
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
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    assert!(
        shown.contains("+ cloudflare: www.example.org -> edge, once it is made\n"),
        "{shown}"
    );
    assert!(
        shown.contains("+ google-cloud: edge x86_64-linux"),
        "{shown}"
    );
    let cloudflare = test.cloudflare.lock().expect("the account");
    assert!(cloudflare.records.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_file_a_mac_reads_is_a_setting_of_secrets_on_the_mac_sealed_to_it_alone() {
    let mac =
        "platform = \"aarch64-darwin\"\nroles = [\"builder\"]\nmodules = []\nusers = [\"dyl\"]";
    let test = built(
        &[EXETER, MAC],
        &["deploy", "nix", "secrets"],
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
async fn a_deploy_on_a_mac_the_files_name_brings_it_in_there_and_publishes_its_system_for_a_builder_as_any_other()
 {
    let body =
        "platform = \"aarch64-darwin\"\nroles = [\"store\", \"builder\"]\nmodules = []\nusers = []";
    let mut test = built(
        &[MAC],
        &["deploy", "nix", "nix-darwin"],
        &locket(&[(MAC, body)]),
    )
    .await;
    let none = json!({ "services": [], "users": {} });
    test.evaluate(MAC, configuration(MAC, "aarch64-darwin", json!({}), none));
    type Run = (Vec<String>, Vec<u8>);
    let ran: Arc<Mutex<Vec<Run>>> = Arc::default();
    let programs = Programs::default();
    for program in ["nix", "sudo"] {
        let ran = Arc::clone(&ran);
        programs.insert(program, move |command: Program, stdin: Vec<u8>| {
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
    test.machine = Machine {
        name: MAC.to_owned(),
        system: "aarch64-darwin".to_owned(),
        proc: Arc::new(programs),
    };
    let (exit, shown) = test.consent("state").await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed, "{shown}");
    assert!(
        shown.contains("build system of mac: failed on mac: "),
        "the Mac's own builder takes its system, which the stand-in fails: {shown}"
    );
    let brought: String = shown
        .lines()
        .filter(|line| {
            ["bring in", "brought in", "building"]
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
    assert_eq!(declaration.hosts[MAC].system, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_reaches_a_host_whose_log_does_not_answer() {
    let york = "platform = \"x86_64-linux\"\nroles = []\nmodules = []\nusers = []";
    let test = built(
        &[EXETER, "york"],
        &["deploy", "nix"],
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
    assert!(test.locket.stop(EXETER).await, "the store host stops");
    let york = name("york");
    let connection = test.command(None, "ssh").connect(&york);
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
    let test = built(
        &[EXETER],
        &["deploy", "nix"],
        &locket(&[(EXETER, &exeter("", ""))]),
    )
    .await;
    let (exit, _) = test.consent("state").await;
    assert_eq!(
        exit.expect("the deploy runs"),
        Exit::Failed,
        "the build fails"
    );
    let status = || async {
        let mut out = Vec::new();
        let status = test
            .command(None, "state")
            .status(Shown::default(), &mut out);
        within(30, status).await
    };
    let ((diff, _), first, second) = tokio::join!(test.diff("state"), status(), status());
    assert_eq!(diff.expect("the diff runs"), Exit::Converged);
    first.expect("the first status reads");
    second.expect("the second status reads");
}
