//! Every right that a declaration gives, as a list, and what holds for each field of it: a declaration without the field
//! allows no more than with it. An older release reads a field that it does not know as missing, and a newer one
//! finds a new field missing in an older declaration, so neither allows what nobody said.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use expect_test::{expect, expect_file};
use schema::declaration::Declaration;
use schema::proxy::{Port, Route, Table};
use schema::test::filled;
use schema::{Caller, Interface, Name, Placement, UserName, native};
use serde_json::{Value, json};

use crate::fixture;
use crate::routes::{Routes, admit};

/// The name of a field that no release has.
const UNKNOWN: &str = "x-unknown";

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
        if let Some(audience) = declaration.audience(host) {
            rights.insert(format!("{host} reaches the storage as {audience}"));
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

/// A field of a type of the declaration, in the JSON of one.
struct Field {
    /// The names on the way to it, with `*` for each key of a map.
    path: String,
    /// The JSON pointer to what has it, and its own name.
    of: String,
    name: String,
}

impl Field {
    /// Returns `json` without it.
    fn left_out(&self, json: &Value) -> Value {
        let mut json = json.clone();
        fields_at(&mut json, &self.of).remove(&self.name);
        json
    }
}

fn fields_at<'a>(json: &'a mut Value, pointer: &str) -> &'a mut serde_json::Map<String, Value> {
    let of = json.pointer_mut(pointer).expect("it is there");
    of.as_object_mut().expect("an object")
}

fn read(json: &Value) -> Result<Declaration, serde_json::Error> {
    Declaration::from_body(json.to_string().as_bytes())
}

/// Returns each field in the JSON of `declaration`. An object is a type's, and no map, if one more name in it changes
/// nothing.
fn fields(declaration: &Declaration) -> (Value, Vec<Field>) {
    let json: Value = serde_json::from_slice(&declaration.to_body()).expect("JSON");
    let mut fields = Vec::new();
    let mut unread = vec![(String::new(), String::new())];
    while let Some((path, pointer)) = unread.pop() {
        let at = json.pointer(&pointer).expect("it is there");
        let Some(object) = at.as_object() else {
            continue;
        };
        let mut more = json.clone();
        fields_at(&mut more, &pointer).insert(UNKNOWN.to_owned(), json!([{ UNKNOWN: 1 }]));
        let typed = read(&more).is_ok_and(|read| read == *declaration);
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
        match read(&field.left_out(&json)) {
            Err(_) => drop(always.insert(field.path)),
            Ok(less) => assert_eq!(beyond(&less, &whole), [""; 0], "without `{path}`"),
        }
    }
    let never: Vec<&String> = empty.difference(&said).collect();
    assert!(never.is_empty(), "`filled` has nothing in {never:?}");
    // What a host needs to reach its next system. No release may leave one out, so a new field is none of them.
    let always: Vec<String> = always.into_iter().collect();
    expect![[r#"
        .builder
        .builder.host
        .builder.key
        .components
        .components.*.hosts
        .components.*.world
        .components.*.world.exports
        .components.*.world.imports
        .database
        .hosts
        .hosts.*.id
        .hosts.*.platform
        .hosts.*.system.derivation
        .hosts.*.system.path
        .hosts.*.users
        .locket
        .serial
        .storage
        .storage.address"#]]
    .assert_eq(&always.join("\n"));
}

#[test]
fn a_word_that_a_release_does_not_know_leaves_out_what_it_says_alone() {
    let whole = filled();
    let (json, _) = fields(&whole);
    let vm = |at: &str| format!("/hosts/vm/{at}");
    for (at, word, lost) in [
        (vm("platform"), "riscv64-linux", None),
        (
            vm("serve/mail.vm.example.org/443/tls"),
            "quic",
            Some("mail.vm.example.org:443"),
        ),
        (
            "/components/site/topics/site.note.v1".to_owned(),
            "10 events",
            Some("site.note.v1"),
        ),
    ] {
        let mut later = json.clone();
        *later.pointer_mut(&at).expect("it is there") = json!(word);
        let later = read(&later).expect("it is read");
        assert_eq!(beyond(&later, &whole), [""; 0], "`{word}`");
        let left = allows(&later, &whole);
        let gone = allows(&whole, &whole);
        let gone: Vec<&String> = gone.difference(&left).collect();
        assert_eq!(gone.is_empty(), lost.is_none(), "`{word}`: {gone:?}");
        assert!(
            gone.iter().all(|it| it.contains(lost.unwrap_or_default())),
            "{gone:?}"
        );
        assert_eq!(later.systems(), whole.systems());
    }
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
