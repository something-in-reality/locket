//! [`Evaluated`]: the owner's files as nix evaluates them, in the JSON that nix prints.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use schema::nix::{Boots, StorePath};
use serde_json::{Value, json};

use crate::files::{
    App, CLOUD, Files, GREETER, INTRUDER, LAPTOP, OTHER_USER, SMUGGLER, SPARE, UNSAID, VM, ZONE,
};
use crate::mistakes::Mistake;

/// The locket's name.
pub(crate) const NAME: &str = "home";

/// The file of the other user's secret, below the locket's directory.
pub(crate) const SECRET: &str = "users/other-user/home/.config/token.secret";

/// Where a host finds the other user's secret, below `/run/secrets`.
pub(crate) const PLACED: &str = "users/other-user/.config/token";

/// The locket's bucket.
pub(crate) const BUCKET: &str = "locket-example";

/// The file of the password that a host derives for its backups, below `/run/secrets`.
pub(crate) const PASSWORD: &str = "storage/password";

/// The locket's directory, as nix evaluates it.
#[derive(Clone)]
pub(crate) struct Evaluated(Arc<State>);

struct State {
    files: Mutex<Files>,
    /// What is wrong in them.
    mistake: Mutex<Option<Mistake>>,
    /// How often the files have been evaluated.
    evaluations: AtomicUsize,
    /// The roots, as PEM, that the proxy trusts for the internet.
    roots: String,
}

impl Evaluated {
    pub(crate) fn new(files: Files, roots: String) -> Evaluated {
        Evaluated(Arc::new(State {
            files: Mutex::new(files),
            mistake: Mutex::new(None),
            evaluations: AtomicUsize::new(0),
            roots,
        }))
    }

    pub(crate) fn files(&self) -> MutexGuard<'_, Files> {
        self.0.files.lock().expect("no test panics while it edits")
    }

    pub(crate) fn mistake(&self) -> MutexGuard<'_, Option<Mistake>> {
        self.0
            .mistake
            .lock()
            .expect("no test panics while it edits")
    }

    pub(crate) fn evaluations(&self) -> usize {
        self.0.evaluations.load(Ordering::Relaxed)
    }
}

pub(crate) fn workspace(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// Returns what nix calls the system of `host` at `revision`: its path and its derivation.
pub(crate) fn system(host: &str, revision: u32) -> (StorePath, StorePath) {
    package(&format!("system-{host}-{revision}"))
}

/// Returns what nix calls the app `app` at `revision`: its path and its derivation.
pub(crate) fn app(app: &str, revision: u32) -> (StorePath, StorePath) {
    package(&format!("app-{app}-{revision}"))
}

fn package(name: &str) -> (StorePath, StorePath) {
    (path(name), path(&format!("{name}.drv")))
}

fn path(name: &str) -> StorePath {
    schema::test::path(name)
}

fn guest(app: &str) -> &'static str {
    match app {
        INTRUDER | SMUGGLER => "intruder",
        _ => "notes",
    }
}

/// What nix prints of the fixture's locket (`nix/checks/fixture`), as a check of the flake pins it.
static FIXTURE: LazyLock<Value> = LazyLock::new(|| {
    let text = include_str!("../../nix/checks/fixture/locket.json");
    serde_json::from_str(text).expect("what nix prints")
});

/// Returns the components of locket's own on the hosts of `files`: each runs where it does in the fixture, whose hosts
/// have the names of the first three here. The provider `paper` is one as those of accounts are.
fn own(files: &Files, roots: &str) -> serde_json::Map<String, Value> {
    let mut own = FIXTURE["components"].as_object().expect("a map").clone();
    let settings = &mut own["proxy"]["settings"];
    settings["directory"] = json!(simulation::acme::url("directory"));
    settings["roots"] = json!(roots);
    own.insert("paper".to_owned(), own["github"].clone());
    for component in own.values_mut() {
        let runs = component["hosts"].as_array().expect("hosts").clone();
        let like = |host: &str| Value::from(if host == SPARE { CLOUD } else { host });
        let hosts = files.hosts.keys().filter(|host| runs.contains(&like(host)));
        component["hosts"] = hosts.cloned().collect();
    }
    own
}

/// Returns the component of the app `name`: that of the template, or a guest with the settings that make it the app at
/// its revision.
fn component(name: &str, app: &App) -> Value {
    let (settings, topics, world) = match name {
        GREETER => {
            let world = json!({ "imports": [], "exports": ["wasi:http/handler@0.3.2"] });
            (json!({ "greeting": "hello" }), json!({}), world)
        }
        _ => {
            let topic = App::topic(name);
            let settings = json!({ "release": app.revision.to_string(), "topic": topic });
            (
                settings,
                json!({ topic: "forever" }),
                world(name, app.revision),
            )
        }
    };
    let (path, derivation) = self::app(name, app.revision);
    let hosts: BTreeSet<&String> = app.hosts.iter().collect();
    json!({
        "hosts": hosts,
        "hostnames": [App::hostname(name)],
        "world": world,
        "memory": 64 << 20,
        "settings": settings,
        "topics": topics,
        "zones": false,
        "package": { "path": path, "derivation": derivation, "platform": platform(VM) },
    })
}

/// Returns the world of the app `app` at `revision`: its guest's, less what it does not say.
fn world(app: &str, revision: u32) -> Value {
    let world = workspace(&format!("tests/guests/{}/wit/world.wit", guest(app)));
    let world = std::fs::read_to_string(world).expect("the guest's world");
    let mut unsaid = (1..).zip(UNSAID);
    let unsaid = unsaid.find(|(of, _)| app == SMUGGLER && *of == revision);
    let says = |line: &&str| unsaid.is_none_or(|(_, unsaid)| !line.contains(unsaid));
    let interfaces = |keyword| -> Vec<&str> {
        let lines = world.lines().filter(says);
        lines
            .filter_map(|line| line.trim().strip_prefix(keyword)?.strip_suffix(';'))
            .collect()
    };
    json!({ "imports": interfaces("import "), "exports": interfaces("export ") })
}

/// Returns the revision of the system or the app at `path`: 0 for an image's system.
pub(crate) fn revision(path: &StorePath) -> Option<u32> {
    let name = path.as_str().split_once('-')?.1;
    name.rsplit_once('-')?.1.parse().ok()
}

/// The revisions of a host's configuration that are of one release of locket.
pub(crate) const RELEASED: u32 = 100;

/// The format of the release of locket after that of the images.
pub(crate) const NEXT: u32 = 2;

/// Returns the format of the release of locket that `files` lock, of which each host's system is: 0
/// for that of the images, or [`NEXT`].
pub(crate) fn release(files: &Files) -> u32 {
    let releases = files.hosts.values().map(|host| host.revision / RELEASED);
    releases.max().unwrap_or(0)
}

/// Returns what the system of `revision` boots: up to the third of a release, what the image boots.
pub(crate) fn boots(revision: u32) -> Boots {
    let boots = simulation::boots();
    match revision % RELEASED / 4 {
        0 => boots,
        linux => Boots {
            kernel: Some(format!("/nix/store/a-linux-{linux}/bzImage")),
            ..boots
        },
    }
}

/// The larger machine type.
pub(crate) const LARGE: &str = "c4a-standard-2";

fn platform(host: &str) -> &'static str {
    match host {
        LAPTOP => "aarch64-darwin",
        _ => "aarch64-linux",
    }
}

pub(crate) fn in_the_cloud(files: &Files, host: &str) -> bool {
    host == CLOUD || host == SPARE && files.abroad
}

/// Returns the ports that the firewall of `host` admits: the proxy's what it serves, and that of any
/// other an SSH server's, which no network admits.
fn firewall(files: &Files, host: &str) -> Value {
    let served = files.ports.keys().map(|(_, port)| *port);
    let tcp: BTreeSet<u16> = match host {
        CLOUD => served.chain([80, 443]).collect(),
        _ => BTreeSet::from([22]),
    };
    json!({ "tcp": tcp, "udp": [] })
}

/// Returns the machine that `provider` makes in `place` as `settings` say.
pub(crate) fn machine(provider: &str, place: &str, settings: Value) -> Value {
    json!({ "provider": provider, "place": place, "settings": settings })
}

/// Returns a guest of the Mac `host`.
pub(crate) fn guest_of(host: &str) -> Value {
    let settings = json!({ "memory": "4GiB", "disk": "20GiB" });
    machine("hypervisor", host, settings)
}

/// Returns `locket.nix` of `files`, as nix prints it.
fn locket(files: &Files) -> Value {
    let hosts = files.hosts.iter().map(|(name, host)| {
        let machine = match name.as_str() {
            _ if in_the_cloud(files, name) => {
                let machine_type = match files.large && name == CLOUD {
                    true => LARGE,
                    false => "c4a-standard-1",
                };
                let settings = json!({ "zone": "us-central1-a", "machine-type": machine_type });
                machine("google-cloud", "acme", settings)
            }
            SPARE => guest_of(LAPTOP),
            _ => Value::Null,
        };
        let host = json!({
            "platform": platform(name),
            "machine": machine,
            "users": host.users,
        });
        (name.clone(), host)
    });
    let number = simulation::providers::google_cloud::NUMBER;
    let pool = "locket-example";
    let pools = format!("projects/{number}/locations/global/workloadIdentityPools");
    let bucket = files.storage.starts_with("gs://").then(|| {
        json!({
            "provider": "google-cloud",
            "place": "acme",
            "audience": format!("//iam.googleapis.com/{pools}/{pool}/providers/host-"),
            "settings": { "location": "us-central1", "number": number, "pool": pool },
        })
    });
    let mut accounts = json!({
        "cloudflare": { ZONE: {} },
        "google-cloud": { "acme": {} },
    });
    for (provider, own) in &files.accounts {
        accounts[provider] = own.clone();
    }
    json!({
        "name": NAME,
        "storage": { "address": files.storage, "bucket": bucket },
        "relay": files.relay,
        "builder": VM,
        "database": files.database,
        "proxy": CLOUD,
        "hosts": hosts.collect::<serde_json::Map<_, _>>(),
        "accounts": accounts,
    })
}

/// The providers that have what [`Files`] says in other words than those of their accounts.
pub(crate) const OWN: [&str; 3] = ["cloudflare", "google-cloud", "hypervisor"];

/// Returns what `nix eval` prints of `files`, whose proxy trusts `roots`.
fn printed(files: &Files, roots: &str) -> Value {
    let hosts = files.hosts.iter().map(|(name, host)| {
        let records = (files.records.iter())
            .filter(|_| name == CLOUD)
            .map(|(name, text)| (name.clone(), json!([{ "type": "TXT", "value": text }])));
        let mut serve = serde_json::Map::new();
        for ((hostname, public), port) in &files.ports {
            if port.host == *name {
                let forward = json!({ "port": port.to, "tls": port.tls, "proxy": port.proxy });
                let ports = serve.entry(hostname).or_insert_with(|| json!({}));
                ports[public.to_string()] = forward;
            }
        }
        let secret = files.secret.is_some() && host.users.contains(OTHER_USER);
        let secrets = match secret {
            true => json!({ PLACED: SECRET }),
            false => json!({}),
        };
        if name == CLOUD {
            let relaying = json!({ "443": schema::test::RELAYING });
            serve.insert(files.relay.clone(), relaying);
        }
        let (path, derivation) = system(name, host.revision);
        let evaluated = json!({
            "system": { "path": path, "derivation": derivation },
            "boots": (name != LAPTOP).then(|| boots(host.revision)),
            "platform": platform(name),
            "records": records.collect::<serde_json::Map<_, _>>(),
            "serve": serve,
            "secrets": secrets,
            "firewall": firewall(files, name),
        });
        (name.clone(), evaluated)
    });
    let mut components = own(files, roots);
    let apps = files.apps.iter();
    components.extend(apps.map(|(name, app)| (name.clone(), component(name, app))));
    let locket = locket(files);
    let providers = locket["accounts"].as_object().into_iter().flatten();
    let tokens = providers.map(|(provider, _)| {
        let file = format!("accounts/{provider}/token.secret");
        (provider.clone(), Value::from(file))
    });
    let tokens: serde_json::Map<_, _> = tokens.collect();
    let secret = files.secret.is_some().then(|| json!(SECRET));
    let sealed: Vec<Value> = tokens.values().cloned().chain(secret).collect();
    let images = simulation::published().into_iter();
    let images = images.map(|(platform, image)| (platform.to_string(), json!(image)));
    json!({
        "format": release(files),
        "locket": locket,
        "tokens": tokens,
        "sealed": sealed,
        "hosts": hosts.collect::<serde_json::Map<_, _>>(),
        "components": components,
        "images": images.collect::<serde_json::Map<_, _>>(),
    })
}

fn read<T: serde::de::DeserializeOwned>(json: Value) -> T {
    serde_json::from_value(json).expect("what nix prints")
}

impl simulation::Files for Evaluated {
    fn locket(&self) -> manifest::Locket {
        read(locket(&self.files()))
    }

    fn printed(&self) -> Result<manifest::Printed, String> {
        self.0.evaluations.fetch_add(1, Ordering::Relaxed);
        let mut printed = printed(&self.files(), &self.0.roots);
        if let Some(mistake) = *self.mistake() {
            (mistake.nix)(&mut printed);
        }
        Ok(read(printed))
    }

    fn component(&self, built: &StorePath) -> PathBuf {
        let (_, name) = built.as_str().split_once("-app-").expect("an app");
        let (app, _) = name.rsplit_once('-').expect("an app and its revision");
        let built = match app {
            GREETER => "app".to_owned(),
            app => format!("guest_{}", guest(app)),
        };
        workspace(&format!("target/wasm32-wasip3/release/{built}.wasm"))
    }
}

/// The revision of the system of every host in `files`, by its path.
pub(crate) fn systems(files: &Files) -> BTreeMap<StorePath, u32> {
    let systems = files.hosts.iter();
    let systems = systems.map(|(name, host)| (system(name, host.revision).0, host.revision));
    systems.collect()
}
