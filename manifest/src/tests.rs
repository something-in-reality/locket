//! The rules of the files, over the fixture locket of `nix/checks/fixture`.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use expect_test::expect;
use identity::{Credential, Names};
use p256::pkcs8::DecodePrivateKey as _;
use schema::declaration::{self, Grants, Machine, Mode, Platform, Setting, Sockets, Use, World};
use schema::interface::HTTP_HANDLER;
use schema::kernel::Status;
use schema::provider::bucket::BucketAccess;
use schema::provider::dns::{Kind, Record};
use schema::provider::machine::Ports;
use schema::{Event as _, Hostname, Name, Retention, TopicName, native};
use serde_json::json;
use wit_parser::{Resolve, WorldItem, WorldKey};

use crate::*;

/// What nix prints of the fixture locket.
const PRINTED: &str = include_str!("../../nix/checks/fixture/locket.json");

/// The sealed files the fixture's hosts read, each where its owner or a part of its host holds
/// it: the fixture's modules and users state them, and its directory holds none.
const SEALED: [&str; 4] = [
    "modules/base/host/secrets/sync-key.secret",
    "modules/mail/server/secrets/backup-key.secret",
    "modules/mail/server/secrets/resend-key.secret",
    "users/alice/secrets/token.secret",
];

/// The accounts: Cloudflare's zone `example.org`, and Google Cloud's `acme`, which holds
/// exeter's bucket `backup`, as the fixture's module `mail` states it.
const ACCOUNTS: [(&str, &str); 2] = [
    ("accounts/cloudflare/example.org.toml", ""),
    ("accounts/google-cloud/acme.toml", ""),
];

/// The fixture locket's name, `[locket] name` of its `locket.toml`.
const FIXTURE: Name = Name::from_static("fixture");

/// The hostname of the relay the starter states for the fixture, which issues its tokens.
const RELAY: &str = "relay.example.org";

/// The fixture's host of the log, the objects and the edge.
const EXETER: Name = Name::from_static("exeter");

/// The fixture's builder.
const ARM: Name = Name::from_static("arm");

/// The fixture's Mac.
const MAC: Name = Name::from_static("mac");

/// The app the starter places on exeter, as the canonical locket places `site`.
const SITE: Name = Name::from_static("site");

/// The flake reference of [`SITE`].
const SOURCE: &str = "github:alice/site";

/// The hostname [`SITE`] serves.
const HOSTNAME: Hostname = Hostname::from_static("example.org");

/// The components of the release, each a directory of `components/`.
const SECRETS: Name = Name::from_static("secrets");
const NIXOS: Name = Name::from_static("nixos");
const PROXY: Name = Name::from_static("reverse-proxy");
const CLOUDFLARE: Name = Name::from_static("cloudflare");
const GOOGLE_CLOUD: Name = Name::from_static("google-cloud");
const HYPERVISOR: Name = Name::from_static("hypervisor");

/// The settings the command gives its own kernel's components: the directories of images and of
/// guests.
const GIVEN: [(&str, &str); 2] = [("images", "/release/images"), ("guests", "/var/lib/guests")];

/// The fixture locket as a deploy reads it.
struct Fixture {
    /// What nix prints of it.
    printed: Printed,
    /// Its files.
    files: Files,
    /// What each component of the release states.
    release: BTreeMap<Name, Stated>,
    /// Its hosts and its app as nix evaluates them.
    evaluated: Evaluated,
    /// Each host's credential under the root seed of the simulation of seed 0.
    keys: Keys,
}

impl Fixture {
    /// Returns the fixture as nix prints it, with [`SEALED`] and [`ACCOUNTS`], the relay
    /// [`RELAY`], the app [`SITE`] on exeter, and the release of `components/`.
    fn new() -> Fixture {
        let printed: Printed = serde_json::from_str(PRINTED).expect("what nix prints");
        let mut files = Files::parse(&printed.lockets, ACCOUNTS, SEALED).expect("its files");
        let locket = files.lockets.get_mut(&FIXTURE).expect("the fixture");
        let relay = files::relay(RELAY, "locket.toml", "locket.relay").expect("a relay");
        locket.relay = Some(relay);
        let app = App {
            source: SOURCE.to_owned(),
            hosts: vec![EXETER],
            hostnames: vec![HOSTNAME],
        };
        locket.apps.insert(SITE, app);
        let mut evaluated = Evaluated::hosts(&printed).expect("the fixture's hosts");
        let flake = Flake {
            locked: SOURCE.to_owned(),
            built: schema::test::built("site", Platform::Aarch64Linux),
            world: World {
                imports: Vec::new(),
                exports: vec![HTTP_HANDLER.to_owned()],
            },
            component: None,
        };
        evaluated.apps.insert(SITE, flake);
        let root = schema::test::root(0);
        let credentials = (locket.hosts.keys())
            .map(|host| {
                let names = Names {
                    locket: FIXTURE,
                    host: host.clone(),
                };
                (host.clone(), Credential::new(&root, names, None))
            })
            .collect();
        Fixture {
            printed,
            files,
            release: release(),
            evaluated,
            keys: Keys {
                credentials,
                sealed: BTreeMap::new(),
            },
        }
    }

    /// Returns the fixture locket.
    fn locket(&mut self) -> &mut Locket {
        self.files.lockets.get_mut(&FIXTURE).expect("the fixture")
    }

    /// Returns `host` as the fixture's file states it.
    fn host(&mut self, host: &Name) -> &mut Host {
        self.locket()
            .hosts
            .get_mut(host)
            .expect("a host of the fixture")
    }

    /// Returns `host` as nix evaluates it.
    fn evaluation(&mut self, host: &Name) -> &mut Evaluation {
        let hosts = self.evaluated.hosts.get_mut(&FIXTURE);
        hosts
            .and_then(|hosts| hosts.get_mut(host))
            .expect("an evaluated host")
    }

    /// Returns the manifest of the fixture locket.
    fn manifest(&self) -> Manifest<'_> {
        let locket = &self.files.lockets[&FIXTURE];
        Manifest::new(&self.files, locket, &self.release, &self.evaluated)
    }

    /// Returns the declaration the fixture states.
    fn declare(&self) -> Result<Declared, Error> {
        self.manifest().declare(&self.keys)
    }
}

/// Returns what each component of `components/` states: its `component.toml`, and its world.
fn release() -> BTreeMap<Name, Stated> {
    let components = Path::new(env!("CARGO_MANIFEST_DIR")).join("../components");
    let directories = std::fs::read_dir(components).expect("the release's components");
    (directories)
        .map(|entry| {
            let directory = entry.expect("a component's directory").path();
            let name = directory.file_name().and_then(|name| name.to_str());
            let name = name.expect("a name").parse().expect("a component's name");
            let file = std::fs::read_to_string(directory.join(Component::FILE));
            let component = file
                .expect("its file")
                .parse()
                .expect("its `component.toml`");
            let world = world(&directory);
            (name, Stated { world, component })
        })
        .collect()
}

/// Returns the world the `world.wit` in `directory` states, as the command's `release::world`
/// resolves it: each import of an interface with a function, and each export.
fn world(directory: &Path) -> World {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(directory).expect("the world resolves");
    let world = resolve.select_world(&[package], None).expect("one world");
    let world = &resolve.worlds[world];
    let imported = |item: &WorldItem| {
        matches!(item, WorldItem::Interface { id, .. }
            if !resolve.interfaces[*id].functions.is_empty())
    };
    let exported = |item: &WorldItem| matches!(item, WorldItem::Interface { .. });
    let named = |key: &WorldKey| resolve.name_world_key(key);
    World {
        imports: (world.imports.iter())
            .filter(|(_, item)| imported(item))
            .map(|(key, _)| named(key))
            .collect(),
        exports: (world.exports.iter())
            .filter(|(_, item)| exported(item))
            .map(|(key, _)| named(key))
            .collect(),
    }
}

#[test]
fn the_fixture_declares_its_expected_declaration() {
    expect![[r#"
        Ok(
            Declared {
                declaration: Declaration {
                    locket: Name(
                        "fixture",
                    ),
                    serial: 0,
                    hosts: {
                        Name(
                            "arm",
                        ): Host {
                            id: Id<Host>(94c08a8c130bafe26de12e038e738cfb21a4198b875cc3a67477ad52be90dc01),
                            platform: Aarch64Linux,
                            system: Some(
                                Built {
                                    path: StorePath(
                                        "/nix/store/06s0li1kzfza8gsvnxl8dzzlp9q64d3w-system-arm",
                                    ),
                                    derivation: Derivation {
                                        path: StorePath(
                                            "/nix/store/1f3i8wrbnb3wyvdcl3h3vgc5csybwkij-system-arm.drv",
                                        ),
                                        platform: Aarch64Linux,
                                    },
                                },
                            ),
                            machine: None,
                            objects: None,
                            hostnames: {
                                Hostname(
                                    "site.example.org",
                                ): {
                                    8443: 3000,
                                },
                            },
                        },
                        Name(
                            "exeter",
                        ): Host {
                            id: Id<Host>(536b48740f6559a7a2c1b1cdf9dbfe04c8286d97e570c686f16b0b2c953fa752),
                            platform: X86_64Linux,
                            system: Some(
                                Built {
                                    path: StorePath(
                                        "/nix/store/0nyysf41yn7mk30f0hfd6kqm0r5ag6k4-system-exeter",
                                    ),
                                    derivation: Derivation {
                                        path: StorePath(
                                            "/nix/store/0ds94fqary02nccndh7wf4h7nb50afws-system-exeter.drv",
                                        ),
                                        platform: X86_64Linux,
                                    },
                                },
                            ),
                            machine: None,
                            objects: None,
                            hostnames: {
                                Hostname(
                                    "mail.example.org",
                                ): {
                                    25: 10025,
                                    443: 10443,
                                },
                            },
                        },
                        Name(
                            "mac",
                        ): Host {
                            id: Id<Host>(4dbcb91ccdb16a909ef2e8410eca15292056c1110cecdeec7e2bd50fe8cfb058),
                            platform: Aarch64Darwin,
                            system: Some(
                                Built {
                                    path: StorePath(
                                        "/nix/store/1ic134q3gdvdrcjw5z027fa322mfpbdz-system-mac",
                                    ),
                                    derivation: Derivation {
                                        path: StorePath(
                                            "/nix/store/1ckb4y43h7b5n6i701ammp7w8n1w17mn-system-mac.drv",
                                        ),
                                        platform: Aarch64Darwin,
                                    },
                                },
                            ),
                            machine: None,
                            objects: None,
                            hostnames: {},
                        },
                    },
                    logs: [
                        Name(
                            "exeter",
                        ),
                    ],
                    objects: [
                        Name(
                            "exeter",
                        ),
                    ],
                    builders: [
                        Name(
                            "arm",
                        ),
                        Name(
                            "exeter",
                        ),
                        Name(
                            "mac",
                        ),
                    ],
                    edges: [
                        Name(
                            "exeter",
                        ),
                    ],
                    components: {
                        Name(
                            "hypervisor",
                        ): Component {
                            source: Release,
                            world: World {
                                imports: [
                                    "wasi:config/store@0.2.0-rc.1",
                                    "wasi:clocks/system-clock@0.3.2",
                                    "wasi:filesystem/types@0.3.2",
                                    "wasi:filesystem/preopens@0.3.2",
                                ],
                                exports: [
                                    "locket:machine/provider@1.0.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {
                                "guests": Value(
                                    "/Library/Application Support/locket/guests",
                                ),
                            },
                            grants: Grants {
                                filesystem: {
                                    "/Library/Application Support/locket/guests": Write,
                                },
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {},
                                containers: {},
                            },
                            memory: 536870912,
                        },
                        Name(
                            "kernel",
                        ): Component {
                            source: Native,
                            world: World {
                                imports: [
                                    "locket:keyvalue/store@0.1.0",
                                    "locket:kernel/kernel@2.0.0",
                                ],
                                exports: [
                                    "locket:kernel/kernel@2.0.0",
                                    "locket:identity/identity@1.0.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {},
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {
                                    TopicName(
                                        "locket:declaration@2",
                                    ): {
                                        Read,
                                    },
                                    TopicName(
                                        "locket:diagnostic@1",
                                    ): {
                                        Produce,
                                    },
                                    TopicName(
                                        "locket:status@4",
                                    ): {
                                        Produce,
                                    },
                                },
                                containers: {},
                            },
                            memory: 0,
                        },
                        Name(
                            "log",
                        ): Component {
                            source: Native,
                            world: World {
                                imports: [
                                    "locket:keyvalue/watcher@0.1.0",
                                ],
                                exports: [
                                    "locket:log/log@1.0.0",
                                    "locket:keyvalue/store@0.1.0",
                                    "locket:keyvalue/atomics@0.1.0",
                                    "locket:keyvalue/batch@0.1.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {},
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {},
                                containers: {},
                            },
                            memory: 0,
                        },
                        Name(
                            "nix",
                        ): Component {
                            source: Release,
                            world: World {
                                imports: [
                                    "wasi:clocks/system-clock@0.3.2",
                                    "wasi:filesystem/types@0.3.2",
                                    "wasi:filesystem/preopens@0.3.2",
                                    "wasi:config/store@0.2.0-rc.1",
                                    "locket:keyvalue/store@0.1.0",
                                    "locket:keyvalue/atomics@0.1.0",
                                    "locket:proc/proc@1.0.0",
                                ],
                                exports: [
                                    "locket:keyvalue/watcher@0.1.0",
                                    "locket:nix/store@1.0.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {
                                    "/nix/var/nix/gcroots": Write,
                                },
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [
                                    "nix",
                                    "nix-store",
                                ],
                                keys: [],
                                audiences: [],
                                topics: {
                                    TopicName(
                                        "locket:build@2",
                                    ): {
                                        Produce,
                                        Read,
                                    },
                                    TopicName(
                                        "locket:declaration@2",
                                    ): {
                                        Read,
                                        Watch,
                                    },
                                },
                                containers: {},
                            },
                            memory: 67108864,
                        },
                        Name(
                            "nix-darwin",
                        ): Component {
                            source: Release,
                            world: World {
                                imports: [
                                    "wasi:clocks/system-clock@0.3.2",
                                    "wasi:filesystem/types@0.3.2",
                                    "wasi:filesystem/preopens@0.3.2",
                                    "wasi:config/store@0.2.0-rc.1",
                                    "locket:keyvalue/store@0.1.0",
                                    "locket:keyvalue/atomics@0.1.0",
                                    "locket:proc/proc@1.0.0",
                                    "locket:nix/store@1.0.0",
                                ],
                                exports: [
                                    "locket:keyvalue/watcher@0.1.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {
                                    "/nix/var/nix/gcroots": Write,
                                    "/var/log/locket": Read,
                                },
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [
                                    "nix",
                                    "nix-store",
                                    "nix-env",
                                    "readlink",
                                    "launchctl",
                                ],
                                keys: [],
                                audiences: [],
                                topics: {
                                    TopicName(
                                        "locket:declaration@2",
                                    ): {
                                        Watch,
                                    },
                                    TopicName(
                                        "locket:switch@3",
                                    ): {
                                        Produce,
                                        Read,
                                    },
                                },
                                containers: {},
                            },
                            memory: 67108864,
                        },
                        Name(
                            "nixos",
                        ): Component {
                            source: Release,
                            world: World {
                                imports: [
                                    "wasi:clocks/system-clock@0.3.2",
                                    "wasi:filesystem/types@0.3.2",
                                    "wasi:filesystem/preopens@0.3.2",
                                    "wasi:config/store@0.2.0-rc.1",
                                    "locket:keyvalue/store@0.1.0",
                                    "locket:keyvalue/atomics@0.1.0",
                                    "locket:proc/proc@1.0.0",
                                    "locket:nix/store@1.0.0",
                                ],
                                exports: [
                                    "locket:keyvalue/watcher@0.1.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                            ],
                            hostnames: [],
                            settings: {
                                "confirm-timeout": Value(
                                    "600",
                                ),
                            },
                            grants: Grants {
                                filesystem: {
                                    "/nix/store": Read,
                                    "/nix/var/nix/gcroots": Write,
                                    "/proc/sys/kernel/random": Read,
                                },
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [
                                    "nix",
                                    "nix-store",
                                    "nix-env",
                                    "readlink",
                                    "systemctl",
                                    "systemd-run",
                                    "journalctl",
                                    "systemd-bless-boot",
                                ],
                                keys: [],
                                audiences: [],
                                topics: {
                                    TopicName(
                                        "locket:declaration@2",
                                    ): {
                                        Watch,
                                    },
                                    TopicName(
                                        "locket:switch@3",
                                    ): {
                                        Produce,
                                        Read,
                                    },
                                },
                                containers: {},
                            },
                            memory: 67108864,
                        },
                        Name(
                            "object",
                        ): Component {
                            source: Native,
                            world: World {
                                imports: [
                                    "locket:keyvalue/store@0.1.0",
                                    "locket:object/object@1.0.0",
                                ],
                                exports: [
                                    "locket:blobstore/types@0.1.0",
                                    "locket:blobstore/container@0.1.0",
                                    "locket:blobstore/blobstore@0.1.0",
                                    "locket:object/object@1.0.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {},
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {},
                                containers: {},
                            },
                            memory: 0,
                        },
                        Name(
                            "proc",
                        ): Component {
                            source: Native,
                            world: World {
                                imports: [],
                                exports: [
                                    "locket:proc/proc@1.0.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {},
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {},
                                containers: {},
                            },
                            memory: 0,
                        },
                        Name(
                            "reverse-proxy",
                        ): Component {
                            source: Release,
                            world: World {
                                imports: [
                                    "wasi:sockets/types@0.3.2",
                                    "wasi:http/types@0.3.2",
                                    "wasi:http/handler@0.3.2",
                                    "wasi:http/client@0.3.2",
                                    "wasi:config/store@0.2.0-rc.1",
                                    "wasi:clocks/system-clock@0.3.2",
                                    "wasi:filesystem/types@0.3.2",
                                    "wasi:filesystem/preopens@0.3.2",
                                    "locket:keyvalue/store@0.1.0",
                                    "locket:identity/identity@1.0.0",
                                ],
                                exports: [
                                    "wasi:cli/run@0.3.2",
                                    "wasi:http/handler@0.3.2",
                                    "locket:keyvalue/watcher@0.1.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                            ],
                            hostnames: [],
                            settings: {
                                "account-key": Sealed(
                                    {
                                        Name(
                                            "arm",
                                        ): [
                                            0,
                                            129,
                                            2,
                                            9,
                                            152,
                                            83,
                                            239,
                                            102,
                                            171,
                                            111,
                                            217,
                                            52,
                                            227,
                                            190,
                                            38,
                                            85,
                                            199,
                                            32,
                                            128,
                                            191,
                                            76,
                                            215,
                                            23,
                                            63,
                                            78,
                                            184,
                                            253,
                                            192,
                                            107,
                                            43,
                                            73,
                                            152,
                                            202,
                                            44,
                                            56,
                                            242,
                                            191,
                                            252,
                                            172,
                                            229,
                                            221,
                                            223,
                                            139,
                                            163,
                                            179,
                                            34,
                                            100,
                                            57,
                                            232,
                                            163,
                                            141,
                                            30,
                                            246,
                                            179,
                                            14,
                                            62,
                                            245,
                                            59,
                                            108,
                                            236,
                                            239,
                                            22,
                                            199,
                                            142,
                                            13,
                                            155,
                                            75,
                                            23,
                                            203,
                                            90,
                                            87,
                                            148,
                                            47,
                                            194,
                                            194,
                                            193,
                                            112,
                                            72,
                                            240,
                                            195,
                                            44,
                                            211,
                                            224,
                                            90,
                                            61,
                                            186,
                                            160,
                                            78,
                                            16,
                                            7,
                                            45,
                                            22,
                                            91,
                                            104,
                                            113,
                                            8,
                                            221,
                                            82,
                                            63,
                                            82,
                                            223,
                                            159,
                                            13,
                                            105,
                                            188,
                                            118,
                                            167,
                                            9,
                                            110,
                                            39,
                                            255,
                                            126,
                                            39,
                                            205,
                                            205,
                                            239,
                                            90,
                                            193,
                                            72,
                                            109,
                                            118,
                                            181,
                                            150,
                                            208,
                                            121,
                                            59,
                                            248,
                                            153,
                                            138,
                                            154,
                                            241,
                                            60,
                                            201,
                                            85,
                                            178,
                                            70,
                                            105,
                                            113,
                                            82,
                                            210,
                                            104,
                                            195,
                                            152,
                                            8,
                                            192,
                                            190,
                                            145,
                                            120,
                                            145,
                                            98,
                                            51,
                                            204,
                                            104,
                                            143,
                                            7,
                                            99,
                                            62,
                                            0,
                                            240,
                                            26,
                                            103,
                                            183,
                                            197,
                                            34,
                                            234,
                                            66,
                                            108,
                                            234,
                                            242,
                                            223,
                                            179,
                                            64,
                                            72,
                                            230,
                                            225,
                                            177,
                                            19,
                                            90,
                                            102,
                                            218,
                                            240,
                                            10,
                                            140,
                                            154,
                                            184,
                                            238,
                                            160,
                                            91,
                                            230,
                                            213,
                                            132,
                                            156,
                                            152,
                                            171,
                                            204,
                                            222,
                                            121,
                                            117,
                                            138,
                                            98,
                                            144,
                                            238,
                                            129,
                                            188,
                                            26,
                                            171,
                                            60,
                                            81,
                                            75,
                                            183,
                                            177,
                                            211,
                                            110,
                                            109,
                                            22,
                                            241,
                                            191,
                                            16,
                                            19,
                                            168,
                                            245,
                                            88,
                                            47,
                                            9,
                                            155,
                                            23,
                                            42,
                                            156,
                                            16,
                                            70,
                                            205,
                                            98,
                                            65,
                                            187,
                                            174,
                                            230,
                                            99,
                                            55,
                                            153,
                                            152,
                                            0,
                                            214,
                                            32,
                                            177,
                                            183,
                                            96,
                                            186,
                                            151,
                                            222,
                                            128,
                                            248,
                                            223,
                                            204,
                                            243,
                                            121,
                                            2,
                                            148,
                                            69,
                                            62,
                                            230,
                                        ],
                                        Name(
                                            "exeter",
                                        ): [
                                            0,
                                            129,
                                            2,
                                            34,
                                            193,
                                            217,
                                            76,
                                            48,
                                            200,
                                            70,
                                            77,
                                            56,
                                            58,
                                            247,
                                            1,
                                            91,
                                            39,
                                            232,
                                            108,
                                            129,
                                            159,
                                            184,
                                            190,
                                            134,
                                            107,
                                            254,
                                            21,
                                            212,
                                            216,
                                            148,
                                            194,
                                            121,
                                            161,
                                            239,
                                            6,
                                            163,
                                            1,
                                            141,
                                            5,
                                            196,
                                            171,
                                            150,
                                            169,
                                            1,
                                            135,
                                            119,
                                            97,
                                            197,
                                            79,
                                            63,
                                            30,
                                            155,
                                            164,
                                            247,
                                            117,
                                            35,
                                            2,
                                            130,
                                            75,
                                            60,
                                            138,
                                            76,
                                            53,
                                            111,
                                            69,
                                            6,
                                            132,
                                            130,
                                            116,
                                            203,
                                            251,
                                            247,
                                            127,
                                            20,
                                            233,
                                            215,
                                            203,
                                            216,
                                            237,
                                            144,
                                            101,
                                            3,
                                            108,
                                            179,
                                            13,
                                            28,
                                            231,
                                            6,
                                            164,
                                            63,
                                            193,
                                            7,
                                            29,
                                            210,
                                            208,
                                            208,
                                            91,
                                            20,
                                            187,
                                            186,
                                            208,
                                            109,
                                            62,
                                            55,
                                            115,
                                            33,
                                            41,
                                            138,
                                            119,
                                            103,
                                            137,
                                            248,
                                            158,
                                            73,
                                            229,
                                            122,
                                            143,
                                            128,
                                            221,
                                            209,
                                            214,
                                            97,
                                            9,
                                            243,
                                            206,
                                            64,
                                            38,
                                            139,
                                            89,
                                            189,
                                            103,
                                            202,
                                            191,
                                            160,
                                            189,
                                            28,
                                            188,
                                            253,
                                            228,
                                            147,
                                            99,
                                            37,
                                            127,
                                            235,
                                            145,
                                            85,
                                            96,
                                            143,
                                            44,
                                            205,
                                            44,
                                            169,
                                            58,
                                            8,
                                            208,
                                            205,
                                            112,
                                            25,
                                            135,
                                            236,
                                            103,
                                            242,
                                            191,
                                            210,
                                            102,
                                            55,
                                            37,
                                            227,
                                            43,
                                            161,
                                            18,
                                            240,
                                            163,
                                            102,
                                            1,
                                            152,
                                            149,
                                            79,
                                            15,
                                            24,
                                            113,
                                            173,
                                            160,
                                            26,
                                            79,
                                            179,
                                            21,
                                            16,
                                            226,
                                            184,
                                            80,
                                            41,
                                            64,
                                            239,
                                            217,
                                            54,
                                            168,
                                            24,
                                            231,
                                            241,
                                            47,
                                            165,
                                            168,
                                            57,
                                            65,
                                            218,
                                            244,
                                            223,
                                            203,
                                            65,
                                            145,
                                            175,
                                            196,
                                            201,
                                            157,
                                            254,
                                            158,
                                            115,
                                            32,
                                            51,
                                            122,
                                            137,
                                            202,
                                            173,
                                            97,
                                            75,
                                            83,
                                            232,
                                            158,
                                            224,
                                            216,
                                            43,
                                            144,
                                            183,
                                            7,
                                            85,
                                            38,
                                            39,
                                            164,
                                            4,
                                            52,
                                            81,
                                            193,
                                            32,
                                            110,
                                            171,
                                            102,
                                            32,
                                            3,
                                            174,
                                            2,
                                            16,
                                            195,
                                            88,
                                            111,
                                            95,
                                            55,
                                            139,
                                            190,
                                            153,
                                        ],
                                    },
                                ),
                                "acme": Value(
                                    "https://acme-v02.api.letsencrypt.org/directory",
                                ),
                                "http": Value(
                                    "80",
                                ),
                                "https": Value(
                                    "443",
                                ),
                                "relay-access": Value(
                                    "7844",
                                ),
                                "relay-https": Value(
                                    "127.0.0.1:7843",
                                ),
                                "relay-key": Sealed(
                                    {
                                        Name(
                                            "arm",
                                        ): [
                                            0,
                                            129,
                                            2,
                                            44,
                                            250,
                                            76,
                                            4,
                                            141,
                                            72,
                                            215,
                                            128,
                                            118,
                                            191,
                                            65,
                                            94,
                                            143,
                                            105,
                                            197,
                                            241,
                                            253,
                                            197,
                                            193,
                                            105,
                                            252,
                                            31,
                                            239,
                                            41,
                                            113,
                                            151,
                                            68,
                                            150,
                                            151,
                                            28,
                                            91,
                                            121,
                                            101,
                                            174,
                                            150,
                                            74,
                                            19,
                                            193,
                                            186,
                                            4,
                                            162,
                                            54,
                                            182,
                                            177,
                                            236,
                                            180,
                                            197,
                                            172,
                                            109,
                                            53,
                                            10,
                                            187,
                                            234,
                                            33,
                                            241,
                                            12,
                                            71,
                                            214,
                                            57,
                                            241,
                                            163,
                                            20,
                                            25,
                                            163,
                                            65,
                                            177,
                                            74,
                                            104,
                                            63,
                                            98,
                                            245,
                                            141,
                                            23,
                                            237,
                                            66,
                                            14,
                                            233,
                                            117,
                                            179,
                                            182,
                                            190,
                                            116,
                                            169,
                                            156,
                                            96,
                                            124,
                                            202,
                                            75,
                                            55,
                                            135,
                                            64,
                                            158,
                                            200,
                                            139,
                                            67,
                                            122,
                                            128,
                                            59,
                                            166,
                                            18,
                                            105,
                                            94,
                                            12,
                                            107,
                                            88,
                                            199,
                                            190,
                                            53,
                                            129,
                                            59,
                                            54,
                                            169,
                                            61,
                                            205,
                                            156,
                                            11,
                                            73,
                                            25,
                                            129,
                                            47,
                                            117,
                                            133,
                                            206,
                                            105,
                                            30,
                                            203,
                                            194,
                                            62,
                                            145,
                                            140,
                                            78,
                                            40,
                                            167,
                                            152,
                                            46,
                                            93,
                                            209,
                                            222,
                                            36,
                                            27,
                                            180,
                                            222,
                                            143,
                                            219,
                                            89,
                                            178,
                                            189,
                                            206,
                                            64,
                                            63,
                                            64,
                                            227,
                                            231,
                                            71,
                                            11,
                                            163,
                                            226,
                                            171,
                                            194,
                                            135,
                                            34,
                                            208,
                                            118,
                                            160,
                                            173,
                                            188,
                                            86,
                                            170,
                                            82,
                                            232,
                                            217,
                                            48,
                                            163,
                                            72,
                                            78,
                                            230,
                                            174,
                                            129,
                                            152,
                                            58,
                                            6,
                                            200,
                                            56,
                                            14,
                                            204,
                                            94,
                                            28,
                                            203,
                                            176,
                                            168,
                                            183,
                                            134,
                                            115,
                                            32,
                                            216,
                                            143,
                                            9,
                                            63,
                                            2,
                                            174,
                                            31,
                                            70,
                                            196,
                                            237,
                                            107,
                                            249,
                                            27,
                                            201,
                                            118,
                                            141,
                                            168,
                                            117,
                                            51,
                                            14,
                                            227,
                                            101,
                                            62,
                                            186,
                                            141,
                                            68,
                                            188,
                                            59,
                                            207,
                                            161,
                                            230,
                                            238,
                                            225,
                                            121,
                                            221,
                                            6,
                                            100,
                                            0,
                                            27,
                                            36,
                                            226,
                                            208,
                                            167,
                                            229,
                                            9,
                                            56,
                                            74,
                                            111,
                                            187,
                                            209,
                                            207,
                                            110,
                                            142,
                                            104,
                                            240,
                                            252,
                                            153,
                                            10,
                                            217,
                                            12,
                                            89,
                                            63,
                                            229,
                                        ],
                                        Name(
                                            "exeter",
                                        ): [
                                            0,
                                            129,
                                            2,
                                            125,
                                            221,
                                            139,
                                            94,
                                            134,
                                            71,
                                            18,
                                            111,
                                            32,
                                            94,
                                            176,
                                            90,
                                            27,
                                            149,
                                            222,
                                            234,
                                            199,
                                            241,
                                            154,
                                            31,
                                            9,
                                            77,
                                            248,
                                            238,
                                            38,
                                            197,
                                            151,
                                            156,
                                            110,
                                            188,
                                            111,
                                            105,
                                            55,
                                            250,
                                            21,
                                            40,
                                            141,
                                            79,
                                            29,
                                            107,
                                            170,
                                            234,
                                            139,
                                            139,
                                            254,
                                            116,
                                            102,
                                            152,
                                            239,
                                            216,
                                            110,
                                            159,
                                            226,
                                            11,
                                            70,
                                            16,
                                            182,
                                            33,
                                            35,
                                            158,
                                            212,
                                            90,
                                            190,
                                            174,
                                            207,
                                            214,
                                            166,
                                            73,
                                            50,
                                            210,
                                            156,
                                            18,
                                            3,
                                            13,
                                            96,
                                            217,
                                            75,
                                            51,
                                            195,
                                            97,
                                            242,
                                            36,
                                            159,
                                            119,
                                            158,
                                            156,
                                            184,
                                            120,
                                            207,
                                            62,
                                            187,
                                            105,
                                            76,
                                            78,
                                            81,
                                            29,
                                            151,
                                            199,
                                            169,
                                            235,
                                            111,
                                            132,
                                            219,
                                            62,
                                            91,
                                            195,
                                            18,
                                            113,
                                            153,
                                            10,
                                            187,
                                            72,
                                            168,
                                            193,
                                            118,
                                            19,
                                            177,
                                            231,
                                            220,
                                            183,
                                            150,
                                            20,
                                            233,
                                            177,
                                            102,
                                            46,
                                            204,
                                            103,
                                            250,
                                            23,
                                            37,
                                            203,
                                            16,
                                            76,
                                            100,
                                            13,
                                            16,
                                            203,
                                            153,
                                            181,
                                            116,
                                            156,
                                            83,
                                            242,
                                            46,
                                            137,
                                            253,
                                            55,
                                            72,
                                            124,
                                            209,
                                            28,
                                            177,
                                            94,
                                            83,
                                            226,
                                            98,
                                            196,
                                            64,
                                            126,
                                            25,
                                            122,
                                            145,
                                            42,
                                            62,
                                            112,
                                            138,
                                            209,
                                            163,
                                            75,
                                            251,
                                            48,
                                            9,
                                            240,
                                            66,
                                            40,
                                            37,
                                            155,
                                            106,
                                            52,
                                            30,
                                            171,
                                            1,
                                            141,
                                            253,
                                            64,
                                            128,
                                            11,
                                            190,
                                            5,
                                            57,
                                            222,
                                            198,
                                            217,
                                            25,
                                            185,
                                            25,
                                            208,
                                            249,
                                            209,
                                            52,
                                            238,
                                            95,
                                            90,
                                            38,
                                            213,
                                            180,
                                            64,
                                            105,
                                            45,
                                            22,
                                            27,
                                            51,
                                            218,
                                            219,
                                            212,
                                            46,
                                            78,
                                            98,
                                            149,
                                            246,
                                            53,
                                            106,
                                            234,
                                            215,
                                            244,
                                            0,
                                            224,
                                            158,
                                            112,
                                            164,
                                            163,
                                            60,
                                            220,
                                            117,
                                            28,
                                            239,
                                            98,
                                            19,
                                            230,
                                            70,
                                            238,
                                            33,
                                            76,
                                            44,
                                            58,
                                            98,
                                            12,
                                            136,
                                            1,
                                            73,
                                            212,
                                            209,
                                            225,
                                            245,
                                            141,
                                            112,
                                        ],
                                    },
                                ),
                            },
                            grants: Grants {
                                filesystem: {},
                                state: true,
                                sockets: Sockets {
                                    listen: [
                                        80,
                                        443,
                                    ],
                                    loopback: [
                                        7844,
                                    ],
                                    connect: [
                                        "127.0.0.1:7843",
                                    ],
                                    hostnames: true,
                                },
                                http: [
                                    "acme-v02.api.letsencrypt.org",
                                ],
                                proc: [],
                                keys: [
                                    "account-key",
                                    "relay-key",
                                ],
                                audiences: [],
                                topics: {
                                    TopicName(
                                        "locket:certificate@1",
                                    ): {
                                        Produce,
                                        Read,
                                        Watch,
                                    },
                                    TopicName(
                                        "locket:declaration@2",
                                    ): {
                                        Read,
                                        Watch,
                                    },
                                },
                                containers: {},
                            },
                            memory: 67108864,
                        },
                        Name(
                            "secrets",
                        ): Component {
                            source: Release,
                            world: World {
                                imports: [
                                    "wasi:config/store@0.2.0-rc.1",
                                    "wasi:clocks/system-clock@0.3.2",
                                    "wasi:filesystem/types@0.3.2",
                                    "wasi:filesystem/preopens@0.3.2",
                                    "locket:identity/identity@1.0.0",
                                ],
                                exports: [
                                    "wasi:cli/run@0.3.2",
                                    "locket:secrets/opener@1.0.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {
                                    "/run/secrets": Write,
                                },
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {},
                                containers: {},
                            },
                            memory: 67108864,
                        },
                        Name(
                            "site",
                        ): Component {
                            source: Store(
                                Built {
                                    path: StorePath(
                                        "/nix/store/d8555avyw4dhj5fwg2ip9c0glrxgxs8s-site",
                                    ),
                                    derivation: Derivation {
                                        path: StorePath(
                                            "/nix/store/dpwr4m3frkjnzy0n4bmcyrd66kr74cgc-site.drv",
                                        ),
                                        platform: Aarch64Linux,
                                    },
                                },
                            ),
                            world: World {
                                imports: [],
                                exports: [
                                    "wasi:http/handler@0.3.2",
                                ],
                            },
                            hosts: [
                                Name(
                                    "exeter",
                                ),
                            ],
                            hostnames: [
                                Hostname(
                                    "example.org",
                                ),
                            ],
                            settings: {},
                            grants: Grants {
                                filesystem: {},
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {},
                                containers: {},
                            },
                            memory: 67108864,
                        },
                        Name(
                            "ssh",
                        ): Component {
                            source: Native,
                            world: World {
                                imports: [],
                                exports: [
                                    "locket:ssh/ssh@1.0.0",
                                ],
                            },
                            hosts: [
                                Name(
                                    "arm",
                                ),
                                Name(
                                    "exeter",
                                ),
                                Name(
                                    "mac",
                                ),
                            ],
                            hostnames: [],
                            settings: {},
                            grants: Grants {
                                filesystem: {},
                                state: false,
                                sockets: Sockets {
                                    listen: [],
                                    loopback: [],
                                    connect: [],
                                    hostnames: false,
                                },
                                http: [],
                                proc: [],
                                keys: [],
                                audiences: [],
                                topics: {},
                                containers: {},
                            },
                            memory: 0,
                        },
                    },
                    topics: {
                        TopicName(
                            "locket:build@2",
                        ): Period(
                            2592000,
                        ),
                        TopicName(
                            "locket:certificate@1",
                        ): Compact,
                        TopicName(
                            "locket:declaration@2",
                        ): Forever,
                        TopicName(
                            "locket:diagnostic@1",
                        ): Period(
                            2592000,
                        ),
                        TopicName(
                            "locket:status@4",
                        ): Compact,
                        TopicName(
                            "locket:switch@3",
                        ): Period(
                            2592000,
                        ),
                    },
                },
                machines: {},
                buckets: {
                    Name(
                        "google-cloud",
                    ): {
                        "acme": [
                            Bucket {
                                host: "exeter",
                                name: "backup",
                                writer: "component:secrets@exeter",
                                key: "{\"alg\":\"ES256\",\"crv\":\"P-256\",\"kid\":\"N0SjErjCSBtenNK-oCLDTIA-_-yhelK6i3I_FeAbjHo\",\"kty\":\"EC\",\"use\":\"sig\",\"x\":\"Lj3fC7KQCTbcP9ys7hCX_dWTZu84sv6FgopQFTf4NcQ\",\"y\":\"Nm1t78kfxJ931aHpdRCAUk_LGRmLHmOyAJ9vwjCcRbs\"}",
                                issuer: "https://relay.example.org",
                                directory: "/run/secrets/buckets/backup",
                            },
                        ],
                    },
                },
                notes: [],
            },
        )
    "#]].assert_debug_eq(&Fixture::new().declare());
}

#[test]
fn the_declaration_is_a_function_of_the_files_and_what_exists() {
    assert_eq!(Fixture::new().declare(), Fixture::new().declare());
}

#[test]
fn locket_toml_or_a_chain_but_not_both() {
    let read = |name: &str, file: &str, stated| {
        let read = Read {
            file: file.to_owned(),
            stated,
        };
        (name.to_owned(), read)
    };
    let lockets = BTreeMap::from([
        read(
            "home",
            "locket.toml",
            json!({ "locket": { "name": "home" } }),
        ),
        read("work", "chain/work.toml", json!({})),
    ]);
    assert_eq!(Files::parse(&lockets, [], []), Err(Error::Lockets));
    assert_eq!(Files::parse(&BTreeMap::new(), [], []), Err(Error::Lockets));
}

#[test]
fn a_chain_file_is_named_by_its_stem_alone() {
    let read = Read {
        file: "chain/work.toml".to_owned(),
        stated: json!({ "locket": { "name": "work" } }),
    };
    let lockets = BTreeMap::from([("work".to_owned(), read)]);
    let named = Error::Named("chain/work.toml".to_owned());
    assert_eq!(Files::parse(&lockets, [], []), Err(named));
}

#[test]
fn a_locket_is_named_where_the_files_state_several() {
    let read = |name: &str| {
        let file = format!("chain/{name}.toml");
        let read = Read {
            file,
            stated: json!({}),
        };
        (name.to_owned(), read)
    };
    let lockets = BTreeMap::from([read("home"), read("work")]);
    let files = Files::parse(&lockets, [], []).expect("a chain");
    let several = vec![Name::from_static("home"), Name::from_static("work")];
    assert_eq!(files.locket(None), Err(Error::Several(several)));
    let other = Name::from_static("other");
    assert_eq!(files.locket(Some(&other)), Err(Error::NoLocket(other)));
}

#[test]
fn invalid_toml_is_refused_at_its_line() {
    let refused = "memory = \"64 MiB\"\n[grants\nproc = []\n".parse::<Component>();
    assert_matches!(refused, Err(Error::Syntax { line: 2, .. }));
}

#[test]
fn an_unknown_key_is_refused_with_its_path() {
    let mut printed = Fixture::new().printed;
    let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
    fixture.stated["hosts"]["exeter"]["colour"] = json!("blue");
    let refused = Files::parse(&printed.lockets, [], []);
    assert_matches!(
        refused,
        Err(Error::Value { file, key, .. }) if file == "locket.toml" && key == "hosts.exeter.colour"
    );
}

#[test]
fn a_path_of_no_locket_file_is_refused() {
    let printed = Fixture::new().printed;
    for path in [
        "accounts/cloudflare/example.org.json",
        "accounts/cloudflare.toml",
    ] {
        let refused = Files::parse(&printed.lockets, [(path, "")], []);
        assert_eq!(refused, Err(Error::Unknown(path.to_owned())));
    }
}

#[test]
fn a_sealed_file_at_no_owner_is_refused() {
    for path in [
        "users/alice/home/.netrc.secret",
        "modules/mail/secrets/resend-key.secret",
        "accounts/cloudflare/key.secret",
    ] {
        assert_matches!(
            SecretFile::try_from(Path::new(path)),
            Err(Error::Grammar(_))
        );
    }
    for path in SEALED
        .into_iter()
        .chain(["accounts/cloudflare/token.secret"])
    {
        let file = SecretFile::try_from(Path::new(path)).expect("a sealed file");
        assert_eq!(file.to_string(), path);
    }
}

#[test]
fn secret_and_user_names_follow_their_grammar() {
    for name in ["resend-key", "0.key", "a_b"] {
        assert_eq!(
            name.parse::<SecretName>()
                .expect("a secret's name")
                .as_str(),
            name
        );
    }
    for refused in ["", ".key", "-key", "Key", "a/b"] {
        assert_matches!(refused.parse::<SecretName>(), Err(Error::Grammar(_)));
    }
    let longest = "a".repeat(32);
    for name in ["alice", "_build", "a-1", longest.as_str()] {
        assert_eq!(
            name.parse::<UserName>().expect("a user's name").as_str(),
            name
        );
    }
    let long = "a".repeat(33);
    for refused in ["", "Alice", "1alice", "a.b", long.as_str()] {
        assert_matches!(refused.parse::<UserName>(), Err(Error::Grammar(_)));
    }
}

#[test]
fn a_module_entry_takes_one_part_or_every_part() {
    let (mail, web) = (Name::from_static("mail"), Name::from_static("web"));
    let (server, dmarc) = (Name::from_static("server"), Name::from_static("dmarc"));
    let every: Part = "mail".parse().expect("a module");
    let one: Part = "mail/server".parse().expect("a part");
    let taken = [
        every.takes(&mail, &server),
        every.takes(&mail, &dmarc),
        one.takes(&mail, &server),
        one.takes(&mail, &dmarc),
        one.takes(&web, &server),
    ];
    assert_eq!(taken, [true, true, true, false, false]);
}

#[test]
fn a_host_file_refuses_unknown_keys() {
    let read = "locket = \"fixture\"\nhost = \"mac\"\n".parse();
    let file = HostFile {
        locket: FIXTURE,
        host: MAC,
        relay: None,
    };
    assert_eq!(read, Ok(file));
    let refused = "locket = \"fixture\"\nhost = \"mac\"\ncolour = \"blue\"\n".parse::<HostFile>();
    assert_matches!(refused, Err(Error::Value { key, .. }) if key == "colour");
}

#[test]
fn component_toml_states_memory_grants_and_retention() {
    let text = "memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n\
                [topics.\"site:request\"]\nretention = \"30 days\"\n\
                [topics.\"site:state\"]\ncompact = true\n";
    let stated = Component {
        memory: 64 << 20,
        runs: BTreeSet::new(),
        settings: BTreeMap::new(),
        grants: Grants {
            proc: vec!["git".to_owned()],
            ..Grants::default()
        },
        topics: BTreeMap::from([
            (
                TopicName::from_static("site:request"),
                Retention::Period(2_592_000),
            ),
            (TopicName::from_static("site:state"), Retention::Compact),
        ]),
    };
    assert_eq!(text.parse(), Ok(stated));
    let both = "memory = \"64 MiB\"\n[topics.\"site:state\"]\n\
                retention = \"forever\"\ncompact = true\n";
    assert_matches!(both.parse::<Component>(), Err(Error::Value { .. }));
}

#[test]
fn a_grant_naming_a_setting_takes_its_value() {
    let text = "memory = \"1 MiB\"\n[grants]\nfilesystem = { guests = \"write\" }\n\
                sockets = { listen = [\"port\"] }\n";
    let component: Component = text.parse().expect("a `component.toml`");
    let settings = |port: &str| {
        let guests = ("guests".to_owned(), "/var/lib/guests".to_owned());
        BTreeMap::from([guests, ("port".to_owned(), port.to_owned())])
    };
    let granted = Grants {
        filesystem: BTreeMap::from([("/var/lib/guests".to_owned(), Mode::Write)]),
        sockets: Sockets {
            listen: vec![8080],
            ..Sockets::default()
        },
        ..Grants::default()
    };
    assert_eq!(
        component.grants(&HYPERVISOR, &settings("8080")),
        Ok(granted)
    );
    let unset = Error::Unset {
        component: HYPERVISOR,
        setting: "guests".to_owned(),
    };
    assert_eq!(component.grants(&HYPERVISOR, &BTreeMap::new()), Err(unset));
    let port = Error::Port {
        component: HYPERVISOR,
        setting: "port".to_owned(),
        value: "eighty".to_owned(),
    };
    assert_eq!(
        component.grants(&HYPERVISOR, &settings("eighty")),
        Err(port)
    );
}

#[test]
fn a_locket_needs_a_log_host() {
    let mut fixture = Fixture::new();
    fixture.host(&EXETER).roles.remove(&Role::Log);
    assert_eq!(fixture.declare(), Err(Error::NoLogs));
}

#[test]
fn each_hosts_platform_needs_a_builder() {
    let mut fixture = Fixture::new();
    fixture.host(&MAC).roles.remove(&Role::Builder);
    assert_eq!(fixture.declare(), Err(Error::Unbuildable(MAC)));
}

#[test]
fn apps_need_a_builder() {
    let mut fixture = Fixture::new();
    for host in [ARM, EXETER, MAC] {
        fixture.host(&host).roles.remove(&Role::Builder);
    }
    assert_eq!(apps(fixture.locket()), Err(Error::NoBuilder));
}

#[test]
fn an_app_is_built_on_the_first_platform_of_a_builder() {
    let mut fixture = Fixture::new();
    let source = |platform| {
        let reference = SOURCE.to_owned();
        Ok(BTreeMap::from([(
            SITE,
            Source {
                reference,
                platform,
            },
        )]))
    };
    assert_eq!(apps(fixture.locket()), source(Platform::Aarch64Linux));
    fixture.host(&ARM).roles.remove(&Role::Builder);
    assert_eq!(apps(fixture.locket()), source(Platform::X86_64Linux));
}

#[test]
fn an_app_may_not_take_a_components_name() {
    for name in [NIXOS, Name::from_static(native::LOG)] {
        let mut fixture = Fixture::new();
        let site = fixture.locket().apps.remove(&SITE).expect("the app");
        fixture.locket().apps.insert(name.clone(), site);
        assert_eq!(fixture.declare(), Err(Error::Reserved(name)));
    }
}

#[test]
fn an_apps_component_toml_may_not_state_runs() {
    let mut fixture = Fixture::new();
    let flake = fixture
        .evaluated
        .apps
        .get_mut(&SITE)
        .expect("the app's flake");
    flake.component = Some("memory = \"1 MiB\"\nruns = [\"nixos\"]\n".to_owned());
    assert_eq!(fixture.declare(), Err(Error::Runs(SITE)));
}

#[test]
fn a_hostname_is_served_once() {
    let mut apps = Fixture::new();
    let mirror = apps.locket().apps[&SITE].clone();
    apps.locket()
        .apps
        .insert(Name::from_static("mirror"), mirror);
    let mut modules = Fixture::new();
    let site = modules.evaluation(&ARM).hostnames["site.example.org"].clone();
    let hostnames = &mut modules.evaluation(&MAC).hostnames;
    hostnames.insert(Hostname::from_static("site.example.org"), site);
    let mut both = Fixture::new();
    let app = both.locket().apps.get_mut(&SITE).expect("the app");
    app.hostnames
        .push(Hostname::from_static("mail.example.org"));
    for (fixture, name) in [
        (apps, HOSTNAME),
        (modules, Hostname::from_static("site.example.org")),
        (both, Hostname::from_static("mail.example.org")),
    ] {
        assert_eq!(fixture.declare(), Err(Error::ServedTwice(name)));
    }
}

#[test]
fn a_hostname_served_at_the_edge_needs_an_edge() {
    let mut fixture = Fixture::new();
    fixture.host(&EXETER).roles.remove(&Role::Edge);
    let edgeless = Error::Edgeless(Hostname::from_static("site.example.org"));
    assert_eq!(fixture.declare(), Err(edgeless));
}

#[test]
fn no_module_serves_port_80() {
    let mut fixture = Fixture::new();
    let site = fixture
        .evaluation(&ARM)
        .hostnames
        .get_mut("site.example.org");
    site.expect("arm's hostname").ports.insert(80, 3000);
    let redirected = Error::Redirected(Hostname::from_static("site.example.org"));
    assert_eq!(fixture.declare(), Err(redirected));
}

#[test]
fn a_served_hostname_states_no_address_record() {
    let mut fixture = Fixture::new();
    let mail = fixture
        .evaluation(&EXETER)
        .hostnames
        .get_mut("mail.example.org");
    let address = evaluated::Stated {
        kind: Kind::A,
        value: "203.0.113.7".to_owned(),
    };
    mail.expect("exeter's hostname").records.push(address);
    let addressed = Error::Addressed(Hostname::from_static("mail.example.org"));
    assert_eq!(fixture.declare(), Err(addressed));
}

#[test]
fn a_topic_is_stated_once() {
    let mut fixture = Fixture::new();
    let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
    nixos
        .component
        .topics
        .insert(Status::TOPIC, Retention::Compact);
    assert_eq!(fixture.declare(), Err(Error::StatedTwice(Status::TOPIC)));
}

#[test]
fn a_component_states_no_setting_locket_gives() {
    let mut fixture = Fixture::new();
    let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
    nixos
        .component
        .settings
        .insert("host".to_owned(), "exeter".to_owned());
    let settled = Error::Settled {
        component: NIXOS,
        setting: "host".to_owned(),
    };
    assert_eq!(fixture.declare(), Err(settled));
}

#[test]
fn every_host_has_a_credential() {
    let mut fixture = Fixture::new();
    fixture.keys.credentials.remove(&MAC);
    assert_eq!(fixture.declare(), Err(Error::Unkeyed(MAC)));
}

#[test]
fn a_machines_vendor_has_a_provider() {
    let mut fixture = Fixture::new();
    let vendor = Name::from_static("absent");
    fixture.host(&MAC).machine = Some(Machine {
        provider: vendor.clone(),
        account: "exeter".to_owned(),
        settings: "{}".to_owned(),
    });
    let unprovided = Error::Unprovided { host: MAC, vendor };
    assert_eq!(fixture.declare(), Err(unprovided));
}

#[test]
fn a_machines_account_is_a_file_or_a_host() {
    let mut printed = Fixture::new().printed;
    let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
    let mac = &mut fixture.stated["hosts"]["mac"];
    mac["machine"] = json!({ "hypervisor": { "account": "exeter" } });
    assert_matches!(Files::parse(&printed.lockets, [], []), Ok(_));
    let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
    let mac = &mut fixture.stated["hosts"]["mac"];
    mac["machine"] = json!({ "hypervisor": { "account": "studio" } });
    let unaccounted = Error::Unaccounted {
        host: MAC,
        vendor: HYPERVISOR,
        account: "studio".to_owned(),
    };
    assert_eq!(Files::parse(&printed.lockets, [], []), Err(unaccounted));
}

#[test]
fn an_import_is_routed_to_one_exporter() {
    let mut fixture = Fixture::new();
    let interface = "locket:absent/absent@1.0.0".to_owned();
    let secrets = fixture.release.get_mut(&SECRETS).expect("secrets");
    secrets.world.imports.push(interface.clone());
    let unrouted = Error::Unrouted {
        component: SECRETS,
        interface,
    };
    assert_eq!(fixture.declare(), Err(unrouted));
}

#[test]
fn a_component_runs_only_on_stated_hosts() {
    let mut fixture = Fixture::new();
    let studio = Name::from_static("studio");
    fixture.locket().apps.get_mut(&SITE).expect("the app").hosts = vec![studio.clone()];
    let unknown = Error::UnknownHost {
        component: SITE,
        host: studio,
    };
    assert_eq!(fixture.declare(), Err(unknown));
}

#[test]
fn a_granted_topic_is_a_stated_topic() {
    let mut fixture = Fixture::new();
    let topic = TopicName::from_static("locket:absent@1");
    let nixos = fixture.release.get_mut(&NIXOS).expect("nixos");
    let read = BTreeSet::from([Use::Read]);
    nixos.component.grants.topics.insert(topic.clone(), read);
    let unknown = Error::UnknownTopic {
        component: NIXOS,
        topic,
    };
    assert_eq!(fixture.declare(), Err(unknown));
}

#[test]
fn a_watch_grant_requires_the_watcher_export() {
    let mut fixture = Fixture::new();
    let secrets = fixture.release.get_mut(&SECRETS).expect("secrets");
    let watch = BTreeSet::from([Use::Watch]);
    secrets.component.grants.topics.insert(Status::TOPIC, watch);
    let unhandled = Error::Unhandled {
        component: SECRETS,
        topic: Status::TOPIC,
        how: Use::Watch,
    };
    assert_eq!(fixture.declare(), Err(unhandled));
}

#[test]
fn native_components_run_on_every_host() {
    let declared = Fixture::new().declare().expect("the fixture's declaration");
    for (name, ..) in native::components([]) {
        assert_eq!(
            declared.declaration.components[&name].hosts,
            [ARM, EXETER, MAC]
        );
    }
}

#[test]
fn release_components_run_where_their_runs_place_them() {
    let declared = Fixture::new().declare().expect("the fixture's declaration");
    let released = (declared.declaration.components.into_iter())
        .filter(|(_, component)| component.source == declaration::Source::Release);
    let placed: BTreeMap<Name, Vec<Name>> = released
        .map(|(name, component)| (name, component.hosts))
        .collect();
    let stated = BTreeMap::from([
        (Name::from_static("nix"), vec![ARM, EXETER, MAC]),
        (Name::from_static("nix-darwin"), vec![MAC]),
        (NIXOS, vec![ARM, EXETER]),
        (PROXY, vec![ARM, EXETER]),
        (SECRETS, vec![ARM, EXETER, MAC]),
    ]);
    assert_eq!(placed, stated);
}

#[test]
fn a_host_nix_did_not_evaluate_runs_its_image() {
    let mut fixture = Fixture::new();
    let hosts = fixture.evaluated.hosts.get_mut(&FIXTURE);
    hosts.expect("the fixture's hosts").remove(&MAC);
    let declared = fixture.declare().expect("the fixture's declaration");
    let image = declaration::Host {
        id: fixture.keys.credentials[&MAC].seed().id(),
        platform: Platform::Aarch64Darwin,
        system: None,
        machine: None,
        objects: None,
        hostnames: BTreeMap::new(),
    };
    assert_eq!(declared.declaration.hosts[&MAC], image);
    let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
    assert!(secrets.iter().all(|secret| secret.host != MAC));
}

#[test]
fn an_unowned_secret_is_held_by_a_part_of_the_host() {
    let mut fixture = Fixture::new();
    let sync = "modules/base/host/secrets/sync-key.secret"
        .parse()
        .expect("a sealed file");
    fixture.files.sealed.remove(&sync);
    let unsealed = Error::Unsealed {
        host: MAC,
        secret: "sync-key".parse().expect("a secret's name"),
    };
    assert_eq!(fixture.declare(), Err(unsealed));
}

#[test]
fn an_owned_secret_prefers_the_owners_file() {
    let mut fixture = Fixture::new();
    let file = |path: &str| path.parse::<SecretFile>().expect("a sealed file");
    let (own, part) = (
        file("users/alice/secrets/token.secret"),
        file("modules/mail/server/secrets/token.secret"),
    );
    let read = |fixture: &Fixture| {
        let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
        let token = |secret: &Secret| secret.host == EXETER && secret.setting == "alice/token";
        secrets.into_iter().find(token).map(|secret| secret.file)
    };
    fixture.files.sealed.insert(part.clone());
    assert_eq!(read(&fixture), Some(own.clone()));
    fixture.files.sealed.remove(&own);
    assert_eq!(read(&fixture), Some(part));
}

#[test]
fn a_secret_held_by_two_parts_is_refused() {
    let mut fixture = Fixture::new();
    let file = |path: &str| path.parse::<SecretFile>().expect("a sealed file");
    let base = file("modules/base/host/secrets/resend-key.secret");
    fixture.files.sealed.insert(base.clone());
    let twice = Error::SealedTwice {
        host: EXETER,
        secret: "resend-key".parse().expect("a secret's name"),
        files: vec![base, file("modules/mail/server/secrets/resend-key.secret")],
    };
    assert_eq!(fixture.declare(), Err(twice));
}

#[test]
fn a_host_with_secrets_needs_one_opener() {
    let mut fixture = Fixture::new();
    fixture.release.remove(&SECRETS);
    assert_eq!(fixture.declare(), Err(Error::Unopened(EXETER)));
}

#[test]
fn an_unread_or_unheld_secret_is_noted() {
    let mut fixture = Fixture::new();
    let file = |path: &str| path.parse::<SecretFile>().expect("a sealed file");
    let unread = file("modules/web/site/secrets/unused.secret");
    fixture
        .files
        .sealed
        .remove(&file("users/alice/secrets/token.secret"));
    fixture.files.sealed.insert(unread.clone());
    let declared = fixture.declare().expect("the fixture's declaration");
    let unsealed = |host| Note::Unsealed {
        host,
        user: "alice".parse().expect("a user's name"),
        secret: "token".parse().expect("a secret's name"),
    };
    let notes = [unsealed(EXETER), unsealed(MAC), Note::Unread(unread)];
    assert_eq!(declared.notes, notes);
}

#[test]
fn a_bucket_is_stated_once_per_host() {
    let mut fixture = Fixture::new();
    fixture.host(&EXETER).objects = Some(Objects {
        vendor: GOOGLE_CLOUD,
        account: "acme".to_owned(),
        bucket: "backup".to_owned(),
    });
    let twice = Error::BucketTwice {
        host: EXETER,
        bucket: "backup".to_owned(),
    };
    assert_eq!(fixture.declare(), Err(twice));
}

#[test]
fn a_bucket_writer_is_issued_tokens_at_the_lockets_relay() {
    let declared = Fixture::new().declare().expect("the fixture's declaration");
    let buckets = declared.buckets.values().flat_map(BTreeMap::values).flatten();
    let issuers: BTreeSet<&str> = buckets.map(|bucket| bucket.issuer.as_str()).collect();
    assert_eq!(issuers, BTreeSet::from(["https://relay.example.org"]));
}

#[test]
fn a_granted_key_is_sealed_to_each_host_as_the_key_identity_signs_with_by_its_name() {
    let fixture = Fixture::new();
    let declared = fixture.declare().expect("the fixture's declaration");
    let proxy = &declared.declaration.components[&PROXY];
    for key in &proxy.grants.keys {
        let Some(Setting::Sealed(sealed)) = proxy.settings.get(key) else {
            panic!("`{key}` is no sealed setting");
        };
        assert_eq!(sealed.keys().collect::<Vec<_>>(), proxy.hosts.iter().collect::<Vec<_>>());
        for (host, bytes) in sealed {
            let seed = fixture.keys.credentials[host].seed();
            let opened = Setting::open(seed, PROXY.as_str(), key, bytes).expect("it opens");
            let held = p256::ecdsa::SigningKey::from_pkcs8_pem(&opened).expect("a P-256 key");
            let named = seed.component(&PROXY).named_p256_key(key);
            assert_eq!(held.verifying_key(), named.verifying_key());
        }
    }
}

#[test]
fn a_key_is_not_named_as_a_stated_setting() {
    let mut fixture = Fixture::new();
    let proxy = fixture.release.get_mut(&PROXY).expect("the edge's proxy");
    let key = proxy.component.grants.keys[0].clone();
    proxy.component.settings.insert(key.clone(), "stated".to_owned());
    let settled = Error::Settled {
        component: PROXY,
        setting: key,
    };
    assert_eq!(fixture.declare(), Err(settled));
}

#[test]
fn a_bucket_writer_needs_the_lockets_relay_to_issue_its_tokens() {
    let mut fixture = Fixture::new();
    fixture.locket().relay = None;
    assert_eq!(fixture.declare(), Err(Error::Unissued(EXETER)));
}

#[test]
fn an_object_hosts_bucket_becomes_its_objects() {
    let mut fixture = Fixture::new();
    fixture.host(&EXETER).objects = Some(Objects {
        vendor: GOOGLE_CLOUD,
        account: "acme".to_owned(),
        bucket: "objects".to_owned(),
    });
    let declared = fixture.declare().expect("the fixture's declaration");
    let objects = declaration::Objects {
        url: "gs://acme-fixture-exeter-objects".to_owned(),
        audience: "https://iam.googleapis.com/fixture".to_owned(),
    };
    let access = BucketAccess {
        host: EXETER.to_string(),
        name: "objects".to_owned(),
        url: objects.url.clone(),
        audience: objects.audience.clone(),
        environment: Vec::new(),
        files: Vec::new(),
    };
    let declaration = accessed(&declared, &fixture.keys, &[access]).expect("the access");
    assert_eq!(declaration.hosts[&EXETER].objects, Some(objects));
}

#[test]
fn a_hostname_points_at_each_edges_public_addresses() {
    let fixture = Fixture::new();
    let held = ["203.0.113.7", "2001:db8::7", "10.0.0.7", "fe80::7"];
    let addresses = BTreeMap::from([(EXETER, held.map(str::to_owned).to_vec())]);
    let addressed = fixture.manifest().records(&addresses, &BTreeSet::new());
    let records = &addressed.expect("the records").records[&CLOUDFLARE][HOSTNAME.as_str()];
    let addressing = |record: &&Record| matches!(record.kind, Kind::A | Kind::Aaaa);
    let pointed: Vec<&Record> = records.iter().filter(addressing).collect();
    let record = |name: &str, kind, value: &str| Record {
        name: name.to_owned(),
        kind,
        value: value.to_owned(),
    };
    let hostname = HOSTNAME;
    let names = [hostname.as_str(), "mail.example.org", RELAY, "site.example.org"];
    let stated: Vec<Record> = names
        .into_iter()
        .flat_map(|name| {
            [
                record(name, Kind::A, "203.0.113.7"),
                record(name, Kind::Aaaa, "2001:db8::7"),
            ]
        })
        .collect();
    assert_eq!(pointed, stated.iter().collect::<Vec<_>>());
}

#[test]
fn a_record_goes_to_its_longest_suffix_zone() {
    let mut fixture = Fixture::new();
    let zones = fixture
        .files
        .accounts
        .get_mut(&CLOUDFLARE)
        .expect("cloudflare's zones");
    zones.insert("mail.example.org".to_owned(), String::new());
    let addresses = BTreeMap::from([(EXETER, vec!["203.0.113.7".to_owned()])]);
    let made = BTreeSet::new();
    let addressed = fixture
        .manifest()
        .records(&addresses, &made)
        .expect("the records");
    let names = |zone: &str| {
        let records = addressed.records[&CLOUDFLARE][zone].iter();
        records
            .map(|record| record.name.as_str())
            .collect::<BTreeSet<_>>()
    };
    let hostname = HOSTNAME;
    let example = BTreeSet::from([
        "_dmarc.example.org",
        hostname.as_str(),
        RELAY,
        "site.example.org",
    ]);
    assert_eq!(names(hostname.as_str()), example);
    assert_eq!(
        names("mail.example.org"),
        BTreeSet::from(["mail.example.org"])
    );
    fixture.files.accounts.clear();
    let unzoned = Error::Unzoned(HOSTNAME);
    assert_eq!(fixture.manifest().records(&addresses, &made), Err(unzoned));
}

#[test]
fn a_name_of_an_edge_being_made_is_pending() {
    let fixture = Fixture::new();
    let made = BTreeSet::from([EXETER]);
    let addressed = fixture.manifest().records(&BTreeMap::new(), &made);
    let pending = |name: &str| Pending {
        name: name.parse().expect("a hostname"),
        host: EXETER,
        vendor: CLOUDFLARE,
        account: HOSTNAME.to_string(),
    };
    let hostname = HOSTNAME;
    let names = [hostname.as_str(), "mail.example.org", RELAY, "site.example.org"];
    assert_eq!(addressed.expect("the records").pending, names.map(pending));
}

#[test]
fn a_name_with_no_addressed_edge_is_refused() {
    let fixture = Fixture::new();
    let addressed = fixture
        .manifest()
        .records(&BTreeMap::new(), &BTreeSet::new());
    assert_eq!(addressed, Err(Error::Unaddressed(HOSTNAME)));
}

#[test]
fn records_alone_give_a_name_no_address() {
    let fixture = Fixture::new();
    let addresses = BTreeMap::from([(EXETER, vec!["203.0.113.7".to_owned()])]);
    let addressed = fixture.manifest().records(&addresses, &BTreeSet::new());
    let records = &addressed.expect("the records").records[&CLOUDFLARE][HOSTNAME.as_str()];
    let dmarc = records
        .iter()
        .filter(|record| record.name == "_dmarc.example.org");
    let stated = Record {
        name: "_dmarc.example.org".to_owned(),
        kind: Kind::Txt,
        value: "v=DMARC1; p=reject".to_owned(),
    };
    assert_eq!(dmarc.collect::<Vec<_>>(), [&stated]);
}

#[test]
fn the_commands_kernel_runs_each_accounts_provider() {
    let mut fixture = Fixture::new();
    let deployer = Name::from_static("deployer");
    let stated = Stated {
        world: World::default(),
        component: "memory = \"1 MiB\"\nruns = [\"command\"]\n"
            .parse()
            .expect("its file"),
    };
    fixture.release.insert(deployer.clone(), stated);
    let tokens = BTreeMap::from([
        (CLOUDFLARE, "cloudflare-token".to_owned()),
        (GOOGLE_CLOUD, "google-token".to_owned()),
    ]);
    let given = GIVEN.map(|(setting, value)| (setting.to_owned(), value.to_owned()));
    let given = BTreeMap::from(given);
    let run = command(&fixture.files, &fixture.release, &tokens, &given).expect("the command's");
    let token = |name: &Name| run[name].settings.get("token").cloned();
    assert_eq!(
        run.keys().collect::<Vec<_>>(),
        [&CLOUDFLARE, &deployer, &GOOGLE_CLOUD]
    );
    let value = |token: &str| Some(Setting::Value(token.to_owned()));
    assert_eq!(token(&CLOUDFLARE), value("cloudflare-token"));
    assert_eq!(token(&GOOGLE_CLOUD), value("google-token"));
    assert_eq!(token(&deployer), None);
}

#[test]
fn only_an_edge_admits_ports_from_the_internet() {
    let mut fixture = Fixture::new();
    for host in [ARM, EXETER] {
        fixture.host(&host).machine = Some(Machine {
            provider: GOOGLE_CLOUD,
            account: "acme".to_owned(),
            settings: "{}".to_owned(),
        });
    }
    let declared = fixture.declare().expect("the fixture's declaration");
    let machines = declared.machines[&GOOGLE_CLOUD]["acme"].iter();
    let ports: BTreeMap<&str, &Ports> = machines
        .map(|machine| (machine.host.as_str(), &machine.ports))
        .collect();
    let closed = Ports {
        tcp: Vec::new(),
        udp: Vec::new(),
    };
    let edge = Ports {
        tcp: vec![25, 80, 443, 8443],
        udp: vec![23566],
    };
    assert_eq!(ports, BTreeMap::from([("arm", &closed), ("exeter", &edge)]));
}

#[test]
fn the_proxy_runs_on_edges_and_hosts_serving_hostnames() {
    let declared = Fixture::new().declare().expect("the fixture's declaration");
    assert_eq!(declared.declaration.components[&PROXY].hosts, [ARM, EXETER]);
}

#[test]
fn an_accounts_token_reaches_no_host() {
    let mut fixture = Fixture::new();
    let token: SecretFile = "accounts/cloudflare/token.secret"
        .parse()
        .expect("a token's file");
    fixture.files.sealed.insert(token);
    let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
    let tokens = secrets
        .iter()
        .filter(|secret| matches!(secret.file, SecretFile::Token { .. }));
    assert_eq!(tokens.count(), 0);
    let declared = fixture.declare().expect("the fixture's declaration");
    let mut components = declared.declaration.components.values();
    assert!(components.all(|component| !component.settings.contains_key("token")));
    let tokens = BTreeMap::from([
        (CLOUDFLARE, "cloudflare-token".to_owned()),
        (Name::from_static("github"), "github-token".to_owned()),
    ]);
    let given = GIVEN.map(|(setting, value)| (setting.to_owned(), value.to_owned()));
    let given = BTreeMap::from(given);
    let run = command(&fixture.files, &fixture.release, &tokens, &given).expect("the command's");
    let tokened = run
        .iter()
        .filter(|(_, component)| component.settings.contains_key("token"));
    assert_eq!(
        tokened.map(|(name, _)| name).collect::<Vec<_>>(),
        [&CLOUDFLARE]
    );
}
