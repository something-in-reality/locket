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
    "nix database locket:database/read@3.0.0 locket.build.v3",
    "nix database locket:database/write@3.0.0 locket.build.v3",
    "nix kernel locket:kernel/host@3.0.0",
    "nix kernel locket:kernel/programs@3.0.0",
    "nix kernel locket:key/derive@1.0.0",
    "nix kernel wasi:filesystem/preopens@0.3.2",
    "nix nix locket:nix/peer@4.1.0",
    "nix-darwin database locket:database/read@3.0.0 locket.switch.v4",
    "nix-darwin database locket:database/write@3.0.0 locket.switch.v4",
    "nix-darwin kernel locket:kernel/host@3.0.0",
    "nix-darwin kernel locket:kernel/programs@3.0.0",
    "nix-darwin kernel locket:key/open@1.0.0",
    "nix-darwin kernel locket:key/token@1.0.0",
    "nix-darwin kernel wasi:filesystem/preopens@0.3.2",
    "nix-darwin nix locket:nix/cache@4.1.0",
    "nixos database locket:database/read@3.0.0 locket.failure.v1",
    "nixos database locket:database/read@3.0.0 locket.switch.v4",
    "nixos database locket:database/write@3.0.0 locket.failure.v1",
    "nixos database locket:database/write@3.0.0 locket.switch.v4",
    "nixos kernel locket:kernel/host@3.0.0",
    "nixos kernel locket:kernel/programs@3.0.0",
    "nixos kernel locket:key/open@1.0.0",
    "nixos kernel locket:key/token@1.0.0",
    "nixos kernel wasi:filesystem/preopens@0.3.2",
    "nixos nix locket:nix/cache@4.1.0",
    "shell kernel locket:kernel/programs@3.0.0",
    "shell kernel locket:key/derive@1.0.0",
    "shell kernel wasi:filesystem/preopens@0.3.2",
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

#[test]
fn each_call_of_the_contract_takes_the_name_its_connection_limits_first() {
    let (nameless, functions) = nameless(&contract());
    assert!(functions > 0);
    assert_eq!(nameless, Vec::<String>::new());
}
