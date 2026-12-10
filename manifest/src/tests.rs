//! The decisions over a locket's files, each a rule of the files.

use std::collections::{BTreeMap, BTreeSet};

use expect_test::expect;
use identity::{Credential, Names, Root, Seed};
use schema::Name;
use schema::declaration::{Built, Platform, Problem, Setting, Source as Running, World};
use schema::interface::{DNS, HTTP_HANDLER, MACHINE, OPENER};
use schema::nix::{Derivation, StorePath};
use schema::provider::dns::Kind;
use schema::provider::machine::Ports;

use super::*;
use crate::evaluated::Stated as Record;
use crate::files::tests::read;

/// The locket of the tests: `exeter`, a host of the log and the objects and the edge, made by
/// Google Cloud; `forge`, a builder of its platform; `laptop`, a Mac and a builder of its own; and
/// the app `site`.
const LOCKET: &str = r#"
    [locket]
    name = "home"

    [hosts.exeter]
    platform = "x86_64-linux"
    machine = { google-cloud = { account = "project-1", zone = "australia-southeast1-b" } }
    roles = ["log", "object", "edge"]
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
    hostnames = ["example.org"]
"#;

/// The locket's sealed files.
const SEALED: [&str; 4] = [
    "modules/mail/stalwart/secrets/resend-key.secret",
    "modules/dev/git/secrets/git-token.secret",
    "users/dyl/secrets/mail-password.secret",
    "accounts/cloudflare/token.secret",
];

/// The locket's accounts.
const ACCOUNTS: [(&str, &str); 2] = [
    ("accounts/cloudflare/example.org.toml", ""),
    ("accounts/google-cloud/project-1.toml", ""),
];

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn files() -> Files {
    stating(LOCKET)
}

/// Returns the files of the locket `text` states, with the accounts and sealed files of the tests.
fn stating(text: &str) -> Files {
    Files::parse(&read(&[(Files::LOCKET, text)]), ACCOUNTS, SEALED).expect("the files")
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
            name("reverse-proxy"),
            stated(
                r#"["edge", "hostnames"]"#,
                &[HTTP_HANDLER],
                &[HTTP_HANDLER],
                "",
            ),
        ),
        (name("secrets"), stated(r#"["nixos"]"#, &[], &[OPENER], "")),
        (
            name("hypervisor"),
            stated(
                r#"["command"]"#,
                &[],
                &[MACHINE],
                "[grants]\nfilesystem = { \"images\" = \"read\" }",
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

/// Returns the store path of `name`.
fn path(name: &str) -> StorePath {
    StorePath(format!(
        "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-{name}"
    ))
}

/// A hostname as a test states it: the name, its ports with each one's port on the host, and its
/// records.
type Served<'a> = (&'a str, &'a [(u16, u16)], &'a [(Kind, &'a str)]);

/// A host's evaluation: its system on `platform`, its hostnames, the TCP ports its vendor's
/// firewall admits, and the sealed files its units and users read.
fn host(
    platform: Platform,
    hostnames: &[Served<'_>],
    firewall: &[u16],
    services: &[&str],
    users: &[(&str, &[&str])],
) -> Evaluation {
    Evaluation {
        configuration: String::new(),
        system: System {
            path: path("system"),
            derivation: path("system.drv"),
        },
        platform,
        hostnames: hostnames
            .iter()
            .map(|&(name, ports, records)| {
                let hostname = Hostname {
                    ports: ports.iter().copied().collect(),
                    records: records
                        .iter()
                        .map(|&(kind, value)| Record {
                            kind,
                            value: value.to_owned(),
                        })
                        .collect(),
                };
                (name.to_owned(), hostname)
            })
            .collect(),
        secrets: services
            .iter()
            .map(|&name| (name.parse().expect("a secret's name"), None))
            .chain(users.iter().flat_map(|&(user, names)| {
                let owner: UserName = user.parse().expect("a user's name");
                names
                    .iter()
                    .map(move |&name| (name.parse().expect("a secret's name"), Some(owner.clone())))
            }))
            .collect(),
        buckets: BTreeMap::new(),
        firewall: Ports {
            tcp: firewall.to_vec(),
            udp: Vec::new(),
        },
    }
}

/// The site, as nix evaluates its flake.
fn site() -> Flake {
    Flake {
        locked: "github:example/site/0c7ydlc".into(),
        built: Built {
            path: path("site"),
            derivation: Derivation {
                path: path("site.drv"),
                platform: Platform::X86_64Linux,
            },
        },
        world: World {
            imports: Vec::new(),
            exports: vec![HTTP_HANDLER.into()],
        },
        component: None,
    }
}

/// What nix states of the locket: `exeter` serves mail on 443 and 25 and reads sealed files;
/// the site is evaluated.
fn evaluated() -> Evaluated {
    let mail: &[Served<'_>] = &[(
        "mail.example.org",
        &[(443, 10443), (25, 10025)],
        &[(Kind::Mx, "10 mail.example.org")],
    )];
    let exeter = host(
        Platform::X86_64Linux,
        mail,
        &[25, 80, 443],
        &["resend-key"],
        &[("dyl", &["mail-password", "git-token"])],
    );
    let hosts = BTreeMap::from([
        (name("exeter"), exeter),
        (
            name("forge"),
            host(Platform::X86_64Linux, &[], &[], &[], &[]),
        ),
        (
            name("laptop"),
            host(Platform::Aarch64Darwin, &[], &[], &[], &[]),
        ),
    ]);
    Evaluated {
        hosts: BTreeMap::from([(name("home"), hosts)]),
        apps: BTreeMap::from([(name("site"), site())]),
    }
}

/// Returns the evaluation of the host `host` of `evaluated`, to change.
fn of<'a>(evaluated: &'a mut Evaluated, host: &str) -> &'a mut Evaluation {
    let hosts = evaluated.hosts.get_mut("home").expect("the locket");
    hosts.get_mut(host).expect("the host")
}

/// What the key derives: a credential for each host, and each sealed file sealed.
fn keys() -> Keys {
    let root = Seed::<Root>::generate();
    let hosts = ["exeter", "forge", "laptop"].map(name);
    let (secrets, _) =
        secrets(&files(), locket_of(&files()), &release(), &evaluated()).expect("the secrets");
    let mut sealed: BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>> = BTreeMap::new();
    for secret in secrets {
        let to = sealed
            .entry((secret.component, secret.setting))
            .or_default();
        to.insert(secret.host, vec![7]);
    }
    Keys {
        credentials: hosts
            .iter()
            .map(|host| (host.clone(), credential(&root, host)))
            .collect(),
        sealed,
    }
}

/// Returns the credential of the host `host` of the locket `home` under `root`.
fn credential(root: &Seed<Root>, host: &Name) -> Credential<identity::Host> {
    let names = Names {
        locket: name("home"),
        host: host.clone(),
    };
    Credential::new(root, names, None)
}

fn locket_of(files: &Files) -> &Locket {
    files.locket(None).expect("the one locket")
}

fn declared() -> Declared {
    let files = files();
    let declared = declare(&files, locket_of(&files), &release(), &evaluated(), &keys());
    declared.expect("the declaration")
}

fn refusal(files: &Files, evaluated: &Evaluated, keys: &Keys) -> Error {
    declare(files, locket_of(files), &release(), evaluated, keys).expect_err("a refusal")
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
    assert_eq!(hosts(&components["reverse-proxy"]), ["exeter"]);
    assert!(
        !components.contains_key("hypervisor"),
        "it runs in the command alone"
    );
    let log = &components[schema::native::LOG];
    assert_eq!(
        (&log.source, hosts(log)),
        (&Running::Native, vec!["exeter", "forge", "laptop"])
    );
    let declaration = &declared.declaration;
    assert_eq!(declaration.logs, [name("exeter")]);
    assert_eq!(declaration.objects, [name("exeter")]);
    assert_eq!(declaration.builders, [name("forge"), name("laptop")]);
}

// A host's system is the store path nix evaluates and the derivation that makes it, of its
// platform, stated before anything is built.
#[test]
fn each_host_s_system_is_its_evaluated_store_path_and_derivation() {
    let declaration = declared().declaration;
    let laptop = declaration.hosts[&name("laptop")].system.clone();
    let built = laptop.expect("a system");
    assert_eq!(built.path, path("system"));
    assert_eq!(built.derivation.path, path("system.drv"));
    assert_eq!(built.derivation.platform, Platform::Aarch64Darwin);
}

#[test]
fn the_command_runs_its_components_and_the_provider_of_each_account_with_its_settings() {
    let files = files();
    let tokens = BTreeMap::from([(name("cloudflare"), "cf-token".to_owned())]);
    let given = BTreeMap::from([("images".to_owned(), "/release/images".to_owned())]);
    let command = command(&files, &release(), &tokens, &given).expect("the command");
    let names: Vec<&str> = command.keys().map(Name::as_str).collect();
    assert_eq!(names, ["cloudflare", "google-cloud", "hypervisor"]);
    let cloudflare = &command["cloudflare"].settings;
    assert_eq!(cloudflare["token"], Setting::Value("cf-token".into()));
    let hypervisor = &command["hypervisor"];
    assert!(hypervisor.grants.filesystem.contains_key("/release/images"));
    assert!(hypervisor.hosts.is_empty());
}

#[test]
fn an_app_runs_where_the_locket_places_it_from_its_evaluated_output_and_serves_its_hostnames() {
    let declared = declared();
    let site = &declared.declaration.components["site"];
    assert_eq!(hosts(site), ["exeter"]);
    assert_eq!(site.hostnames, ["example.org"]);
    assert_eq!(site.memory, Component::MEMORY);
    assert_eq!(site.source, Running::Store(site_built()));
}

/// The site's output and derivation.
fn site_built() -> Built {
    site().built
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
fn a_secret_with_no_owner_no_part_of_its_host_holds_is_refused() {
    let mut read = evaluated();
    of(&mut read, "exeter")
        .secrets
        .insert("api-key".parse().expect("a secret's name"), None);
    let files = files();
    assert!(matches!(
        secrets(&files, locket_of(&files), &release(), &read),
        Err(Error::Unsealed { .. })
    ));
}

#[test]
fn a_host_that_reads_sealed_files_and_runs_no_opener_is_refused() {
    let mut read = evaluated();
    of(&mut read, "laptop").secrets.insert(
        "mail-password".parse().expect("a secret's name"),
        Some("dyl".parse().expect("a user's name")),
    );
    let files = files();
    assert_eq!(
        secrets(&files, locket_of(&files), &release(), &read),
        Err(Error::Unopened(name("laptop")))
    );
}

#[test]
fn a_host_s_network_is_each_hostname_its_modules_serve_on_a_port_and_the_edges_are_its_edge_hosts()
{
    let declaration = declared().declaration;
    let mail = BTreeMap::from([(443, 10443), (25, 10025)]);
    assert_eq!(
        declaration.hosts[&name("exeter")].hostnames,
        BTreeMap::from([("mail.example.org".to_owned(), mail)])
    );
    assert!(declaration.hosts[&name("forge")].hostnames.is_empty());
    assert_eq!(declaration.edges, [name("exeter")]);
}

/// Adds to `host` of `evaluated` the hostname `hostname`, served on `ports`, with `records`.
fn serve(
    evaluated: &mut Evaluated,
    host: &str,
    hostname: &str,
    ports: &[(u16, u16)],
    records: &[(Kind, &str)],
) {
    let served = Hostname {
        ports: ports.iter().copied().collect(),
        records: records
            .iter()
            .map(|&(kind, value)| Record {
                kind,
                value: value.to_owned(),
            })
            .collect(),
    };
    of(evaluated, host)
        .hostnames
        .insert(hostname.to_owned(), served);
}

#[test]
fn hostnames_places_a_component_on_each_host_whose_modules_serve_a_hostname_on_a_port() {
    let mut served = evaluated();
    serve(&mut served, "forge", "git.example.org", &[(22, 2222)], &[]);
    serve(
        &mut served,
        "laptop",
        "notes.example.org",
        &[],
        &[(Kind::Txt, "v=spf1 -all")],
    );
    let files = files();
    let declared =
        declare(&files, locket_of(&files), &release(), &served, &keys()).expect("the declaration");
    let proxy = &declared.declaration.components["reverse-proxy"];
    assert_eq!(hosts(proxy), ["exeter", "forge"]);
}

#[test]
fn the_relay_s_hostname_points_at_the_edge() {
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
fn a_module_s_hostname_on_a_port_or_the_relay_on_a_locket_with_no_edge_is_refused() {
    let text = LOCKET.replace("[\"log\", \"object\", \"edge\"]", "[\"log\", \"object\"]");
    assert_eq!(
        refusal(&stating(&text), &evaluated(), &keys()),
        Error::Edgeless("mail.example.org".into())
    );
    let mut unserved = evaluated();
    of(&mut unserved, "exeter").hostnames.clear();
    let text = text.replace(
        "name = \"home\"",
        "name = \"home\"\n    relay = \"relay.example.org\"",
    );
    assert_eq!(
        refusal(&stating(&text), &unserved, &keys()),
        Error::Edgeless("relay.example.org".into())
    );
}

#[test]
fn a_module_s_hostname_on_port_80_is_refused() {
    let mut redirected = evaluated();
    let mail = of(&mut redirected, "exeter")
        .hostnames
        .get_mut("mail.example.org")
        .expect("mail");
    mail.ports.insert(80, 8080);
    assert_eq!(
        refusal(&files(), &redirected, &keys()),
        Error::Redirected("mail.example.org".into())
    );
}

#[test]
fn an_address_record_of_a_hostname_something_serves_is_refused() {
    let mut addressed = evaluated();
    let mail = of(&mut addressed, "exeter")
        .hostnames
        .get_mut("mail.example.org")
        .expect("mail");
    mail.records.push(Record {
        kind: Kind::A,
        value: "192.0.2.1".into(),
    });
    assert_eq!(
        refusal(&files(), &addressed, &keys()),
        Error::Addressed("mail.example.org".into())
    );
}

#[test]
fn a_machine_is_held_by_its_vendor_s_provider_with_the_host_s_firewall() {
    let (files, keys) = (files(), keys());
    let declared = declare(&files, locket_of(&files), &release(), &evaluated(), &keys)
        .expect("the declaration");
    let held = &declared.machines[&name("google-cloud")]["project-1"];
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].host, "exeter");
    assert_eq!(held[0].image, "x86_64-linux.raw.zst");
    assert_eq!(held[0].ports.tcp, [25, 80, 443]);
    let credential = keys.credentials[&name("exeter")].to_bytes().to_vec();
    assert_eq!(held[0].credential, credential);
    assert_eq!(held[0].settings, r#"{ zone = "australia-southeast1-b" }"#);
    let text = LOCKET.replace("google-cloud", "hypervisor-cloud");
    let accounts = [
        ("accounts/cloudflare/example.org.toml", ""),
        ("accounts/hypervisor-cloud/project-1.toml", ""),
    ];
    let files = Files::parse(&read(&[(Files::LOCKET, text.as_str())]), accounts, SEALED)
        .expect("the files");
    assert_eq!(
        refusal(&files, &evaluated(), &self::keys()),
        Error::Unprovided {
            host: name("exeter"),
            vendor: name("hypervisor-cloud"),
        }
    );
}

#[test]
fn a_hostname_served_twice_is_refused() {
    let mut twice = evaluated();
    serve(&mut twice, "forge", "example.org", &[(443, 8443)], &[]);
    assert_eq!(
        refusal(&files(), &twice, &keys()),
        Error::ServedTwice("example.org".into())
    );
    let mut records = evaluated();
    serve(
        &mut records,
        "forge",
        "example.org",
        &[],
        &[(Kind::Txt, "v=spf1 -all")],
    );
    let files = files();
    let declared = declare(&files, locket_of(&files), &release(), &records, &keys());
    assert!(declared.is_ok());
}

#[test]
fn a_locket_with_no_log_host_or_a_host_with_no_key_is_refused() {
    let text = LOCKET.replace("[\"log\", \"object\", \"edge\"]", "[\"edge\"]");
    let files = stating(&text);
    assert_eq!(refusal(&files, &evaluated(), &keys()), Error::NoLogs);
    let mut lacking = keys();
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
        refusal(&files, &evaluated(), &keys()),
        Error::Reserved(name("nix"))
    );
}

#[test]
fn a_topic_two_components_state_is_refused() {
    let mut evaluated = evaluated();
    let site = evaluated.apps.get_mut("site").expect("the site");
    site.component = Some("memory = \"1 MiB\"\n[topics.\"locket:build@1\"]\ncompact = true".into());
    let topic: schema::TopicName = "locket:build@1".parse().expect("a topic");
    assert_eq!(
        refusal(&files(), &evaluated, &keys()),
        Error::StatedTwice(topic)
    );
}

#[test]
fn a_host_named_by_an_app_that_the_locket_lacks_is_a_problem() {
    let text = LOCKET.replace("hosts = [\"exeter\"]", "hosts = [\"bath\"]");
    let files = stating(&text);
    assert!(matches!(
        refusal(&files, &evaluated(), &keys()),
        Error::Problem(Problem::UnknownHost { .. })
    ));
}

#[test]
fn each_app_is_built_on_the_first_platform_of_a_builder_and_each_host_s_platform_has_one() {
    let files = files();
    let apps = apps(locket_of(&files)).expect("the apps");
    let site = &apps[&name("site")];
    assert_eq!(site.reference, "github:example/site");
    assert_eq!(site.platform, Platform::X86_64Linux);
    let text = LOCKET.replace(
        "roles = [\"builder\"]\n    modules = [\"base\"]\n    users = []",
        "roles = []\n    modules = [\"base\"]\n    users = []",
    );
    assert_eq!(
        refusal(&stating(&text), &evaluated(), &keys()),
        Error::Unbuildable(name("exeter"))
    );
}

#[test]
fn each_hostname_points_at_each_public_address_of_the_edge_and_goes_to_its_zone() {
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
    let none = BTreeMap::new();
    let pending = records(
        &files,
        locket_of(&files),
        &release(),
        &evaluated(),
        &none,
        &made,
    );
    let pending = pending.expect("the records");
    assert_eq!(pending.pending.len(), 2);
    assert!(
        pending
            .pending
            .iter()
            .all(|pending| pending.vendor == "cloudflare" && pending.account == "example.org")
    );
    let unmade = BTreeSet::new();
    assert_eq!(
        records(
            &files,
            locket_of(&files),
            &release(),
            &evaluated(),
            &none,
            &unmade
        ),
        Err(Error::Unaddressed("example.org".into()))
    );
    let unzoned = Files::parse(
        &read(&[(Files::LOCKET, LOCKET)]),
        [("accounts/google-cloud/project-1.toml", "")],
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
            &unmade
        ),
        Err(Error::Unzoned("example.org".into()))
    );
}

#[test]
fn what_a_person_reads_of_a_refusal() {
    let errors = [
        Error::Lockets,
        Error::Several(vec![name("one"), name("two")]),
        Error::NoLogs,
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
        no host is of the role `log`
        `laptop`'s platform has no builder
        `nix` is a component of locket, which an app is not named as
        the hostname `example.org` is served twice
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
            "[hosts.{name}]\nplatform = \"x86_64-linux\"\nroles = [\"log\", \"builder\"]\n\
             modules = [{modules}]\nusers = []\n"
        )
    };
    let (one, two) = (stated("exeter", ""), stated("york", "\"dev\""));
    let chain = read(&[
        ("chain/one.toml", one.as_str()),
        ("chain/two.toml", two.as_str()),
    ]);
    let files =
        Files::parse(&chain, [], ["modules/dev/git/secrets/git-token.secret"]).expect("the chain");
    let one = files.locket(Some(&name("one"))).expect("the locket");
    let reading = |services: &[&str]| host(Platform::X86_64Linux, &[], &[], services, &[]);
    let mut unread = Evaluated::default();
    unread.hosts.insert(
        name("one"),
        BTreeMap::from([(name("exeter"), reading(&[]))]),
    );
    let (_, notes) = secrets(&files, one, &release(), &unread).expect("the secrets");
    assert_eq!(notes.len(), 1, "{notes:?}");
    let mut read = unread.clone();
    read.hosts.insert(
        name("two"),
        BTreeMap::from([(name("york"), reading(&["git-token"]))]),
    );
    let (_, notes) = secrets(&files, one, &release(), &read).expect("the secrets");
    assert_eq!(notes, []);
}

/// What `#locket` prints of the fixture locket less each host's system, which the flake's check
/// `evaluation` holds nix to.
const PRINTED: &str = include_str!("../../nix/checks/fixture/locket.json");

/// Returns what `#locket` prints of the fixture locket, each host's system beside it.
fn printed() -> serde_json::Value {
    let mut printed: serde_json::Value = serde_json::from_str(PRINTED).expect("JSON");
    let hosts = printed["hosts"]["fixture"]
        .as_object_mut()
        .expect("the fixture's hosts");
    for (host, evaluation) in hosts {
        evaluation["system"] = serde_json::json!({
            "path": path(&format!("system-{host}")).to_string(),
            "derivation": path(&format!("system-{host}.drv")).to_string(),
        });
    }
    printed
}

// What `manifest` reads of what nix prints is written again as nix printed it, so a stand-in that
// writes it cannot print what nix does not.
#[test]
fn what_nix_prints_is_written_again_as_nix_printed_it() {
    let printed = printed();
    let read: Printed = serde_json::from_value(printed.clone()).expect("what nix prints");
    assert_eq!(serde_json::to_value(&read).expect("JSON"), printed);
}

// What nix prints of the locket's flake is each locket's file as it read it and each host as it
// evaluates: the fixture nix's own check holds `#locket` to, each host's system beside it.
#[test]
fn what_nix_prints_of_the_flake_is_each_file_and_each_host() {
    let printed: Printed = serde_json::from_value(printed()).expect("what nix prints");
    let evaluated = Evaluated::hosts(&printed).expect("the hosts");
    let exeter = evaluated
        .host(&name("fixture"), &name("exeter"))
        .expect("exeter");
    assert_eq!(exeter.built().derivation.platform, Platform::X86_64Linux);
    assert_eq!(exeter.hostnames["mail.example.org"].ports[&25], 10025);
    assert_eq!(exeter.buckets["backup"].vendor, name("google-cloud"));
    let files = Files::parse(&printed.lockets, [], []).expect("the files");
    assert_eq!(locket_of(&files).name, name("fixture"));
}

// A host's host file is its locket's name, its own and the locket's relay, a hostname as the
// locket's file states it, or none; a key it does not know, a relay that is no hostname and a
// host file with no locket are refused.
#[test]
fn a_host_file_is_the_locket_s_name_the_host_s_and_the_locket_s_relay() {
    let file: HostFile = r#"
        locket = "home"
        host   = "laptop"
        relay  = "relay.example.org"
    "#
    .parse()
    .expect("a host file");
    assert_eq!(
        file,
        HostFile {
            locket: name("home"),
            host: name("laptop"),
            relay: Some("https://relay.example.org/".parse().expect("a relay")),
        }
    );
    let relayless: HostFile = "locket = \"home\"\nhost = \"laptop\"\n"
        .parse()
        .expect("a host file with no relay");
    assert_eq!(relayless.relay, None);
    let refused = |text: &str| text.parse::<HostFile>().expect_err(text);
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
