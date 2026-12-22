//! The connections of 3.0.0 admit exactly the calls that the routes and grants of 2.0.0 do, over
//! every component of the release and every topic: the check that the first can replace the
//! second.

use std::collections::BTreeSet;
use std::path::Path;

use schema::connection::{Connections, Names};
use schema::declaration::{Declaration, Mode};
use schema::native::DATABASE;
use schema::{Interface, Name, Placement, Principal, Site};
use wit_parser::{Resolve, Type};

use crate::fixture::Fixture;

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

/// Returns the interface `name` of the contract's package `database`, as a world names it.
fn database(resolve: &Resolve, name: &str) -> Interface {
    let (package, id) = (resolve.package_names.iter())
        .find(|(package, _)| package.namespace == "locket" && package.name == "database")
        .expect("the package `database`");
    assert!(resolve.packages[*id].interfaces.contains_key(name));
    let interface = package.interface_id(name);
    interface.parse().expect("an interface")
}

/// Returns the connections that say what the declaration of 2.0.0 says of `component`: each
/// import to each component that exports it, for every name, or, for an interface of the database,
/// for the topics that the component's grants let it read or write.
fn translated(
    declaration: &Declaration,
    component: &Name,
    [read, write]: &[Interface; 2],
) -> Connections {
    let own = &declaration.components[component].instance;
    let topics = |import: &Interface| -> Option<Vec<Names>> {
        let how = match import {
            import if import == read => Mode::Read,
            import if import == write => Mode::Write,
            _ => return None,
        };
        let topics = own.grants.topics.keys();
        let topics = topics.filter(|topic| own.grants.uses(topic, how));
        let names = topics.map(|topic| topic.to_string().parse().expect("names"));
        Some(names.collect())
    };
    let mut connections = Connections::default();
    for import in &own.world.imports {
        let names = topics(import).unwrap_or_else(|| vec![Names::ALL]);
        for (target, exporter) in &declaration.components {
            let world = &exporter.instance.world;
            // An interface its exporter also imports is one between its own instances.
            let peers = world.imports.iter().any(|at| at.eq_ignore_version(import));
            if world.exports(import) && (target == component || !peers) {
                connections = connections.with(import.clone(), target.clone(), names.clone());
            }
        }
    }
    connections
}

#[test]
fn connections_admit_exactly_what_routes_and_grants_did() {
    let declaration = Fixture::new().declaration();
    let contract = contract();
    let database = ["read", "write"].map(|name| database(&contract, name));
    let interfaces: BTreeSet<&Interface> = (declaration.components.values())
        .flat_map(|component| {
            let world = &component.instance.world;
            world.imports.iter().chain(&world.exports)
        })
        .collect();
    let (mut asked, mut admitted) = (0, 0);
    for (component, declared) in &declaration.components {
        let connections = translated(&declaration, component, &database);
        for host in &declared.hosts {
            let placement = Placement {
                component: component.clone(),
                site: Site::Host(host.clone()),
            };
            let caller = Principal::Component(placement.clone());
            let targets = declaration.components.keys();
            for (target, interface) in
                targets.flat_map(|target| interfaces.iter().map(move |at| (target, *at)))
            {
                if database.contains(interface) {
                    continue;
                }
                let before = declaration.admits(&caller, target, interface);
                let now = connections.admits(interface, target, None).is_ok();
                assert_eq!(now, before, "{caller} calls {interface} of {target}");
                asked += 1;
                admitted += usize::from(now);
            }
            for topic in declaration.topics.keys() {
                for (interface, mode) in database.iter().zip([Mode::Read, Mode::Write]) {
                    let before = declaration.admits(&caller, &DATABASE, interface)
                        && declaration.uses(&placement, topic, mode);
                    let name = topic.to_string();
                    let now = connections
                        .admits(interface, &DATABASE, Some(&name))
                        .is_ok();
                    assert_eq!(now, before, "{caller} uses {topic} to {mode}");
                    asked += 1;
                    admitted += usize::from(now);
                }
            }
        }
    }
    println!("{asked} questions, {admitted} admitted");
    assert!(admitted > 0 && admitted < asked);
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
