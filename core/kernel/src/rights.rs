//! Every right that a declaration gives, as a list, and what holds for each field of it: a declaration without the field
//! allows no more than with it. An older release reads a field that it does not know as missing, and a newer one
//! finds a new field missing in an older declaration, so neither allows what nobody said.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use expect_test::{expect, expect_file};
use schema::declaration::Declaration;
use schema::proxy::{Port, Route, Table};
use schema::test::{WORD, fields, filled, later, read, words};
use schema::{Caller, Interface, Name, Placement, UserName, native, nix};
use serde_json::{Value, json};

use crate::fixture;
use crate::routes::{Routes, admit};

/// Returns the rights that `declaration` gives, a line each, on hosts whose systems have the components of `systems`.
/// It asks what the kernel, the database, the proxy and the controllers ask.
fn allows(declaration: &Declaration, systems: &Declaration) -> BTreeSet<String> {
    let mut rights = BTreeSet::new();
    let declaration = Arc::new(declaration.clone());
    let routes = |host: &Name| {
        let installed = systems.runs(host).filter(|(name, _)| !native::is(name));
        let installed = installed.map(|(name, component)| {
            (
                name.clone(),
                fixture::installed(name, component.world.clone()),
            )
        });
        let routes = Routes {
            declaration: Arc::clone(&declaration),
            installed: Arc::new(installed.collect()),
            host: host.clone(),
        };
        (host.clone(), routes)
    };
    let kernels: BTreeMap<Name, Routes> = systems.hosts.keys().map(routes).collect();
    let users: BTreeSet<&UserName> = systems.hosts.values().flat_map(|it| &it.users).collect();
    let users = users.into_iter().flat_map(|user| {
        kernels.keys().map(|host| Caller::User {
            user: user.clone(),
            host: host.clone(),
        })
    });
    let components = systems.components.keys().flat_map(|component| {
        kernels.keys().map(|host| Placement {
            component: component.clone(),
            host: host.clone(),
        })
    });
    let components: Vec<Placement> = components.collect();
    let callers = components.iter().cloned().map(Caller::Component);
    let callers: Vec<Caller> = callers.chain(users).chain([Caller::Holder]).collect();
    let worlds = systems
        .components
        .values()
        .map(|component| &component.world);
    let interfaces = worlds.flat_map(|world| world.imports.iter().chain(&world.exports));
    let interfaces: BTreeSet<&Interface> = interfaces.collect();
    for caller in &callers {
        for Placement { component, host } in &components {
            for interface in &interfaces {
                // The kernels of the caller and of the component both judge a call.
                let judges = caller.host().into_iter().chain([host]);
                let admits = |judge: &Name| {
                    let routes = Some(&kernels[judge]);
                    admit(routes, caller, (component, host), interface).is_ok()
                };
                if judges.into_iter().all(admits) {
                    rights.insert(format!("{caller} calls {interface} of {component}@{host}"));
                }
            }
        }
        if let Caller::User { user, host } = caller
            && declaration.has(host, user).is_ok()
        {
            rights.insert(format!("{caller} deploys"));
        }
        if let Caller::Component(_) = caller {
            let topics = systems.topics();
            let topics = topics
                .keys()
                .filter(|topic| declaration.owns(caller, topic));
            rights.extend(topics.map(|topic| format!("{caller} has {topic}")));
        }
    }
    for (host, routes) in &kernels {
        let running = routes.running().into_keys();
        rights.extend(running.map(|component| format!("{host} runs {component}")));
        if declaration.backs_up(host) {
            rights.insert(format!("{host} has a backup in the storage"));
        }
    }
    let table = Table::of(&declaration).expect("its hostnames form a table");
    for (public, port) in table.ports {
        let routes = match port {
            Port::Named(routes) => routes,
            Port::Raw(name, forwarded) => [(name, Route::Forward(forwarded))].into(),
        };
        rights.extend(routes.into_iter().map(|(name, route)| match route {
            Route::App => {
                let app = declaration.app(name.as_str()).expect("the app");
                format!("the proxy serves {name}:{public} from {app}")
            }
            Route::Forward(it) => {
                let (host, port, tls) = (it.host, it.forward.port, it.forward.tls);
                format!("the proxy forwards {name}:{public} to {host}:{port}, {tls}")
            }
        }));
    }
    for (component, declared) in &declaration.components {
        let opens = declared.sealed.iter().flat_map(|(secret, item)| {
            let hosts = item.0.keys();
            hosts.map(move |host| format!("component:{component}@{host} opens {secret}"))
        });
        rights.extend(opens);
    }
    for (provider, made) in &declaration.resources {
        // A provider makes what is written for its own version, which that of `systems` is.
        let own = &systems.resources[provider].versions;
        let hosts = own
            .iter()
            .filter(|(host, own)| made.versions.get(*host) == Some(*own));
        for (host, _) in hosts {
            let makes = made.places.iter().flat_map(|(place, resources)| {
                let resources = resources.iter();
                resources.map(move |(name, how)| {
                    format!("{provider} on {host} makes {name} of {place}: {how}")
                })
            });
            rights.extend(makes);
        }
    }
    rights.extend(
        declaration
            .losing
            .iter()
            .map(|key| format!("{key} may be lost")),
    );
    rights
}

/// Returns what `declaration` allows and `whole` does not.
fn beyond(declaration: &Declaration, whole: &Declaration) -> Vec<String> {
    let allowed = allows(declaration, whole);
    allowed.difference(&allows(whole, whole)).cloned().collect()
}

#[test]
fn a_declaration_without_one_of_its_fields_allows_no_more_or_is_not_read() {
    let whole = filled();
    let (json, fields) = fields(&whole);
    let (mut always, mut empty) = (BTreeSet::new(), BTreeSet::new());
    let mut said = BTreeSet::new();
    for field in fields {
        let path = &field.path;
        let value = &json.pointer(&field.of).expect("it is there")[&field.name];
        let nothing = [json!(null), json!(""), json!([]), json!({})].contains(value);
        let at = if nothing { &mut empty } else { &mut said };
        at.insert(path.clone());
        match read::<Declaration>(&field.left_out(&json)) {
            Err(_) => drop(always.insert(field.path)),
            Ok(less) => assert_eq!(beyond(&less, &whole), [""; 0], "without `{path}`"),
        }
    }
    let never: Vec<&String> = empty.difference(&said).collect();
    assert!(never.is_empty(), "`filled` has nothing in {never:?}");
    // What a host needs to reach its next system. No release may leave one out, so a new field is none of them.
    let always: Vec<String> = always.into_iter().collect();
    expect![[r#"
        .builder.host
        .builder.key
        .components
        .components.*.hosts
        .components.*.world
        .components.*.world.exports
        .components.*.world.imports
        .hosts
        .hosts.*.id
        .hosts.*.platform
        .hosts.*.system
        .hosts.*.system.derivation
        .hosts.*.system.path
        .hosts.*.users
        .locket
        .serial"#]]
    .assert_eq(&always.join("\n"));
}

#[test]
fn a_later_release_that_renames_all_that_it_may_is_read_and_allows_no_more() {
    let whole = filled();
    let later: Declaration = read(&later(&whole)).expect("it is read");
    assert_eq!(beyond(&later, &whole), [""; 0]);
    assert_eq!(later.systems(), whole.systems());
}

/// Returns what `declaration` has `host` switch to, and where it gets that from.
fn switches(declaration: &Declaration, host: &Name) -> Value {
    let part = declaration.part(&nix::NIXOS, host);
    let mut places = part.resources().expect("its places");
    let mut own = places.remove(host.as_str()).expect("the host's");
    let mut system = own.remove(nix::SYSTEM).expect("a system");
    // What it boots tells whether it restarts, and is read of the system itself where nobody says it. Whether
    // the host builds it follows from the two platforms.
    let said = system.as_object_mut().expect("an object");
    said.retain(|name, _| ["system", "builder"].contains(&name.as_str()));
    system
}

#[test]
fn a_word_that_a_release_does_not_know_is_as_if_nobody_had_said_it() {
    let whole = filled();
    let mut refused = BTreeSet::new();
    for (path, json) in words(&whole) {
        let Ok(later) = read::<Declaration>(&json) else {
            refused.insert(path);
            continue;
        };
        // A text that means nothing to this release is known, whatever it says.
        if serde_json::json!(later).to_string().contains(WORD) {
            continue;
        }
        assert_eq!(beyond(&later, &whole), [""; 0], "`{path}`");
        for (host, system) in later.systems() {
            assert_eq!(whole.systems()[&host], system, "`{path}`");
        }
        // No host stays behind for a word that is read: each is told of the same system, from the same
        // builder.
        for host in later.hosts.keys() {
            assert_eq!(switches(&later, host), switches(&whole, host), "`{path}`");
        }
        let hosts = whole.hosts.len() - usize::from(path == ".hosts.* (name)");
        assert_eq!(later.systems().len(), hosts, "`{path}`");
    }
    // What a host needs of itself to reach its next system, and the locket.
    let refused: Vec<String> = refused.into_iter().collect();
    expect![[r#"
        .builder.host
        .builder.key
        .hosts.*.id
        .hosts.*.system.derivation
        .hosts.*.system.path
        .locket"#]]
    .assert_eq(&refused.join("\n"));
}

fn saved() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("declarations")
}

fn list(rights: &BTreeSet<String>) -> String {
    rights.iter().map(|right| format!("{right}\n")).collect()
}

/// `current.json` and `current.txt` are of this release: `UPDATE_EXPECT=1` writes them, and the release has a copy
/// of them by the name of its version, which no later one changes.
#[test]
fn a_declaration_of_each_release_is_read_and_allows_what_it_allowed() {
    let filled = filled();
    let json: Value = serde_json::from_slice(&filled.to_body()).expect("JSON");
    let json = serde_json::to_string_pretty(&json).expect("JSON");
    expect_file![saved().join("current.json")].assert_eq(&format!("{json}\n"));
    expect_file![saved().join("current.txt")].assert_eq(&list(&allows(&filled, &filled)));
    for file in std::fs::read_dir(saved()).expect("a directory") {
        let path = file.expect("a file").path();
        if path.extension().is_some_and(|it| it == "json") {
            let body = std::fs::read(&path).expect("it is read");
            let declaration = Declaration::from_body(&body).expect("each release's is read");
            let rights = list(&allows(&declaration, &declaration));
            let allowed = std::fs::read_to_string(path.with_extension("txt"));
            assert_eq!(rights, allowed.expect("its rights"), "{}", path.display());
        }
    }
}
