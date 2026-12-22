//! What the components of the release may call, against a list of what each calls: a connection
//! that a `component.toml` adds or drops is a change of this list.

use std::collections::BTreeSet;
use std::path::Path;

use schema::Interface;
use schema::interface::database;
use schema::native::DATABASE;
use wit_parser::{Resolve, Type};

use crate::fixture::Fixture;

/// Each interface that a component on a host calls, as `<caller> <target> <interface>`, with the
/// topic for an interface of the database.
const CALLS: &[&str] = &[
    "builder builder locket:nix/peer@4.1.0",
    "builder database locket:database/read@3.0.0 locket.build.v3",
    "builder database locket:database/write@3.0.0 locket.build.v3",
    "builder kernel locket:kernel/host@3.0.0",
    "builder kernel locket:kernel/programs@3.0.0",
    "builder kernel locket:key/derive@1.0.0",
    "builder kernel wasi:filesystem/preopens@0.3.2",
    "cloudflare database locket:database/read@3.0.0 locket.status.v5",
    "cloudflare database locket:database/read@3.0.0 locket.thing.v1",
    "cloudflare database locket:database/write@3.0.0 locket.thing.v1",
    "cloudflare edge wasi:http/client@0.3.2",
    "cloudflare kernel locket:kernel/host@3.0.0",
    "cloudflare kernel locket:key/open@1.0.0",
    "database database locket:database/peer@3.0.0",
    "edge database locket:database/read@3.0.0 locket.certificate.v4",
    "edge database locket:database/write@3.0.0 locket.certificate.v4",
    "edge edge locket:edge/edge@2.0.0",
    "edge kernel locket:kernel/apps@3.0.0",
    "edge kernel locket:kernel/host@3.0.0",
    "edge kernel locket:key/derive@1.0.0",
    "edge kernel locket:key/open@1.0.0",
    "edge kernel wasi:filesystem/preopens@0.3.2",
    "edge kernel wasi:sockets/ip-name-lookup@0.3.2",
    "edge kernel wasi:sockets/types@0.3.2",
    "github database locket:database/read@3.0.0 locket.thing.v1",
    "github database locket:database/write@3.0.0 locket.thing.v1",
    "github edge wasi:http/client@0.3.2",
    "github kernel locket:kernel/host@3.0.0",
    "github kernel locket:key/open@1.0.0",
    "kernel database locket:database/read@3.0.0 locket.declaration.v8",
    "kernel database locket:database/read@3.0.0 locket.status.v5",
    "kernel database locket:database/write@3.0.0 locket.diagnostic.v3",
    "kernel database locket:database/write@3.0.0 locket.status.v5",
    "kernel site wasi:http/handler@0.3.2",
    "nix-darwin builder locket:nix/cache@4.1.0",
    "nix-darwin database locket:database/read@3.0.0 locket.switch.v4",
    "nix-darwin database locket:database/write@3.0.0 locket.switch.v4",
    "nix-darwin kernel locket:kernel/host@3.0.0",
    "nix-darwin kernel locket:kernel/programs@3.0.0",
    "nix-darwin kernel locket:key/open@1.0.0",
    "nix-darwin kernel locket:key/token@1.0.0",
    "nix-darwin kernel wasi:filesystem/preopens@0.3.2",
    "nixos builder locket:nix/cache@4.1.0",
    "nixos database locket:database/read@3.0.0 locket.failure.v1",
    "nixos database locket:database/read@3.0.0 locket.switch.v4",
    "nixos database locket:database/write@3.0.0 locket.failure.v1",
    "nixos database locket:database/write@3.0.0 locket.switch.v4",
    "nixos kernel locket:kernel/host@3.0.0",
    "nixos kernel locket:kernel/programs@3.0.0",
    "nixos kernel locket:key/open@1.0.0",
    "nixos kernel locket:key/token@1.0.0",
    "nixos kernel wasi:filesystem/preopens@0.3.2",
];

#[test]
fn the_release_calls_what_it_lists_and_nothing_else() {
    let declaration = Fixture::new().declaration();
    let interfaces: BTreeSet<&Interface> = (declaration.components.values())
        .flat_map(|component| {
            let world = &component.instance.world;
            world.imports.iter().chain(&world.exports)
        })
        .collect();
    let (mut asked, mut admitted) = (0, BTreeSet::new());
    for (caller, component) in &declaration.components {
        if component.hosts.is_empty() {
            continue;
        }
        let connections = &component.instance.connections;
        for target in declaration.components.keys() {
            for &interface in &interfaces {
                let call = format!("{caller} {target} {interface}");
                if ![database::READ, database::WRITE].contains(interface) || *target != DATABASE {
                    asked += 1;
                    if !connections.names(interface, target).is_empty() {
                        admitted.insert(call);
                    }
                    continue;
                }
                for topic in declaration.topics.keys() {
                    asked += 1;
                    let topic = topic.as_str();
                    if connections.admits(interface, target, Some(topic)).is_ok() {
                        admitted.insert(format!("{call} {topic}"));
                    }
                }
            }
        }
    }
    let admitted: Vec<&str> = admitted.iter().map(String::as_str).collect();
    assert_eq!(admitted, CALLS, "of {asked} calls");
}

/// What every user of a host calls, as `<target> <interface> <names>`.
const USERS: [&str; 2] = [
    "database locket:database/read@3.0.0 *",
    "login locket:login/login@3.0.0 *",
];

#[test]
fn a_host_has_the_users_the_file_lists_and_each_calls_the_same() {
    let declaration = Fixture::new().declaration();
    let called = declaration.users.0.iter().flat_map(|(interface, targets)| {
        targets.iter().map(move |(target, names)| {
            let names: Vec<String> = names.iter().map(ToString::to_string).collect();
            format!("{target} {interface} {}", names.join(" "))
        })
    });
    assert_eq!(called.collect::<Vec<_>>(), USERS);
    let users = declaration.hosts.iter().flat_map(|(host, listed)| {
        let users = listed.users.iter();
        users.map(move |user| format!("{user}@{host}"))
    });
    assert_eq!(users.collect::<Vec<_>>(), ["alice@exeter", "alice@mac"]);
}

/// Returns the WIT of the contract, in which each package of locket's own is the contract's, and
/// each of WASI's the root's.
fn contract() -> Resolve {
    let top = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let mut resolve = Resolve::default();
    let clocks = top.join("crates/locket/wit/deps/clocks.wit");
    resolve.push_file(clocks).expect("WASI's clocks");
    let contract = resolve.push_dir(top.join("contract/wit"));
    contract.expect("the contract's WIT");
    resolve
}

/// Returns the functions of the contract's own packages whose first parameter is not a string, as
/// `<package>/<interface>.<function>`, and how many functions there are.
fn nameless(resolve: &Resolve) -> (Vec<String>, usize) {
    let (mut nameless, mut functions) = (Vec::new(), 0);
    for (_, interface) in &resolve.interfaces {
        let Some(package) = interface.package.map(|id| &resolve.packages[id].name) else {
            continue;
        };
        if package.namespace != "locket" {
            continue;
        }
        for (name, function) in &interface.functions {
            functions += 1;
            let first = function.params.first().map(|param| param.ty);
            if first != Some(Type::String) {
                let interface = interface.name.as_deref().unwrap_or_default();
                nameless.push(format!("{}/{interface}.{name}", package.name));
            }
        }
    }
    (nameless, functions)
}

// A login has no name: a user logs in as themselves alone.
#[test]
fn each_call_of_the_contract_but_a_login_takes_the_name_its_connection_limits_first() {
    let (nameless, functions) = nameless(&contract());
    assert!(functions > nameless.len());
    assert_eq!(nameless, ["login/login.run"]);
}
