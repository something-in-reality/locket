//! The decisions over a locket's files, each a rule of the files.

use std::collections::{BTreeMap, BTreeSet};

use expect_test::expect;
use identity::{Credential, Names, Root, Seed};
use schema::Name;
use schema::blob::Object;
use schema::declaration::{Platform, Problem, Setting, Source, World};
use schema::deploy::{App, Derivation, Evaluated, Forward, Host, Network, Secrets};
use schema::interface::{DEPLOY, DNS, HTTP_HANDLER, MACHINE, OPENER};
use schema::provider::dns::{Kind, Record};
use schema::provider::machine;

use super::*;

/// The locket of the tests: `exeter`, a store host and the edge, made by Google Cloud; `forge`,
/// a builder of its platform; `laptop`, a Mac and a builder of its own; and the app `site`.
const LOCKET: &str = r#"
    [locket]
    name = "home"

    [hosts.exeter]
    platform = "x86_64-linux"
    machine = { google-cloud = { account = "project-1", zone = "australia-southeast1-b" } }
    roles = ["store", "edge"]
    modules = ["base", "mail/stalwart"]
    users = ["dyl"]

    [hosts.forge]
    platform = "x86_64-linux"
    roles = ["builder"]
    modules = ["base"]
    users = []

    [hosts.laptop]
    platform = "aarch64-darwin"
    roles = ["builder"]
    modules = ["base"]
    users = ["dyl"]

    [apps.site]
    source = "github:example/site"
    hosts = ["exeter"]
    names = ["example.org"]
"#;

/// The locket's sealed files.
const SEALED: [&str; 4] = [
    "modules/mail/stalwart/secrets/resend-key.secret",
    "modules/dev/git/secrets/git-token.secret",
    "users/dyl/secrets/mail-password.secret",
    "accounts/cloudflare/token.secret",
];

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn files() -> Files {
    stating(LOCKET)
}

/// Returns the files of the locket `text` states, with the accounts and sealed files of the tests.
fn stating(text: &str) -> Files {
    Files::parse(
        [
            (Files::LOCKET, text),
            ("accounts/cloudflare/example.org.toml", ""),
            ("accounts/google-cloud/project-1.toml", ""),
        ],
        SEALED,
    )
    .expect("the files")
}

/// A component of the release, running at `runs`, importing `imports` and exporting `exports`,
/// with the further lines `more` of its `component.toml`.
fn stated(runs: &str, imports: &[&str], exports: &[&str], more: &str) -> Stated {
    let owned = |items: &[&str]| items.iter().map(|&item| item.to_owned()).collect();
    let text = format!("memory = \"1 MiB\"\nruns = {runs}\n{more}");
    Stated {
        world: World {
            imports: owned(imports),
            exports: owned(exports),
        },
        component: text.parse().expect("a component's file"),
    }
}

/// Locket's release, as the tests place it.
fn release() -> BTreeMap<Name, Stated> {
    BTreeMap::from([
        (name("nixos"), stated(r#"["nixos"]"#, &[], &[], "")),
        (name("nix-darwin"), stated(r#"["darwin"]"#, &[], &[], "")),
        (name("nix"), stated(r#"["builder"]"#, &[], &[], "")),
        (
            name("nix-cache"),
            stated(
                r#"["nixos", "darwin", "command"]"#,
                &[],
                &[],
                "[settings]\nport = \"5000\"\n[grants]\nsockets = { loopback = [\"port\"] }",
            ),
        ),
        (
            name("reverse-proxy"),
            stated(
                r#"["edge", "network"]"#,
                &[HTTP_HANDLER],
                &[HTTP_HANDLER],
                "",
            ),
        ),
        (name("secrets"), stated(r#"["nixos"]"#, &[], &[OPENER], "")),
        (
            name("deploy"),
            stated(
                r#"["command"]"#,
                &[],
                &[DEPLOY],
                "[grants]\nfilesystem = { \"directory\" = \"read\" }",
            ),
        ),
        (
            name("cloudflare"),
            stated(r#"["account"]"#, &[], &[DNS], ""),
        ),
        (
            name("google-cloud"),
            stated(r#"["account"]"#, &[], &[MACHINE], ""),
        ),
        (name("unused"), stated(r#"["account"]"#, &[], &[], "")),
    ])
}

fn derivation(path: &str, platform: machine::Platform) -> Derivation {
    Derivation {
        path: format!("/nix/store/{path}.drv"),
        platform,
    }
}

fn host(
    network: Vec<Network>,
    firewall: &[u16],
    services: &[&str],
    users: &[(&str, &[&str])],
) -> Host {
    let owned = |items: &[&str]| items.iter().map(|&item| item.to_owned()).collect();
    Host {
        system: derivation(
            "0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system",
            machine::Platform::X8664Linux,
        ),
        network,
        firewall: machine::Ports {
            tcp: firewall.to_vec(),
            udp: Vec::new(),
        },
        secrets: Secrets {
            services: owned(services),
            users: users
                .iter()
                .map(|&(user, names)| (user.to_owned(), owned(names)))
                .collect(),
        },
    }
}

/// What nix states of the locket: `exeter` serves mail on 443 and 25 and reads sealed files;
/// `site` is built.
fn evaluated() -> Evaluated {
    let mail = Network {
        name: "mail.example.org".into(),
        ports: vec![
            Forward {
                port: 443,
                to: 10443,
            },
            Forward {
                port: 25,
                to: 10025,
            },
        ],
        records: vec![Record {
            name: "mail.example.org".into(),
            kind: Kind::Mx,
            value: "10 mail.example.org".into(),
        }],
    };
    let exeter = host(
        vec![mail],
        &[25, 80, 443],
        &["resend-key"],
        &[("dyl", &["mail-password", "git-token"])],
    );
    let site = App {
        locked: "github:example/site/0c7ydlc".into(),
        derivation: derivation("site", machine::Platform::X8664Linux),
        imports: Vec::new(),
        exports: vec![HTTP_HANDLER.into()],
        requirements: None,
    };
    Evaluated {
        hosts: vec![
            ("exeter".into(), exeter),
            ("forge".into(), host(Vec::new(), &[], &[], &[])),
            ("laptop".into(), host(Vec::new(), &[], &[], &[])),
        ],
        apps: vec![("site".into(), site)],
    }
}

fn object(byte: u8) -> Object {
    Object {
        hash: schema::Hash([byte; 32]),
        size: 1,
    }
}

/// What exists: a key for each host, `exeter`'s system, a blob of each component, each sealed
/// file sealed, the command's settings and the Cloudflare token.
fn exists() -> Exists {
    let root = Seed::<Root>::generate();
    let hosts = ["exeter", "forge", "laptop"].map(name);
    let mut sources: BTreeMap<Name, Object> = release()
        .keys()
        .enumerate()
        .map(|(at, component)| (component.clone(), object(u8::try_from(at).expect("a byte"))))
        .collect();
    sources.insert(name("site"), object(200));
    let (secrets, _) =
        secrets(&files(), locket_of(&files()), &release(), &evaluated()).expect("the secrets");
    let mut sealed: BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>> = BTreeMap::new();
    for secret in secrets {
        let to = sealed
            .entry((secret.component, secret.setting))
            .or_default();
        to.insert(secret.host, vec![7]);
    }
    Exists {
        serial: 1,
        credentials: hosts
            .iter()
            .map(|host| (host.clone(), credential(&root, host)))
            .collect(),
        systems: BTreeMap::from([(
            name("exeter"),
            "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system"
                .parse()
                .expect("a path"),
        )]),
        sources,
        sealed,
        given: BTreeMap::from([
            ("directory".to_owned(), "/home/dyl/locket".to_owned()),
            ("port".to_owned(), "5011".to_owned()),
        ]),
        tokens: BTreeMap::from([(name("cloudflare"), "cf-token".to_owned())]),
    }
}

/// Returns the bytes of the credential of the host `host` of the locket `home` under `root`.
fn credential(root: &Seed<Root>, host: &Name) -> Vec<u8> {
    let names = Names {
        locket: name("home"),
        host: host.clone(),
    };
    Credential::new(root, names, None).to_bytes().to_vec()
}

fn locket_of(files: &Files) -> &Locket {
    files.locket(None).expect("the one locket")
}

fn declared() -> Declared {
    let files = files();
    declare(
        &files,
        locket_of(&files),
        &release(),
        &evaluated(),
        &exists(),
    )
    .expect("the declaration")
}

fn refusal(files: &Files, evaluated: &Evaluated, exists: &Exists) -> Error {
    declare(files, locket_of(files), &release(), evaluated, exists).expect_err("a refusal")
}

fn hosts(component: &schema::declaration::Component) -> Vec<&str> {
    component.hosts.iter().map(Name::as_str).collect()
}

#[test]
fn a_component_of_the_release_runs_on_each_host_of_its_class_and_its_roles() {
    let declared = declared();
    let components = &declared.declaration.components;
    assert_eq!(hosts(&components["nixos"]), ["exeter", "forge"]);
    assert_eq!(hosts(&components["nix-darwin"]), ["laptop"]);
    assert_eq!(hosts(&components["nix"]), ["forge", "laptop"]);
    assert_eq!(
        hosts(&components["nix-cache"]),
        ["exeter", "forge", "laptop"]
    );
    assert_eq!(hosts(&components["reverse-proxy"]), ["exeter"]);
    assert!(
        !components.contains_key("deploy"),
        "deploy runs in the command alone"
    );
    let log = &components[schema::native::LOG];
    assert_eq!(
        (&log.source, hosts(log)),
        (&Source::Native, vec!["exeter", "forge", "laptop"])
    );
    assert_eq!(declared.declaration.stores, [name("exeter")]);
    let exeter = &declared.declaration.hosts["exeter"];
    assert!(exeter.system.is_some());
    assert_eq!(declared.declaration.hosts["forge"].system, None);
}

#[test]
fn the_command_runs_its_components_and_the_provider_of_each_account_with_its_settings() {
    let declared = declared();
    let command: Vec<&str> = declared.command.keys().map(Name::as_str).collect();
    assert_eq!(
        command,
        ["cloudflare", "deploy", "google-cloud", "nix-cache"]
    );
    let cloudflare = &declared.command["cloudflare"].settings;
    assert_eq!(cloudflare["token"], Setting::Value("cf-token".into()));
    assert!(!cloudflare.contains_key("example.org.toml"));
    let cache = &declared.command["nix-cache"];
    assert_eq!(cache.settings["port"], Setting::Value("5011".into()));
    assert_eq!(cache.grants.sockets.loopback, [5011]);
    let on_hosts = &declared.declaration.components["nix-cache"];
    assert_eq!(on_hosts.grants.sockets.loopback, [5000]);
    let deploy = &declared.command["deploy"];
    assert!(deploy.grants.filesystem.contains_key("/home/dyl/locket"));
    assert!(deploy.hosts.is_empty());
}

#[test]
fn an_app_runs_where_the_locket_places_it_once_built_and_serves_its_names() {
    let declared = declared();
    let site = &declared.declaration.components["site"];
    assert_eq!(hosts(site), ["exeter"]);
    assert_eq!(site.names, ["example.org"]);
    assert_eq!(site.memory, Component::MEMORY);
    let mut unbuilt = exists();
    unbuilt.sources.remove("site");
    let files = files();
    let declared = declare(
        &files,
        locket_of(&files),
        &release(),
        &evaluated(),
        &unbuilt,
    )
    .expect("declared");
    assert!(!declared.declaration.components.contains_key("site"));
}

#[test]
fn a_host_s_sealed_file_is_a_setting_of_its_opener_sealed_to_it() {
    let declared = declared();
    let secrets = &declared.declaration.components["secrets"].settings;
    let sealed = Setting::Sealed(BTreeMap::from([(name("exeter"), vec![7])]));
    for setting in ["resend-key", "dyl/mail-password"] {
        assert_eq!(secrets[setting], sealed, "{setting}");
    }
    assert!(!secrets.contains_key("dyl/git-token"));
}

#[test]
fn a_unit_reads_its_part_s_file_and_a_user_their_own_or_else_a_part_s() {
    let files = files();
    let (secrets, notes) =
        secrets(&files, locket_of(&files), &release(), &evaluated()).expect("the secrets");
    let read: Vec<(String, String)> = secrets
        .iter()
        .map(|secret| (secret.setting.clone(), secret.file.to_string()))
        .collect();
    let at = |setting: &str, file: &str| (setting.to_owned(), file.to_owned());
    assert_eq!(
        read,
        [
            at(
                "resend-key",
                "modules/mail/stalwart/secrets/resend-key.secret"
            ),
            at(
                "dyl/mail-password",
                "users/dyl/secrets/mail-password.secret"
            ),
        ]
    );
    let unsealed = Note::Unsealed {
        host: name("exeter"),
        user: "dyl".parse().expect("a user"),
        secret: "git-token".parse().expect("a secret"),
    };
    let unread = Note::Unread(
        "modules/dev/git/secrets/git-token.secret"
            .parse()
            .expect("a file"),
    );
    assert_eq!(notes, [unsealed, unread]);
}

#[test]
fn a_unit_s_secret_no_part_of_its_host_holds_is_refused() {
    let mut read = evaluated();
    read.hosts[0].1.secrets.services.push("api-key".into());
    let files = files();
    assert!(matches!(
        secrets(&files, locket_of(&files), &release(), &read),
        Err(Error::Unsealed { .. })
    ));
}

#[test]
fn a_host_that_reads_sealed_files_and_runs_no_opener_is_refused() {
    let mut read = evaluated();
    read.hosts[2]
        .1
        .secrets
        .users
        .push(("dyl".into(), vec!["mail-password".into()]));
    let files = files();
    assert_eq!(
        secrets(&files, locket_of(&files), &release(), &read),
        Err(Error::Unopened(name("laptop")))
    );
}

#[test]
fn a_host_s_network_is_each_name_its_modules_serve_on_a_port_and_the_edges_are_its_edge_hosts() {
    let declaration = declared().declaration;
    let mail = BTreeMap::from([(443, 10443), (25, 10025)]);
    assert_eq!(
        declaration.hosts[&name("exeter")].network,
        BTreeMap::from([("mail.example.org".to_owned(), mail)])
    );
    assert!(declaration.hosts[&name("forge")].network.is_empty());
    assert_eq!(declaration.edges, [name("exeter")]);
}

#[test]
fn network_places_a_component_on_each_host_whose_modules_serve_a_name_on_a_port() {
    let mut served = evaluated();
    served.hosts[1].1.network.push(Network {
        name: "git.example.org".into(),
        ports: vec![Forward { port: 22, to: 2222 }],
        records: Vec::new(),
    });
    served.hosts[2].1.network.push(Network {
        name: "notes.example.org".into(),
        ports: Vec::new(),
        records: vec![Record {
            name: "notes.example.org".into(),
            kind: Kind::Txt,
            value: "v=spf1 -all".into(),
        }],
    });
    let files = files();
    let declared = declare(&files, locket_of(&files), &release(), &served, &exists())
        .expect("the declaration");
    let proxy = &declared.declaration.components["reverse-proxy"];
    assert_eq!(hosts(proxy), ["exeter", "forge"]);
}

#[test]
fn the_relay_s_name_points_at_the_edge() {
    let text = LOCKET.replace(
        "name = \"home\"",
        "name = \"home\"\n    relay = \"relay.example.org\"",
    );
    let files = stating(&text);
    let addresses = BTreeMap::from([(name("exeter"), vec!["203.0.113.7".to_owned()])]);
    let addressed = records(
        &files,
        locket_of(&files),
        &release(),
        &evaluated(),
        &addresses,
        &BTreeSet::new(),
    )
    .expect("the records");
    let pointed = addressed
        .records
        .values()
        .flat_map(BTreeMap::values)
        .flatten()
        .any(|record| record.name == "relay.example.org" && record.value == "203.0.113.7");
    assert!(pointed, "{:?}", addressed.records);
}

#[test]
fn a_module_s_name_on_a_port_or_the_relay_on_a_locket_with_no_edge_is_refused() {
    let text = LOCKET.replace("[\"store\", \"edge\"]", "[\"store\"]");
    assert_eq!(
        refusal(&stating(&text), &evaluated(), &exists()),
        Error::Edgeless("mail.example.org".into())
    );
    let mut unserved = evaluated();
    unserved.hosts[0].1.network.clear();
    let text = text.replace(
        "name = \"home\"",
        "name = \"home\"\n    relay = \"relay.example.org\"",
    );
    assert_eq!(
        refusal(&stating(&text), &unserved, &exists()),
        Error::Edgeless("relay.example.org".into())
    );
}

#[test]
fn a_module_s_name_on_port_80_is_refused() {
    let mut redirected = evaluated();
    redirected.hosts[0].1.network[0]
        .ports
        .push(Forward { port: 80, to: 8080 });
    assert_eq!(
        refusal(&files(), &redirected, &exists()),
        Error::Redirected("mail.example.org".into())
    );
}

#[test]
fn an_address_record_of_a_name_something_serves_is_refused() {
    let mut addressed = evaluated();
    addressed.hosts[0].1.network[0].records.push(Record {
        name: "mail.example.org".into(),
        kind: Kind::A,
        value: "192.0.2.1".into(),
    });
    assert_eq!(
        refusal(&files(), &addressed, &exists()),
        Error::Addressed("mail.example.org".into())
    );
}

#[test]
fn a_machine_is_held_by_its_vendor_s_provider_with_the_host_s_firewall() {
    let (files, existing) = (files(), exists());
    let declared = declare(
        &files,
        locket_of(&files),
        &release(),
        &evaluated(),
        &existing,
    )
    .expect("the declaration");
    let held = &declared.machines[&name("google-cloud")]["project-1"];
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].host, "exeter");
    assert_eq!(held[0].image, "x86_64-linux.raw.zst");
    assert_eq!(held[0].ports.tcp, [25, 80, 443]);
    assert_eq!(held[0].credential, existing.credentials[&name("exeter")]);
    assert_eq!(held[0].settings, r#"{ zone = "australia-southeast1-b" }"#);
    let text = LOCKET.replace("google-cloud", "hypervisor-cloud");
    let files = Files::parse(
        [
            (Files::LOCKET, text.as_str()),
            ("accounts/cloudflare/example.org.toml", ""),
            ("accounts/hypervisor-cloud/project-1.toml", ""),
        ],
        SEALED,
    )
    .expect("the files");
    assert_eq!(
        refusal(&files, &evaluated(), &exists()),
        Error::Unprovided {
            host: name("exeter"),
            vendor: name("hypervisor-cloud"),
        }
    );
}

#[test]
fn a_name_served_twice_is_refused() {
    let mut twice = evaluated();
    twice.hosts[1].1.network.push(Network {
        name: "example.org".into(),
        ports: vec![Forward {
            port: 443,
            to: 8443,
        }],
        records: Vec::new(),
    });
    assert_eq!(
        refusal(&files(), &twice, &exists()),
        Error::ServedTwice("example.org".into())
    );
    let mut records = evaluated();
    records.hosts[1].1.network.push(Network {
        name: "example.org".into(),
        ports: Vec::new(),
        records: vec![Record {
            name: "example.org".into(),
            kind: Kind::Txt,
            value: "v=spf1 -all".into(),
        }],
    });
    let files = files();
    assert!(declare(&files, locket_of(&files), &release(), &records, &exists()).is_ok());
}

#[test]
fn a_locket_with_no_store_host_or_a_host_with_no_key_is_refused() {
    let text = LOCKET.replace("[\"store\", \"edge\"]", "[\"edge\"]");
    let files = stating(&text);
    assert_eq!(refusal(&files, &evaluated(), &exists()), Error::NoStores);
    let mut lacking = exists();
    lacking.credentials.remove("laptop");
    assert_eq!(
        refusal(&self::files(), &evaluated(), &lacking),
        Error::Unkeyed(name("laptop"))
    );
}

#[test]
fn an_app_named_as_a_component_of_locket_is_refused() {
    let text = LOCKET.replace("[apps.site]", "[apps.nix]");
    let files = stating(&text);
    assert_eq!(
        refusal(&files, &evaluated(), &exists()),
        Error::Reserved(name("nix"))
    );
}

#[test]
fn a_topic_two_components_state_is_refused() {
    let mut evaluated = evaluated();
    evaluated.apps[0].1.requirements =
        Some("memory = \"1 MiB\"\n[topics.\"locket:run@1\"]\nkeep = \"newest\"".into());
    let topic: schema::Topic = "locket:run@1".parse().expect("a topic");
    assert_eq!(
        refusal(&files(), &evaluated, &exists()),
        Error::StatedTwice(topic)
    );
}

#[test]
fn a_host_named_by_an_app_that_the_locket_lacks_is_a_problem() {
    let text = LOCKET.replace("hosts = [\"exeter\"]", "hosts = [\"bath\"]");
    let files = stating(&text);
    assert!(matches!(
        refusal(&files, &evaluated(), &exists()),
        Error::Problem(Problem::UnknownHost { .. })
    ));
}

#[test]
fn each_host_is_evaluated_and_each_app_on_the_first_platform_of_a_builder() {
    let files = files();
    let evaluate = evaluation(&files, locket_of(&files)).expect("the evaluation");
    assert_eq!(evaluate.hosts, ["exeter", "forge", "laptop"]);
    let [(app, source)] = &evaluate.apps[..] else {
        panic!("{:?}", evaluate.apps);
    };
    assert_eq!(app, "site");
    assert_eq!(Platform::from(source.platform), Platform::X86_64Linux);
    let text = LOCKET.replace(
        "roles = [\"builder\"]\n    modules = [\"base\"]\n    users = []",
        "roles = []\n    modules = [\"base\"]\n    users = []",
    );
    let files = stating(&text);
    assert_eq!(
        evaluation(&files, locket_of(&files)),
        Err(Error::Unbuildable(name("exeter")))
    );
}

#[test]
fn each_name_points_at_each_public_address_of_the_edge_and_goes_to_its_zone() {
    let files = files();
    let addresses = BTreeMap::from([(
        name("exeter"),
        vec!["203.0.113.7".to_owned(), "10.0.0.2".to_owned()],
    )]);
    let addressed = records(
        &files,
        locket_of(&files),
        &release(),
        &evaluated(),
        &addresses,
        &BTreeSet::new(),
    )
    .expect("the records");
    let written: Vec<String> = addressed.records[&name("cloudflare")]["example.org"]
        .iter()
        .map(ToString::to_string)
        .collect();
    expect![[r#"
        [
            "example.org A 203.0.113.7",
            "mail.example.org A 203.0.113.7",
            "mail.example.org MX 10 mail.example.org",
        ]
    "#]]
    .assert_debug_eq(&written);
    let made = BTreeSet::from([name("exeter")]);
    let pending = records(
        &files,
        locket_of(&files),
        &release(),
        &evaluated(),
        &BTreeMap::new(),
        &made,
    )
    .expect("the records");
    assert_eq!(pending.pending.len(), 2);
    assert!(
        pending
            .pending
            .iter()
            .all(|pending| pending.vendor == "cloudflare" && pending.account == "example.org")
    );
    assert_eq!(
        records(
            &files,
            locket_of(&files),
            &release(),
            &evaluated(),
            &BTreeMap::new(),
            &BTreeSet::new()
        ),
        Err(Error::Unaddressed("example.org".into()))
    );
    let unzoned = Files::parse(
        [
            (Files::LOCKET, LOCKET),
            ("accounts/google-cloud/project-1.toml", ""),
        ],
        SEALED,
    )
    .expect("the files");
    assert_eq!(
        records(
            &unzoned,
            locket_of(&unzoned),
            &release(),
            &evaluated(),
            &addresses,
            &BTreeSet::new()
        ),
        Err(Error::Unzoned("example.org".into()))
    );
}

#[test]
fn what_a_person_reads_of_a_refusal() {
    let errors = [
        Error::Lockets,
        Error::Several(vec![name("one"), name("two")]),
        Error::NoStores,
        Error::Unbuildable(name("laptop")),
        Error::Reserved(name("nix")),
        Error::ServedTwice("example.org".into()),
        Error::Unopened(name("laptop")),
        Error::Unprovided {
            host: name("exeter"),
            vendor: name("google-cloud"),
        },
        Error::Unaccounted {
            host: name("exeter"),
            vendor: name("google-cloud"),
            account: "other".into(),
        },
        Error::Unzoned("example.org".into()),
        Error::Unset {
            component: name("hypervisor"),
            setting: "images".into(),
        },
    ];
    let read: String = errors.iter().map(|error| format!("{error}\n")).collect();
    expect![[r#"
        expected `locket.toml` or a chain of `chain/<name>.toml`
        several lockets: one, two
        no host is a store host
        `laptop`'s platform has no builder
        `nix` is a component of locket, which an app is not named as
        the name `example.org` is served twice
        `laptop` reads sealed files, and no component on it places them
        `exeter`'s machine is made by `google-cloud`, which no account under `accounts/google-cloud/` provides
        `exeter`'s machine is made in `other`, which is no file `accounts/google-cloud/other.toml` and no host
        no zone holds `example.org`: state its zone under `accounts/<vendor>/`
        `hypervisor`'s grant names `images`, which is not set
    "#]]
    .assert_eq(&read);
}

// In a chain, a sealed file is unread where no host of any of its lockets reads it.
#[test]
fn a_sealed_file_another_locket_of_the_chain_reads_is_read() {
    let stated = |name: &str, modules: &str| {
        format!(
            "[hosts.{name}]\nplatform = \"x86_64-linux\"\nroles = [\"store\", \"builder\"]\n\
             modules = [{modules}]\nusers = []\n"
        )
    };
    let (one, two) = (stated("exeter", ""), stated("york", "\"dev\""));
    let files = Files::parse(
        [
            ("chain/one.toml", one.as_str()),
            ("chain/two.toml", two.as_str()),
        ],
        ["modules/dev/git/secrets/git-token.secret"],
    )
    .expect("the chain");
    let one = files.locket(Some(&name("one"))).expect("the locket");
    let evaluate = evaluation(&files, one).expect("the evaluation");
    assert_eq!(evaluate.hosts, ["exeter", "york"]);
    let unread = Evaluated {
        hosts: vec![("exeter".into(), reading(&[]))],
        apps: Vec::new(),
    };
    let (_, notes) = secrets(&files, one, &release(), &unread).expect("the secrets");
    assert_eq!(notes.len(), 1, "{notes:?}");
    let read = Evaluated {
        hosts: vec![
            ("exeter".into(), reading(&[])),
            ("york".into(), reading(&["git-token"])),
        ],
        apps: Vec::new(),
    };
    let (_, notes) = secrets(&files, one, &release(), &read).expect("the secrets");
    assert_eq!(notes, []);
}

/// A host whose units read the sealed files `services`.
fn reading(services: &[&str]) -> Host {
    host(Vec::new(), &[], services, &[])
}

// A host's membership is its locket's name, its own and the locket's relay, a DNS name as the
// locket's file states it, or none; a key it does not know, a relay that is no DNS name and a
// membership with no locket are refused.
#[test]
fn a_membership_is_the_locket_s_name_the_host_s_and_the_locket_s_relay() {
    let membership: Membership = r#"
        locket = "home"
        host   = "laptop"
        relay  = "relay.example.org"
    "#
    .parse()
    .expect("a membership");
    assert_eq!(
        membership,
        Membership {
            locket: name("home"),
            host: name("laptop"),
            relay: Some("https://relay.example.org/".parse().expect("a relay")),
        }
    );
    let relayless: Membership = "locket = \"home\"\nhost = \"laptop\"\n"
        .parse()
        .expect("a membership with no relay");
    assert_eq!(relayless.relay, None);
    let refused = |text: &str| text.parse::<Membership>().expect_err(text);
    assert!(matches!(
        refused("locket = \"home\"\nhost = \"laptop\"\nstores = [\"exeter\"]\n"),
        Error::Value { .. }
    ));
    assert!(matches!(
        refused("locket = \"home\"\nhost = \"laptop\"\nrelay = \"no name\"\n"),
        Error::Value { key, .. } if key == "relay"
    ));
    assert!(matches!(
        refused("host = \"laptop\"\n"),
        Error::Value { .. }
    ));
    assert!(matches!(refused("locket = "), Error::Syntax { .. }));
}
