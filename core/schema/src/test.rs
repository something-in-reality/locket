//! The one locket of the tests, [`Declaration::default`], and the names of its hosts and users.
//!
//! It has three hosts: `laptop`, a Mac at which `user` sits; `vm`, which runs Linux and builds; and
//! `cloud`, which runs the database and is the proxy. The app `site` runs on `cloud` at `example.org`.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Root, Seed};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::declaration::{
    Builder, Component, Declaration, Forward, Host, Item, Made, Platform, Signed, Storage, System,
    Tls, World,
};
use crate::interface::http::HANDLER as HTTP_HANDLER;
use crate::kernel::{self, State, Status};
use crate::nix::{BASE32, Boots, PublicKey, SIGNER, StorePath};
use crate::resource::{At, Key};
use crate::{Caller, Hostname, Interface, Name, Retention, TopicName, interface, native};

/// The names of the hosts and the users, as text.
pub mod names {
    pub const LAPTOP: &str = "laptop";
    pub const VM: &str = "vm";
    pub const CLOUD: &str = "cloud";
    pub const USER: &str = "user";
    pub const OTHER_USER: &str = "other-user";
}

pub const LOCKET: Name = Name::from_static("test");

/// A Mac, which builds its own system.
pub const LAPTOP: Name = Name::from_static(names::LAPTOP);

/// The builder, which runs Linux.
pub const VM: Name = Name::from_static(names::VM);

/// The host of the database, and the proxy.
pub const CLOUD: Name = Name::from_static(names::CLOUD);

pub const SITE: Name = Name::from_static("site");

/// The forward of the relay, as `nix/modules/relay.nix` serves it.
pub const RELAYING: Forward = Forward {
    port: 7843,
    tls: Tls::Passthrough,
    proxy: false,
};

pub const HOSTNAME: Hostname = Hostname::from_static("example.org");

#[must_use]
pub fn root(seed: u64) -> Seed<Root> {
    let bytes = blake3::derive_key("locket 2026-12-08 test root seed", &seed.to_le_bytes());
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Seed::from_hex(&hex).expect("64 hex characters are a seed")
}

#[must_use]
pub fn path(name: &str) -> StorePath {
    let digest: String = blake3::hash(name.as_bytes()).as_bytes()[..32]
        .iter()
        .map(|byte| char::from(BASE32[usize::from(byte % 32)]))
        .collect();
    format!("/nix/store/{digest}-{name}")
        .parse()
        .expect("a digest of nix's base-32 alphabet and a name are a store path")
}

fn builder() -> Builder {
    let component = Name::from_static("builder");
    let seed = root(0).child(&LOCKET).child(&VM).component(&component);
    let name = format!("{LOCKET}-{VM}");
    Builder {
        host: VM,
        key: PublicKey::of(name, &seed.named_ed25519_key(SIGNER)),
    }
}

#[must_use]
pub fn system(name: &str) -> System {
    System {
        path: path(name),
        derivation: path(&format!("{name}.drv")),
    }
}

/// The locket at serial 1, without the components of the release, under the [`root`] of seed 0.
impl Default for Declaration {
    fn default() -> Declaration {
        let locket = root(0).child(&LOCKET);
        let host = |name: Name, platform: Platform, users: &[&str]| {
            let system = system(&format!("system-{name}-1"));
            let seed = locket.child(&name);
            let host = Host {
                id: seed.id(),
                recipient: format!("recipient of {name}"),
                platform,
                system: Some(system),
                boots: None,
                serve: BTreeMap::new(),
                users: users
                    .iter()
                    .map(|user| user.parse().expect("a user's name"))
                    .collect(),
            };
            (name, host)
        };
        let hosts = BTreeMap::from([
            host(CLOUD, Platform::Aarch64Linux, &[]),
            host(VM, Platform::Aarch64Linux, &[]),
            host(LAPTOP, Platform::Aarch64Darwin, &[names::USER]),
        ]);
        let every: Vec<Name> = hosts.keys().cloned().collect();
        let mut components = BTreeMap::new();
        let site = Component {
            world: World {
                imports: vec![interface::http::TYPES],
                exports: vec![HTTP_HANDLER],
            },
            hosts: vec![CLOUD],
            hostnames: vec![HOSTNAME],
            sealed: BTreeMap::new(),
            topics: BTreeMap::new(),
        };
        components.insert(SITE, site);
        components.extend(native::components(&every, &CLOUD));
        Declaration {
            locket: LOCKET,
            recipient: format!("recipient of {LOCKET}"),
            serial: 1,
            hosts,
            database: Some(CLOUD),
            storage: Some(Storage {
                address: "file:///srv/locket".to_owned(),
            }),
            builder: Some(builder()),
            proxy: Some(CLOUD),
            relay: None,
            resources: BTreeMap::new(),
            components,
            losing: BTreeSet::new(),
        }
    }
}

/// Returns the caller `user@laptop`.
#[must_use]
pub fn user() -> Caller {
    Caller::User {
        user: names::USER.parse().expect("a user's name"),
        host: LAPTOP,
    }
}

/// Returns the version of `component` in the tests' systems.
#[must_use]
pub fn version(component: &Name) -> StorePath {
    path(&format!("{component}.json"))
}

/// Returns the version of each component in the system of each host of `declaration`.
#[must_use]
pub fn versions(declaration: &Declaration) -> BTreeMap<Name, BTreeMap<Name, StorePath>> {
    let versions = |host: &Name| {
        let runs = declaration.runs(host).map(|(name, _)| name);
        let runs = runs.filter(|name| !native::is(name));
        runs.map(|name| (name.clone(), version(name))).collect()
    };
    let hosts = declaration.hosts.keys();
    hosts.map(|host| (host.clone(), versions(host))).collect()
}

/// Returns the status of `host` that runs each of its components.
#[must_use]
pub fn status(declaration: &Declaration, host: &Name) -> Status {
    Status {
        host: host.clone(),
        version: identity::VERSION.to_owned(),
        serial: Some(declaration.serial),
        digest: Some(Signed::draft(declaration, None).envelope.digest),
        components: (declaration.runs(host))
            .map(|(name, _)| {
                let version = (!native::is(name)).then(|| version(name));
                let state = State::Running;
                (name.clone(), kernel::Component { version, state })
            })
            .collect(),
        addresses: BTreeSet::new(),
    }
}

/// Returns the locket with something in every field of its declaration: each host serves a hostname of its own, the
/// database has the key of its bucket, the app `site` a secret and a topic, and the provider `dns` on `vm` makes a
/// record.
#[must_use]
pub fn filled() -> Declaration {
    let text = |text: &str| text.to_owned();
    let user = |name: &str| name.parse().expect("a user's name");
    let Declaration {
        mut hosts,
        mut components,
        builder,
        locket,
        recipient,
        ..
    } = Declaration::default();
    let forward = |port: u16, tls: Tls| Forward {
        port,
        tls,
        proxy: true,
    };
    for (name, host) in &mut hosts {
        let Host {
            id,
            recipient,
            platform,
            system,
            boots: _,
            serve: _,
            users: _,
        } = host.clone();
        let mail = format!("mail.{name}.example.org").parse();
        *host = Host {
            id,
            recipient,
            platform,
            system,
            boots: Some(Boots {
                kernel: Some(text("/nix/store/linux")),
                initrd: Some(text("/nix/store/initrd")),
                kernel_params: vec![text("quiet")],
                fstab: text("/dev/vda / ext4"),
            }),
            serve: BTreeMap::from([(
                mail.expect("a hostname"),
                [
                    (993, forward(1993, Tls::Terminate)),
                    (443, forward(1443, Tls::Passthrough)),
                ]
                .into(),
            )]),
            users: [names::USER, names::OTHER_USER].map(user).into(),
        };
    }
    let topic = |name: &'static str| TopicName::from_static(name);
    let item = |host: Name| Item(BTreeMap::from([(host, vec![0, 159, 146, 150])]));
    let site = Component {
        world: World {
            imports: vec![interface::database::READ, interface::database::WRITE],
            exports: vec![HTTP_HANDLER],
        },
        hosts: vec![CLOUD],
        hostnames: vec![HOSTNAME],
        sealed: [(text("key"), item(CLOUD))].into(),
        topics: [(topic("site.note.v1"), Retention::Period(60))].into(),
    };
    let dns = Component {
        world: World {
            imports: vec![interface::http::CLIENT, interface::database::WRITE],
            exports: vec![interface::controller::LOOK],
        },
        hosts: vec![VM],
        hostnames: vec![Hostname::from_static("dns.example.org")],
        sealed: [(text(crate::setting::TOKEN), item(VM))].into(),
        topics: [(topic("dns.zone.v1"), Retention::Forever)].into(),
    };
    let name = Name::from_static("dns");
    components.extend([(SITE, site), (name.clone(), dns)]);
    let database = components.get_mut(&native::DATABASE).expect("a component");
    database.sealed = [(text(Storage::KEY), item(CLOUD))].into();
    let record = [(text("record www.example.org A"), json!(["192.0.2.1"]))];
    let made = Made {
        versions: [(VM, version(&name))].into(),
        places: [(text("example.org"), record.into())].into(),
    };
    let lost = Key {
        host: VM,
        controller: name.clone(),
        resource: Some(At {
            place: text("example.org"),
            name: text("record www.example.org A"),
        }),
    };
    Declaration {
        locket,
        recipient,
        serial: 7,
        hosts,
        database: Some(CLOUD),
        storage: Some(Storage {
            address: text("gs://example"),
        }),
        builder,
        proxy: Some(CLOUD),
        relay: Some(Hostname::from_static("relay.example.org")),
        resources: [(name, made)].into(),
        components,
        losing: [lost].into(),
    }
}

/// The name of a field that no release has.
pub const UNKNOWN: &str = "x-unknown";

/// A field of a type, in the JSON of a value that has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The names on the way to it, with `*` for each key of a map.
    pub path: String,
    /// The JSON pointer to what has it, and its own name.
    pub of: String,
    pub name: String,
}

impl Field {
    /// Returns `json` without it.
    #[must_use]
    pub fn left_out(&self, json: &Value) -> Value {
        let mut json = json.clone();
        fields_at(&mut json, &self.of).remove(&self.name);
        json
    }
}

fn fields_at<'a>(json: &'a mut Value, pointer: &str) -> &'a mut Map<String, Value> {
    let of = json.pointer_mut(pointer).expect("it is there");
    of.as_object_mut().expect("an object")
}

/// Returns the value whose JSON is `json`.
pub fn read<T: DeserializeOwned>(json: &Value) -> Result<T, serde_json::Error> {
    serde_json::from_slice(json.to_string().as_bytes())
}

/// Returns each field in the JSON of `value`. An object is a type's, and no map, if one more name in it
/// changes nothing.
#[must_use]
pub fn fields<T: Serialize + DeserializeOwned + PartialEq>(value: &T) -> (Value, Vec<Field>) {
    let json = serde_json::to_value(value).expect("JSON");
    let mut fields = Vec::new();
    let mut unread = vec![(String::new(), String::new())];
    while let Some((path, pointer)) = unread.pop() {
        let at = json.pointer(&pointer).expect("it is there");
        let Some(object) = at.as_object() else {
            continue;
        };
        let mut more = json.clone();
        fields_at(&mut more, &pointer).insert(UNKNOWN.to_owned(), json!([{ UNKNOWN: 1 }]));
        let typed = read::<T>(&more).is_ok_and(|read| read == *value);
        for name in object.keys() {
            let shown = if typed { name } else { "*" };
            let path = format!("{path}.{shown}");
            if typed {
                fields.push(Field {
                    path: path.clone(),
                    of: pointer.clone(),
                    name: name.clone(),
                });
            }
            let escaped = name.replace('~', "~0").replace('/', "~1");
            unread.push((path, format!("{pointer}/{escaped}")));
        }
    }
    (json, fields)
}

/// A word that no release knows as anything but a text.
pub const WORD: &str = "a word of a later release!";

/// Returns the JSON of `value` with one of its words, or of the names in its maps, changed to [`WORD`], for
/// each, with the path to it.
#[must_use]
pub fn words<T: Serialize + DeserializeOwned + PartialEq>(value: &T) -> Vec<(String, Value)> {
    let (json, fields) = fields(value);
    let typed: BTreeSet<String> = fields.into_iter().map(|field| field.of).collect();
    let mut words = Vec::new();
    let mut unread = vec![(String::new(), String::new())];
    while let Some((path, pointer)) = unread.pop() {
        let changed = |change: &dyn Fn(&mut Value)| {
            let mut json = json.clone();
            change(json.pointer_mut(&pointer).expect("it is there"));
            json
        };
        match json.pointer(&pointer).expect("it is there") {
            Value::String(_) => words.push((path, changed(&|word| *word = json!(WORD)))),
            Value::Array(entries) => {
                let entries = 0..entries.len();
                unread.extend(entries.map(|at| (format!("{path}[]"), format!("{pointer}/{at}"))));
            }
            Value::Object(object) => {
                for name in object.keys() {
                    let map = !typed.contains(&pointer);
                    let path = format!("{path}.{}", if map { "*" } else { name });
                    if map {
                        let renamed = changed(&|object| {
                            let object = object.as_object_mut().expect("an object");
                            let entry = object.remove(name).expect("it is there");
                            object.insert(WORD.to_owned(), entry);
                        });
                        words.push((format!("{path} (name)"), renamed));
                    }
                    let escaped = name.replace('~', "~0").replace('/', "~1");
                    unread.push((path, format!("{pointer}/{escaped}")));
                }
            }
            _ => {}
        }
    }
    words
}

/// Returns the JSON of `value`, and the fields without which it is not read.
#[must_use]
pub fn shape<T: Serialize + DeserializeOwned + PartialEq>(value: &T) -> String {
    let (json, fields) = fields(value);
    let needed = fields.iter();
    let needed = needed.filter(|field| read::<T>(&field.left_out(&json)).is_err());
    let mut needed: Vec<&str> = needed.map(|field| field.path.as_str()).collect();
    needed.sort_unstable();
    format!("{json}\n  needs {}\n", needed.join(" "))
}

/// Returns `interface` at a major version that no release has.
#[must_use]
pub fn later_version(interface: &Interface) -> Interface {
    let later = format!("{}@99.0.0", interface.unversioned());
    later.parse().expect("an interface")
}

/// Returns the JSON of `declaration` as a later release may write it at most: each type has a field that this one does
/// not know, and each field that need not be there has another name.
#[must_use]
pub fn later(declaration: &Declaration) -> Value {
    let (json, fields) = fields(declaration);
    let mut later = json.clone();
    // What is deeper has its new name first, and is still found.
    let mut fields: Vec<Field> = fields.into_iter().collect();
    fields.sort_by_key(|field| std::cmp::Reverse(field.of.matches('/').count()));
    for field in &fields {
        let renamed = read::<Declaration>(&field.left_out(&json)).is_ok();
        let of = fields_at(&mut later, &field.of);
        of.insert(UNKNOWN.to_owned(), json!([{ UNKNOWN: 1 }]));
        if let Some(value) = renamed.then(|| of.remove(&field.name)).flatten() {
            of.insert(format!("{UNKNOWN}-{}", field.name), value);
        }
    }
    later
}
