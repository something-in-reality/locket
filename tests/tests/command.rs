//! The `locket` command on the test locket, each test named as the rule it states.
//!
//! The command runs in process as its library, on `laptop`: its kernel joins the test locket's
//! network in memory, with its state, the locket's files, the images and the guests' directory
//! under a directory of its own. `exeter`, the store host, and `guest`, which `hypervisor` makes,
//! are kernels of the test locket that wait for a declaration; each runs `log`, `blob` and `ssh`.
//! The release is [`RELEASE`], built first by `nix/gate` and read from
//! `target/wasm32-wasip3/release`, beside their `world.wit`, `deps/` and `component.toml`.
//! `deploy` runs against the stand-in program `nix`, which names each component's directory in
//! the store, where the test writes a copy of its source, and evaluates each host's system as the
//! test sets it; `nix` on `exeter` runs against a stand-in whose every build fails. The vendors
//! `cloudflare` and `google-cloud` reach from `laptop` are the stand-ins of [`vendors`].

mod common;

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Natives, copy, name, source, topic, wasm, within};
use expect_test::expect;
use futures::FutureExt as _;
use identity::{Credential, EndpointId, Format as _, Host, Names, Root, Sealed, Seed};
use kernel::proc::Command as Program;
use kernel::test::{Locket, Output, Programs};
use kernel::{Directories, Kernel};
use locket::Name;
use locket::declaration::{Declaration, Setting, Signed};
use locket::kernel::{Diagnostic, Status};
use locket::{Event as _, native};
use locket_cli::files::{self, Files};
use locket_cli::{Command, Exit, Machine, Options, Refusal, Release};
use log::{Offset, Put};

use crate::vendors::{
    ADDRESS, Cloudflare, Google, PROJECT, SERVICE_ACCOUNT_KEY, credential, disk, esp, frame,
};

mod vendors;

/// The host the command runs on.
const LAPTOP: &str = "laptop";

/// The store host.
const EXETER: &str = "exeter";

/// The host `hypervisor` makes.
const GUEST: &str = "guest";

/// The components of the release.
const RELEASE: [&str; 7] = [
    "cloudflare",
    "deploy",
    "google-cloud",
    "hypervisor",
    "nix",
    "reverse-proxy",
    "secrets",
];

/// The directory of the store that holds the release's source, as the stand-in names it.
const SOURCE: &str = "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source";

/// The derivation of `exeter`'s system, as the stand-in evaluates it.
const SYSTEM: &str = "/nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-exeter.drv";

/// A locket of `laptop` and `exeter`, `deploy` on `laptop`.
const LOCKET: &str = r#"
name = "test"
stores = ["exeter"]

[hosts.laptop]
platform = "x86_64-linux"

[hosts.exeter]
platform = "x86_64-linux"

[components.deploy]
hosts = ["laptop"]
settings = { port = "5000" }
"#;

/// [`LOCKET`] with `guest`, whose machine `hypervisor` makes on `laptop`.
const MACHINES: &str = r#"
name = "test"
stores = ["exeter"]

[hosts.laptop]
platform = "x86_64-linux"

[hosts.exeter]
platform = "x86_64-linux"

[hosts.guest]
platform = "aarch64-linux"
machine = { hypervisor = {} }

[components.deploy]
hosts = ["laptop"]
settings = { port = "5000" }

[components.hypervisor]
hosts = ["laptop"]
settings = { guests = "/guests" }
"#;

/// [`LOCKET`] with the name `www.example.org` of `reverse-proxy`, on `edge`, whose machine
/// `google-cloud` makes, and `cloudflare`, which publishes the name's record.
fn names() -> String {
    let account = serde_json::json!({
        "type": "service_account",
        "client_email": format!("locket@{PROJECT}.iam.gserviceaccount.com"),
        "private_key": SERVICE_ACCOUNT_KEY,
        "token_uri": "https://oauth2.googleapis.com/token",
    });
    format!(
        r#"{LOCKET}
[hosts.edge]
platform = "aarch64-linux"
machine = {{ google-cloud = {{ zone = "us-central1-a", machine-type = "c4a-standard-1" }} }}

[components.reverse-proxy]
hosts = ["edge"]
names = ["www.example.org"]

[components.cloudflare]
hosts = ["laptop"]
settings = {{ token = "cloudflare-token" }}

[components.google-cloud]
hosts = ["laptop"]
settings = {{ project = "{PROJECT}", service-account = '''{account}''' }}
"#
    )
}

/// [`LOCKET`] with `nix`, a builder, on `exeter`; with `exeter`'s modules where `modules`.
fn builder(modules: bool) -> String {
    let modules = if modules {
        "modules = [\"base\"]\n"
    } else {
        ""
    };
    format!(
        "name = \"test\"\nstores = [\"exeter\"]\n\n[hosts.laptop]\nplatform = \"x86_64-linux\"\n\n\
         [hosts.exeter]\nplatform = \"x86_64-linux\"\n{modules}\n\
         [components.deploy]\nhosts = [\"laptop\"]\nsettings = {{ port = \"5000\" }}\n\n\
         [components.nix]\nhosts = [\"exeter\"]\nsettings = {{ port = \"5000\" }}\n"
    )
}

/// Writes the files of the component `name`'s source, `world.wit`, `deps/` and
/// `component.toml`, into `to`.
fn stated(name: &str, to: &Path) {
    std::fs::create_dir_all(to).expect("the directory is created");
    for file in ["world.wit", manifest::Requirements::FILE] {
        std::fs::copy(source(name).join(file), to.join(file)).expect("the file is copied");
    }
    copy(&source(name).join("deps"), &to.join("deps"));
}

/// What the stand-in `nix` of `laptop` evaluates.
#[derive(Debug, Default)]
struct Evaluation {
    /// The system of `exeter`, where it has modules.
    system: Option<&'static str>,
    /// What `exeter`'s modules read, as `locket.opened` states it; none where `None`.
    secrets: Option<serde_json::Value>,
}

/// Returns the stand-in `nix` of `laptop`: it names each component of the release's directory in
/// [`SOURCE`], evaluates `exeter`'s system as `evaluation` holds it, and copies nothing.
fn evaluating(
    evaluation: Arc<Mutex<Evaluation>>,
) -> impl Fn(Program, Vec<u8>) -> std::future::Ready<Output> + Send + Sync + 'static {
    move |command: Program, _| {
        let applies = |function: &str| {
            let prefix = format!("locket: locket.{function} ");
            command
                .arguments
                .iter()
                .any(|argument| argument.starts_with(&prefix))
        };
        let printed = |json: serde_json::Value| Output {
            stdout: json.to_string().into(),
            ..Output::default()
        };
        let output = if applies("components") {
            printed(
                RELEASE
                    .iter()
                    .map(|&name| (name, format!("{SOURCE}/components/{name}")))
                    .collect(),
            )
        } else if applies("derivations") {
            let evaluation = evaluation.lock().expect("the evaluation");
            let system = evaluation.system;
            let none = serde_json::json!({ "services": [], "users": {} });
            let secrets = evaluation.secrets.clone().unwrap_or(none);
            let required = serde_json::json!({ "names": [], "records": [], "buckets": {}, "tcp": [], "udp": [], "secrets": secrets });
            let hosts = system.map_or_else(
                || serde_json::json!({}),
                |system| serde_json::json!({ EXETER: { "system": system, "requirements": required } }),
            );
            printed(serde_json::json!({ "hosts": hosts, "components": {} }))
        } else {
            Output::default()
        };
        std::future::ready(output)
    }
}

/// Returns the stand-in `nix` of the test locket's hosts: each build fails as nix's does.
fn failing(command: Program, _: Vec<u8>) -> std::future::Ready<Output> {
    let building = command.arguments.iter().any(|argument| argument == "build");
    std::future::ready(if building {
        let message = format!("error: builder for '{SYSTEM}' failed with exit code 1");
        let error = serde_json::json!({ "action": "msg", "level": 0, "msg": message });
        Output {
            stderr: format!("@nix {error}").into(),
            status: 1,
            ..Output::default()
        }
    } else {
        Output::default()
    })
}

/// A test locket, and the command's machine beside it.
struct Test {
    locket: Locket,
    logs: BTreeMap<String, log::native::Component>,
    evaluation: Arc<Mutex<Evaluation>>,
    programs: Programs,
    cloudflare: Arc<Mutex<Cloudflare>>,
    google: Arc<Mutex<Google>>,
    directory: tempfile::TempDir,
}

/// Returns the test locket of `exeter` and `guest`, each waiting for a declaration, and
/// `laptop`'s directory with the release, the locket's `files` and the image of `aarch64-linux`.
async fn built(files: &str) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let hosts = [EXETER, GUEST];
    let natives = Natives::default();
    let keys = directory.path().join("ssh");
    let mut builder = Locket::builder().seed(18);
    for host in hosts {
        builder = builder.undeclared(host);
    }
    builder = natives
        .add(builder, &hosts, &directory.path().join("logs"))
        .handler(&hosts, native::ssh(), move |host, _| {
            let seed = Seed::<Root>::generate()
                .child(&name("test"))
                .child(&name(host));
            let server = ssh::Server::new(
                keys.join(host),
                &ssh::Keys::from(&seed),
                Programs::default(),
            );
            server.expect("`ssh`'s files are written")
        })
        .program("nix", failing);
    for name in RELEASE {
        builder = builder.component(name, wasm(name), &[]);
    }
    let locket = builder.build().await;
    std::fs::create_dir_all(locket.directories(EXETER).root.join("nix/store"))
        .expect("the store directory");
    let evaluation = Arc::new(Mutex::new(Evaluation::default()));
    let programs = Programs::default();
    programs.insert("nix", evaluating(evaluation.clone()));
    let test = Test {
        locket,
        logs: natives.logs(),
        evaluation,
        programs,
        cloudflare: Arc::default(),
        google: Arc::default(),
        directory,
    };
    for name in RELEASE {
        let release = test.release().components.join(name);
        stated(name, &release);
        std::fs::copy(wasm(name), release.join(locket_cli::release::WASM))
            .expect("the WebAssembly");
        stated(
            name,
            &test
                .root()
                .join(format!("{SOURCE}/components/{name}").trim_start_matches('/')),
        );
    }
    for directory in ["locket", "images", "guests"] {
        std::fs::create_dir_all(test.root().join(directory)).expect("the directory");
    }
    std::fs::write(
        test.release()
            .images
            .join(Release::image(locket::declaration::Platform::Aarch64Linux)),
        frame(&disk()),
    )
    .expect("the image");
    test.write(files);
    test
}

impl Test {
    /// Returns `laptop`'s root: a path a grant names is under it.
    fn root(&self) -> PathBuf {
        self.directory.path().join(LAPTOP).join("root")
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

    /// Returns `laptop`'s state directory.
    fn state(&self) -> PathBuf {
        self.directory.path().join(LAPTOP).join("state")
    }

    /// Returns the key: the test locket's root seed.
    fn key(&self) -> Seed<Root> {
        Seed::<Root>::from_words(&self.locket.root().words()).expect("a seed")
    }

    /// Returns the seed of the host `host`.
    fn host(&self, host: &str) -> Seed<Host> {
        self.key().child(&kernel::test::NAME).child(&name(host))
    }

    /// Writes `text` as the locket's `locket.toml`.
    fn write(&self, text: &str) {
        std::fs::write(self.files().join(manifest::Manifest::FILE), text).expect("locket.toml");
    }

    /// Returns the command on `laptop`, its kernel on the test locket's network.
    fn command(&self) -> Command {
        let network = self.locket.network().clone();
        let mut vendors: BTreeMap<String, kernel::test::Vendor> = BTreeMap::new();
        let account = self.cloudflare.clone();
        let cloudflare: kernel::test::Vendor = Arc::new(move |request| {
            let answer = account
                .lock()
                .expect("the account is whole")
                .answer(&request);
            async move { answer }.boxed()
        });
        vendors.insert("api.cloudflare.com".to_owned(), cloudflare);
        for host in [
            "oauth2.googleapis.com",
            "compute.googleapis.com",
            "storage.googleapis.com",
        ] {
            let project = self.google.clone();
            let vendor: kernel::test::Vendor = Arc::new(move |request| {
                let answer = project
                    .lock()
                    .expect("the project is whole")
                    .answer(&request);
                async move { answer }.boxed()
            });
            vendors.insert(host.to_owned(), vendor);
        }
        let directories = Directories {
            root: self.root(),
            state: self.state(),
        };
        let kernel = move |credential: Credential<Host>, directories: Directories| {
            async move {
                let wire = network.wire(EndpointId::from(credential.seed().id()));
                Ok(Kernel::host(credential, wire, directories)
                    .vendors(vendors)
                    .stderr())
            }
            .boxed()
        };
        Command {
            root: self.key(),
            directory: self.files(),
            release: self.release(),
            machine: Machine {
                directories,
                proc: Arc::new(self.programs.clone()),
                room: blob::Room::Memory(u64::MAX),
                kernel: Box::new(kernel),
            },
        }
    }

    /// Runs `deploy` with `options`, and returns how it ended and what it wrote, without colour.
    async fn deploy(&self, options: Options) -> (anyhow::Result<Exit>, String) {
        let mut out = Vec::new();
        let exit = within(600, self.command().deploy(options, &mut out)).await;
        let out = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
        println!("{out}");
        (exit, out)
    }

    /// Runs `deploy` with consent, and returns how it ended.
    async fn converge(&self) -> Exit {
        let (exit, _) = self
            .deploy(Options {
                diff: false,
                yes: true,
            })
            .await;
        exit.expect("the deploy runs")
    }

    /// Returns the log, as `exeter` reaches it.
    fn log(&self) -> log::Log {
        self.logs[EXETER].log()
    }

    /// Returns each event of `topic`, as `exeter`'s kernel reads it.
    async fn events(&self, topic: &str) -> Vec<log::Event> {
        let events = self
            .log()
            .range(native::KERNEL, &self::topic(topic), Offset::from(0), 4096)
            .await;
        events.expect("the log answers")
    }

    /// Returns the declaration published.
    async fn published(&self) -> Declaration {
        let events = self.events(&Signed::TOPIC).await;
        let value = events
            .last()
            .and_then(|event| event.value.clone())
            .expect("a declaration is published");
        let signed: Signed = locket::decode(&value).expect("a signed declaration");
        locket::decode(&signed.declaration).expect("a declaration")
    }

    /// Returns the status `host` published.
    async fn status(&self, host: &str) -> Option<Status> {
        let event = self
            .log()
            .get(native::KERNEL, &Status::TOPIC, host)
            .await
            .expect("the log answers");
        locket::decode(event?.value.as_deref()?).ok()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_of_a_locket_s_files_converges_with_every_host_running_the_declaration_s_serial() {
    let test = built(LOCKET).await;
    assert_eq!(test.converge().await, Exit::Converged);
    let declaration = test.published().await;
    assert_eq!(declaration.serial, 1);
    for host in [LAPTOP, EXETER] {
        let status = test
            .status(host)
            .await
            .expect("the host publishes its status");
        assert_eq!(status.serial, Some(1), "{host}");
    }
    assert_eq!(
        test.locket
            .host(EXETER)
            .declaration()
            .map(|held| held.serial),
        Some(1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_shows_the_changes_every_grant_and_each_provider_s_plan_and_changes_nothing() {
    let test = built(MACHINES).await;
    let (exit, shown) = test
        .deploy(Options {
            diff: true,
            yes: false,
        })
        .await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    expect![[r#"
        + host exeter: x86_64-linux
        + host guest: aarch64-linux, made by `hypervisor`
        + host laptop: x86_64-linux
        + component blob: on exeter, guest, laptop
        + component deploy: on laptop
        + component hypervisor: on laptop
        + component kernel: on exeter, guest, laptop
        + component locket: on laptop
        + component log: on exeter, guest, laptop
        + component proc: on exeter, guest, laptop
        + component ssh: on exeter, guest, laptop
        + topic locket:certificate@1: keeps the newest of each key
        + topic locket:component@1: keeps the newest of each key
        + topic locket:dead-letter@1: keeps 30 days
        + topic locket:declaration@1: keeps every event
        + topic locket:derivation@1: keeps 30 days
        + topic locket:diagnostic@1: keeps 30 days
        + topic locket:mail@1: keeps 30 days
        + topic locket:nar@1: keeps the newest of each key
        + topic locket:narinfo@1: keeps the newest of each key
        + topic locket:position@1: keeps the newest of each key
        + topic locket:run@1: keeps 30 days
        + topic locket:status@1: keeps the newest of each key
        + topic locket:switch@1: keeps 30 days
        + deploy reaches filesystem /locket read, /nix/store read; proc nix; topics locket:derivation@1 produce+read
        + hypervisor reaches filesystem /guests write, /images read
        + hypervisor: guest aarch64-linux
    "#]]
    .assert_eq(&shown);
    assert!(test.locket.host(EXETER).declaration().is_none());
    assert!(test.locket.host(GUEST).declaration().is_none());
    assert_eq!(
        std::fs::read_dir(test.root().join("guests"))
            .expect("the guests")
            .count(),
        0
    );
    assert!(
        !test.state().join("kernel/declaration").exists(),
        "the command's kernel keeps nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_consent_nothing_outside_the_locket_changes() {
    let test = built(MACHINES).await;
    let (exit, _) = test
        .deploy(Options {
            diff: false,
            yes: false,
        })
        .await;
    let refusal = exit
        .expect_err("no consent")
        .downcast::<Refusal>()
        .expect("a refusal");
    assert!(
        matches!(refusal, Refusal::Unasked | Refusal::Cancelled),
        "{refusal:?}"
    );
    assert_eq!(
        std::fs::read_dir(test.root().join("guests"))
            .expect("the guests")
            .count(),
        0
    );
    assert!(test.locket.host(EXETER).declaration().is_none());
    assert!(!test.state().join("kernel/declaration").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_fails_changes_no_host_shows_nix_s_last_lines_and_exits_1() {
    let test = built(&builder(false)).await;
    assert_eq!(test.converge().await, Exit::Converged);
    test.write(&builder(true));
    test.evaluation.lock().expect("the evaluation").system = Some(SYSTEM);
    let (exit, shown) = test
        .deploy(Options {
            diff: false,
            yes: true,
        })
        .await;
    assert_eq!(exit.expect("the deploy runs"), Exit::Failed);
    let reason = format!(
        "build system of exeter: failed on exeter: error: builder for '{SYSTEM}' failed with exit code 1"
    );
    assert!(shown.contains(&reason), "{shown}");
    assert_eq!(
        test.events(&Signed::TOPIC).await.len(),
        1,
        "no declaration is published"
    );
    assert_eq!(
        test.locket
            .host(EXETER)
            .declaration()
            .map(|held| held.serial),
        Some(1)
    );
    assert_eq!(
        test.status(EXETER).await.and_then(|status| status.serial),
        Some(1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_refusal_is_shown_as_its_message_before_anything_runs() {
    let test = built(&format!(
        "{LOCKET}\n[components.log]\nhosts = [\"exeter\"]\n"
    ))
    .await;
    let (exit, _) = test
        .deploy(Options {
            diff: false,
            yes: true,
        })
        .await;
    let error = exit.expect_err("a refusal");
    assert_eq!(
        error.to_string(),
        "`log` is a native component, which the files do not place"
    );
    let refusal = error.downcast::<Refusal>().expect("a refusal");
    assert!(
        matches!(refusal, Refusal::Manifest(manifest::Error::Native(_))),
        "{refusal:?}"
    );
    assert!(
        !test.state().join(native::KERNEL).exists(),
        "the command's kernel never started"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_host_is_made_by_its_provider_with_its_credential_handed_the_declaration_and_runs_it()
{
    let test = built(MACHINES).await;
    assert_eq!(test.converge().await, Exit::Converged);
    let disk = std::fs::read(test.root().join("guests").join(GUEST).join("disk.raw"))
        .expect("the guest's disk");
    let names = Names {
        locket: kernel::test::NAME,
        host: name(GUEST),
    };
    let made = Credential::new(&test.key(), names, None);
    assert_eq!(credential(Cursor::new(esp(disk))), made.to_bytes().to_vec());
    assert_eq!(
        test.locket
            .host(GUEST)
            .declaration()
            .map(|held| held.serial),
        Some(1)
    );
    let status = test
        .status(GUEST)
        .await
        .expect("the guest publishes its status");
    assert_eq!(status.serial, Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_deploy_of_unchanged_files_changes_nothing_and_exits_0() {
    let test = built(LOCKET).await;
    assert_eq!(test.converge().await, Exit::Converged);
    assert_eq!(test.converge().await, Exit::Converged);
    assert_eq!(test.events(&Signed::TOPIC).await.len(), 1);
    assert_eq!(test.published().await.serial, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_setting_reaches_only_the_host_that_runs_its_component() {
    let test = built(&LOCKET.replace(
        "settings = { port = \"5000\" }",
        "settings = { port = \"5000\" }\nsecrets = [\"token\"]",
    ))
    .await;
    let files = Files::read(&test.files()).expect("the locket");
    let token = "secrets/deploy/token.secret"
        .parse()
        .expect("a secret's file");
    files::seal(&test.key(), &files, &token, b"hunter2").expect("sealed");
    assert_eq!(test.converge().await, Exit::Converged);
    let declaration = test.published().await;
    let Setting::Sealed(sealed) = &declaration.components["deploy"].settings["token"] else {
        panic!("the setting is sealed");
    };
    assert_eq!(sealed.keys().collect::<Vec<_>>(), [LAPTOP]);
    let opened = |host: &str| {
        let sealed = Sealed::decode(&sealed[LAPTOP]).expect("sealed");
        test.host(host)
            .open(&[b"deploy".as_slice(), b"token".as_slice()], &sealed)
            .map(|value| value.to_vec())
    };
    assert_eq!(opened(LAPTOP).expect("it opens on its host"), b"hunter2");
    assert!(opened(EXETER).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_a_host_s_service_or_user_reads_is_a_setting_of_the_host_s_opener_sealed_to_that_host()
 {
    let opener = "\n[components.secrets]\nhosts = [\"exeter\"]\n";
    let test = built(&format!("{}{opener}", builder(false))).await;
    std::fs::create_dir_all(test.locket.directories(EXETER).root.join("run/secrets"))
        .expect("the directory `secrets` is granted");
    assert_eq!(test.converge().await, Exit::Converged);
    let files = Files::read(&test.files()).expect("the locket");
    let resend = "modules/base/mail/secrets/resend-key.secret"
        .parse()
        .expect("a secret's file");
    files::seal(&test.key(), &files, &resend, b"re_789").expect("sealed");
    let netrc = "users/dyl/secrets/netrc.secret"
        .parse()
        .expect("a secret's file");
    files::seal(&test.key(), &files, &netrc, b"machine example.org").expect("sealed");
    test.write(&format!("{}{opener}", builder(true)));
    {
        let mut evaluation = test.evaluation.lock().expect("the evaluation");
        evaluation.system = Some(SYSTEM);
        let users = serde_json::json!({ "dyl": ["netrc"] });
        evaluation.secrets =
            Some(serde_json::json!({ "services": ["resend-key"], "users": users }));
    }
    let (exit, _) = test
        .deploy(Options {
            diff: false,
            yes: true,
        })
        .await;
    assert_eq!(
        exit.expect("the deploy runs"),
        Exit::Failed,
        "the build fails"
    );
    let declaration = test.published().await;
    let settings = &declaration.components["secrets"].settings;
    let opened = |place: &str| {
        let Setting::Sealed(sealed) = &settings[place] else {
            panic!("the setting is sealed");
        };
        assert_eq!(sealed.keys().collect::<Vec<_>>(), [EXETER]);
        let sealed = Sealed::decode(&sealed[EXETER]).expect("sealed");
        let opened = test
            .host(EXETER)
            .open(&[b"secrets".as_slice(), place.as_bytes()], &sealed);
        opened.expect("it opens on its host").to_vec()
    };
    assert_eq!(opened("resend-key"), b"re_789");
    assert_eq!(opened("dyl/netrc"), b"machine example.org");
}

#[tokio::test(flavor = "multi_thread")]
async fn status_and_logs_print_what_the_log_holds() {
    let test = built(LOCKET).await;
    assert_eq!(test.converge().await, Exit::Converged);
    let diagnostic = Diagnostic {
        host: Name::from_static(EXETER),
        component: Name::from_static("log"),
        line: "a line".into(),
    };
    let put = Put {
        topic: Diagnostic::TOPIC,
        key: String::new(),
        value: Some(locket::encode(&diagnostic)),
        when: None,
    };
    test.log()
        .append(native::KERNEL, vec![put])
        .await
        .expect("the diagnostic is published");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let shown = loop {
        let mut out = Vec::new();
        let exit = within(120, test.command().status(&mut out))
            .await
            .expect("the status reads");
        let shown = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
        if exit == Exit::Converged {
            break shown;
        }
        assert!(tokio::time::Instant::now() < deadline, "{shown}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    expect![[r#"
        ✓ exeter: <version>, serial 1, 5 of 5 components running
        ✓ laptop: <version>, serial 1, 7 of 7 components running
    "#]]
    .assert_eq(&shown.replace(identity::VERSION, "<version>"));
    let mut out = Vec::new();
    let exit = within(120, test.command().logs(Some(EXETER), None, &mut out))
        .await
        .expect("the logs read");
    assert_eq!(exit, Exit::Converged);
    expect![[r#"
        exeter/log: a line
    "#]]
    .assert_eq(&String::from_utf8_lossy(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_s_record_points_at_its_host_s_address_once_the_deploy_has_made_the_host() {
    let test = built(&names()).await;
    let (exit, shown) = test
        .deploy(Options {
            diff: true,
            yes: false,
        })
        .await;
    assert_eq!(exit.expect("the diff runs"), Exit::Converged);
    assert!(
        shown.contains("+ cloudflare: www.example.org -> edge, once it is made\n"),
        "{shown}"
    );
    assert!(
        shown.contains("+ google-cloud: edge aarch64-linux"),
        "{shown}"
    );
    assert!(
        test.cloudflare
            .lock()
            .expect("the account")
            .records
            .is_empty()
    );
    let command = test.command();
    let deploy = tokio::spawn(async move {
        let mut out = Vec::new();
        command
            .deploy(
                Options {
                    diff: false,
                    yes: true,
                },
                &mut out,
            )
            .await
            .map(|_| ())
    });
    let record = within(120, async {
        loop {
            let records = test.cloudflare.lock().expect("the account").records.clone();
            if let Some(record) = records
                .into_iter()
                .find(|record| record["name"] == "www.example.org")
            {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    deploy.abort();
    assert_eq!(
        (record["type"].as_str(), record["content"].as_str()),
        (Some("A"), Some(ADDRESS))
    );
    assert_eq!(test.google.lock().expect("the project").instances.len(), 1);
}
