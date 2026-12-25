//! [`Evaluated`]: the owner's files as nix evaluates them, in the JSON that it writes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use kernel::{Component, WASM};
use schema::Name;
use schema::declaration::Storage;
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

/// The sealed file with the key of the locket's bucket.
pub(crate) const KEY: &str = "accounts/google-cloud/storage.secret";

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
    /// The components of the release of locket in the machines' images.
    first: PathBuf,
}

impl Evaluated {
    pub(crate) fn new(files: Files, roots: String, first: PathBuf) -> Evaluated {
        Evaluated(Arc::new(State {
            files: Mutex::new(files),
            mistake: Mutex::new(None),
            evaluations: AtomicUsize::new(0),
            roots,
            first,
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

/// Returns what nix calls the system of `host` in `files`: its path and its derivation. Its name says the
/// revision of the host's configuration, that of each app on it, and each of [`OTHERS`] that has an account:
/// `system-vm-2+notes-1=github`.
pub(crate) fn system(files: &Files, host: &str) -> (StorePath, StorePath) {
    let mut name = format!("system-{host}-{}", files.hosts[host].revision);
    for (app, declared) in files.apps_on(host) {
        name.push_str(&format!("+{app}-{}", declared.revision));
    }
    for provider in others(files).filter(|_| host == VM) {
        name.push_str(&format!("={provider}"));
    }
    (path(&name), path(&format!("{name}.drv")))
}

/// Returns the file of the component `name`: an app at its `revision`, or one of the release of locket whose format
/// that is.
fn file(name: &str, revision: u32) -> StorePath {
    path(&format!("{name}-{revision}.json"))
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

/// Returns the components of locket's own on the hosts of `files`: each runs where it does in the fixture,
/// whose hosts have the names of the first three here. The fixture has no account of the providers in
/// [`OTHERS`], each of which runs where another of accounts does once the files have one of it.
fn own(files: &Files) -> serde_json::Map<String, Value> {
    let mut own = FIXTURE["components"].as_object().expect("a map").clone();
    for provider in others(files) {
        own.insert(provider.clone(), account());
    }
    for component in own.values_mut() {
        let runs = component["hosts"].as_array().expect("hosts").clone();
        let like = |host: &str| Value::from(if host == SPARE { CLOUD } else { host });
        let hosts = files.hosts.keys().filter(|host| runs.contains(&like(host)));
        component["hosts"] = hosts.cloned().collect();
    }
    own
}

/// Returns what every host knows of the app `name`.
fn app(name: &str, app: &App) -> Value {
    let hosts: BTreeSet<&String> = app.hosts.iter().collect();
    let topics = match name {
        GREETER => json!({}),
        _ => json!({ App::topic(name): "forever" }),
    };
    json!({
        "hosts": hosts,
        "hostnames": [App::hostname(name)],
        "world": world(name, app.revision),
        "topics": topics,
        "zones": false,
        "input": true,
    })
}

/// Returns the settings of the component `name`, whose file is of `revision`: those that make a guest the app `name`
/// at its revision, and for the proxy the internet of the simulation, with its `roots`.
fn settings(name: &str, revision: u32, roots: &str) -> Value {
    match name {
        "proxy" => json!({
            "directory": simulation::acme::url("directory"),
            "relay-access": "7841",
            "roots": roots,
        }),
        "nixos" | "nix-darwin" => {
            json!({ "confirm-timeout": "600", "folder": format!("/var/lib/locket/{name}") })
        }
        GREETER => json!({ "greeting": "hello" }),
        name if is_own(name) => json!({}),
        name => json!({ "release": revision.to_string(), "topic": App::topic(name) }),
    }
}

/// The provider of the template.
const PAPER: &str = "paper";

/// The providers of which the fixture has no account.
const OTHERS: [&str; 2] = ["github", PAPER];

/// Returns those of [`OTHERS`] that have an account.
fn others(files: &Files) -> impl Iterator<Item = &String> {
    let accounts = files.accounts.keys();
    accounts.filter(|provider| OTHERS.contains(&provider.as_str()))
}

/// Returns what every host knows of one of [`OTHERS`]: what the fixture has of another provider of accounts,
/// which are no zones.
fn account() -> Value {
    let mut account = FIXTURE["components"]["cloudflare"].clone();
    account["zones"] = json!(false);
    account["input"] = json!(true);
    account
}

fn is_own(name: &str) -> bool {
    OTHERS.contains(&name) || FIXTURE["components"].get(name).is_some()
}

/// Returns the world of the app `app` at `revision`: its guest's, less what it does not say.
fn world(app: &str, revision: u32) -> Value {
    if app == GREETER {
        return json!({ "imports": [], "exports": ["wasi:http/handler@0.3.2"] });
    }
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

/// Returns the revision of the host's configuration in the system at `path`: 0 for an image's.
pub(crate) fn revision(path: &StorePath) -> Option<u32> {
    let system = path.name().split(['+', '=']).next()?;
    revised(system).map(|(_, revision)| revision)
}

/// Returns the revision of `app` in the system at `path`, if it has it.
pub(crate) fn revision_of(app: &str, path: &StorePath) -> Option<u32> {
    let apps = path.name().split('=').next()?;
    let mut apps = apps.split('+').skip(1).filter_map(revised);
    apps.find_map(|(name, revision)| (name == app).then_some(revision))
}

fn revised(name: &str) -> Option<(&str, u32)> {
    let (name, revision) = name.rsplit_once('-')?;
    Some((name, revision.parse().ok()?))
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
    let bucket = files.storage.starts_with("gs://").then(|| {
        json!({
            "provider": "google-cloud",
            "place": "acme",
            "key": KEY,
            "settings": { "location": "us-central1" },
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

/// Returns the JSON that the flake of `files` writes for the command.
fn printed(files: &Files) -> Value {
    let mut components = own(files);
    let apps = files.apps.iter();
    components.extend(apps.map(|(name, declared)| (name.clone(), app(name, declared))));
    let locket = locket(files);
    let providers = locket["accounts"].as_object().into_iter().flatten();
    let tokens = providers.map(|(provider, _)| {
        let file = format!("accounts/{provider}/token.secret");
        (provider.clone(), json!({ "token": file }))
    });
    let tokens: serde_json::Map<_, _> = tokens.collect();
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
        let switcher = match name.as_str() {
            LAPTOP => "nix-darwin",
            _ => "nixos",
        };
        let mut of_system = serde_json::Map::new();
        if secret {
            of_system.insert(PLACED.to_owned(), json!(SECRET));
        }
        if files.storage.starts_with("gs://") {
            of_system.insert(Storage::KEY.to_owned(), json!(KEY));
        }
        let mut secrets = serde_json::Map::from_iter([(switcher.to_owned(), of_system.into())]);
        if name == VM {
            secrets.extend(tokens.clone());
        }
        for (app, _) in files.apps_on(name).filter(|(_, app)| app.opens) {
            secrets.insert(app.clone(), json!({ "token": SECRET }));
        }
        if name == CLOUD {
            let relaying = json!({ "443": schema::test::RELAYING });
            serve.insert(files.relay.clone(), relaying);
        }
        let runs = |component: &Value| {
            let hosts = component["hosts"].as_array().expect("hosts");
            hosts.iter().any(|host| host == name)
        };
        let runs = components.iter().filter(|(_, component)| runs(component));
        let runs = runs.map(|(component, _)| {
            let app = files.apps.get(component).map(|app| app.revision);
            let revision = app.unwrap_or(host.revision / RELEASED);
            (component.clone(), json!(file(component, revision)))
        });
        let (path, derivation) = system(files, name);
        let evaluated = json!({
            "system": { "path": path, "derivation": derivation },
            "components": runs.collect::<serde_json::Map<_, _>>(),
            "boots": (name != LAPTOP).then(|| boots(host.revision)),
            "platform": platform(name),
            "records": records.collect::<serde_json::Map<_, _>>(),
            "serve": serve,
            "secrets": secrets,
            "firewall": firewall(files, name),
            "warnings": [],
        });
        (name.clone(), evaluated)
    });
    let sealed = tokens.values().map(|of| of["token"].clone());
    let secret = files.secret.is_some().then(|| json!(SECRET));
    let key = files.storage.starts_with("gs://").then(|| json!(KEY));
    let sealed: Vec<Value> = sealed.chain(secret).chain(key).collect();
    let images = simulation::published().into_iter();
    let images = images.map(|(platform, image)| (platform.to_string(), json!(image)));
    let hosts: serde_json::Map<_, _> = hosts.collect();
    json!({
        "format": release(files),
        "locket": locket,
        "sealed": sealed,
        "hosts": hosts,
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
        let mut printed = printed(&self.files());
        if let Some(mistake) = *self.mistake() {
            (mistake.nix)(&mut printed);
        }
        Ok(read(printed))
    }

    fn component(&self, file: &StorePath) -> (Component, PathBuf) {
        let of = file.name().strip_suffix(".json").and_then(revised);
        let (name, revision) = of.expect("a component's file");
        let world = match name {
            name if OTHERS.contains(&name) => account()["world"].clone(),
            name if is_own(name) => FIXTURE["components"][name]["world"].clone(),
            app => world(app, revision),
        };
        let component = Component {
            package: PathBuf::from(path(&format!("{name}-{revision}")).as_str()),
            memory: if is_own(name) { 256 << 20 } else { 64 << 20 },
            settings: read(settings(name, revision, &self.0.roots)),
            world: read(world),
        };
        // One component switches each host.
        let crate_of = match name {
            "nixos" | "nix-darwin" => "system",
            name => name,
        };
        let built = |name| workspace("target/wasm32-wasip3/release").join(name);
        let wasm = match (name, revision) {
            (GREETER, _) => built("app.wasm".to_owned()),
            (PAPER, _) => workspace("target/guests/paper").join(WASM),
            (app, _) if !is_own(app) => built(format!("guest_{}.wasm", guest(app))),
            (_, 0) => self.0.first.join(crate_of).join(WASM),
            _ => workspace("target/components").join(crate_of).join(WASM),
        };
        (component, wasm)
    }

    fn image(&self, host: &Name) -> BTreeMap<Name, StorePath> {
        let components: &[&str] = match host.as_str() {
            LAPTOP => &["nix-darwin", "proxy"],
            _ => &["builder", "nixos", "proxy"],
        };
        let components = components.iter().map(|name| {
            let component = name.parse().expect("a component's name");
            (component, file(name, 0))
        });
        components.collect()
    }
}
