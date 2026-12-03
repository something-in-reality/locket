//! An app's topics, read from its component: each `<app>:topics/<topic>` interface it imports,
//! which it appends to, and each it exports, which it is handed the records of.
//!
//! A topic's interface holds the type of its values and one function, the shape
//! `wasi:http/handler` has for requests:
//!
//! ```wit
//! handle: async func(key: list<u8>, value: option<T>, blobs: list<blob>) -> result<_, refusal>;
//! ```
//!
//! An import is kept in a component only while the component calls it, and an export always, so
//! an app's outputs are the topics it appends to and its inputs every topic it handles.

use std::collections::BTreeMap;

use identity::Name;
use wasmtime::Engine;
use wasmtime::component::types::{self, ComponentItem};

/// The package of an app's topics, under the app's name as its namespace.
pub(crate) const PACKAGE: &str = "topics";

/// The function of a topic's interface.
pub(crate) const HANDLE: &str = "handle";

/// Why an app's topics are refused.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refused {
    /// The app imports another app's topic, which it may not append to.
    #[error("imports `{interface}`, another app's topic")]
    Foreign {
        /// The interface.
        interface: String,
    },
    /// The app imports a topic and its name is no WIT namespace.
    #[error(
        "imports `{interface}`, but the app's name is no WIT namespace: each word between `-` \
         starts with a letter"
    )]
    Namespace {
        /// The interface.
        interface: String,
    },
    /// The app imports a topic named as its acknowledgements are.
    #[error("imports `{interface}`, whose name the app's acknowledgements hold")]
    Reserved {
        /// The interface.
        interface: String,
    },
    /// A topic's interface holds no `handle` of a topic's shape.
    #[error(
        "`{interface}` has no `handle: async func(key: list<u8>, value: option<T>, blobs: \
         list<blob>) -> result<_, refusal>`"
    )]
    Shape {
        /// The interface.
        interface: String,
    },
}

/// An app's topics: each input, the log's topic `<producer>/<topic>`, by the exported interface
/// handed its records; and each output, by its name under the app, with its imported interface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Topics {
    /// The exported interface of each input, by the input's topic.
    pub(crate) inputs: BTreeMap<String, String>,
    /// The imported interface of each output, by the output's name.
    pub(crate) outputs: BTreeMap<String, String>,
}

impl Topics {
    /// Returns the topics of app `app`, whose component's type is `component`.
    ///
    /// # Errors
    ///
    /// [`Refused`]'s variants: an import of another app's topic, an import of a topic by an app
    /// whose name is no WIT namespace, an import named `position`, and a topic's interface without
    /// a topic's `handle`.
    pub(crate) fn of(
        app: &Name,
        engine: &Engine,
        component: &types::Component,
    ) -> Result<Topics, Refused> {
        let mut topics = Topics::default();
        for (interface, item) in component.imports(engine) {
            let Some((namespace, name)) = topic(interface) else {
                continue;
            };
            let interface = interface.to_owned();
            if !protocol::app::is_namespace(app) {
                return Err(Refused::Namespace { interface });
            }
            if namespace != app.as_str() {
                return Err(Refused::Foreign { interface });
            }
            if name == protocol::app::POSITION {
                return Err(Refused::Reserved { interface });
            }
            shape(engine, &item.ty).ok_or_else(|| Refused::Shape {
                interface: interface.clone(),
            })?;
            topics.outputs.insert(name.to_owned(), interface);
        }
        for (interface, item) in component.exports(engine) {
            let Some((namespace, name)) = topic(interface) else {
                continue;
            };
            let Ok(producer) = namespace.parse::<Name>() else {
                continue;
            };
            shape(engine, &item.ty).ok_or_else(|| Refused::Shape {
                interface: interface.to_owned(),
            })?;
            let input = protocol::app::topic(&producer, name);
            topics.inputs.insert(input, interface.to_owned());
        }
        Ok(topics)
    }
}

/// Returns the namespace and the interface of `name`, `<namespace>:topics/<interface>` with any
/// version, unless it names no topic.
fn topic(name: &str) -> Option<(&str, &str)> {
    let name = name.split_once('@').map_or(name, |(name, _)| name);
    let (package, interface) = name.split_once('/')?;
    let (namespace, package) = package.split_once(':')?;
    (package == PACKAGE).then_some((namespace, interface))
}

/// Returns `()` if `item` is an instance whose `handle` has a topic's shape.
fn shape(engine: &Engine, item: &ComponentItem) -> Option<()> {
    use types::Type;

    let ComponentItem::ComponentInstance(instance) = item else {
        return None;
    };
    let ComponentItem::ComponentFunc(handle) = instance.get_export(engine, HANDLE)?.ty else {
        return None;
    };
    let bytes = |ty: &Type| matches!(ty, Type::List(list) if list.ty() == Type::U8);
    let blob = |ty: &Type| match ty {
        Type::Record(record) => {
            let mut fields = record.fields();
            fields.len() == 1 && fields.next().is_some_and(|field| bytes(&field.ty))
        }
        _ => false,
    };
    let params: Vec<Type> = handle.params().map(|(_, ty)| ty).collect();
    let [key, Type::Option(_), Type::List(blobs)] = params.as_slice() else {
        return None;
    };
    let refusal = |ty: Option<Type>| match ty {
        Some(Type::Variant(variant)) => {
            let cases: Vec<_> = variant
                .cases()
                .map(|case| (case.name.to_owned(), case.ty))
                .collect();
            cases.len() == 2
                && cases.iter().all(|(name, ty)| {
                    ["retry", "reject"].contains(&name.as_str()) && *ty == Some(Type::String)
                })
        }
        _ => false,
    };
    let results: Vec<Type> = handle.results().collect();
    let answer = match results.as_slice() {
        [Type::Result(result)] => result.ok().is_none() && refusal(result.err()),
        _ => false,
    };
    (handle.async_() && bytes(key) && blob(&blobs.ty()) && answer).then_some(())
}

#[cfg(test)]
mod tests {
    use wasmtime::component::Component;
    use wit_component::{ComponentEncoder, StringEncoding};
    use wit_parser::{LiftLowerAbi, ManglingAndAbi, Resolve};

    use super::*;

    /// A topic's interface in WIT, its value a note.
    const TOPIC: &str = "
        record blob { hash: list<u8> }
        variant refusal { retry(string), reject(string) }
        record note { text: string }
        handle: async func(key: list<u8>, value: option<note>, blobs: list<blob>) -> result<_, refusal>;
    ";

    /// Returns the topics of app `app`, whose component's world is `world` over `interfaces`,
    /// each `<namespace>:<package>/<interface>[@<version>]` holding `body`.
    fn topics_of(
        app: &str,
        world: &str,
        interfaces: &[&str],
        body: &str,
    ) -> Result<Topics, Refused> {
        let mut wit = format!("package test:app;\n{world}\n");
        for interface in interfaces {
            let (package, rest) = interface.split_once('/').expect("a package");
            let (name, version) = match rest.split_once('@') {
                Some((name, version)) => (name, format!("@{version}")),
                None => (rest, String::new()),
            };
            wit.push_str(&format!(
                "package {package}{version} {{ interface {name} {{ {body} }} }}\n"
            ));
        }
        let mut resolve = Resolve::default();
        let package = resolve.push_str("app.wit", &wit).expect("the WIT parses");
        let world = resolve.select_world(&[package], None).expect("one world");
        let abi = ManglingAndAbi::Legacy(LiftLowerAbi::AsyncCallback);
        let mut module = wit_component::dummy_module(&resolve, world, abi);
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            StringEncoding::UTF8,
            false,
        )
        .expect("the world embeds");
        let bytes = ComponentEncoder::default()
            .module(&module)
            .and_then(|encoder| encoder.encode())
            .expect("a component");
        let engine = Engine::default();
        let component = Component::new(&engine, bytes).expect("the component compiles");
        let app = app.parse().expect("a name");
        Topics::of(&app, &engine, &component.component_type())
    }

    /// Returns the topics of app `app`, whose component imports `imports` and exports `exports`,
    /// each a topic of notes.
    fn topics(app: &str, imports: &[&str], exports: &[&str]) -> Result<Topics, Refused> {
        let world = imports
            .iter()
            .map(|import| format!("import {import};"))
            .chain(exports.iter().map(|export| format!("export {export};")))
            .collect::<String>();
        let mut interfaces: Vec<&str> = imports.iter().chain(exports).copied().collect();
        interfaces.sort();
        interfaces.dedup();
        topics_of(app, &format!("world app {{ {world} }}"), &interfaces, TOPIC)
    }

    // An app's outputs are the topics of its own namespace it imports, its inputs every topic it
    // exports, each the log's `<producer>/<topic>` whatever the version; other interfaces are no
    // topics.
    #[test]
    fn reads_inputs_from_exports_and_outputs_from_imports() {
        let topics = topics(
            "site",
            &["site:topics/pages@0.1.0", "test:other/pages"],
            &["feed:topics/items@0.2.0", "feed:other/items"],
        )
        .expect("the topics");
        assert_eq!(
            topics.outputs,
            BTreeMap::from([("pages".to_owned(), "site:topics/pages@0.1.0".to_owned())])
        );
        assert_eq!(
            topics.inputs,
            BTreeMap::from([(
                "feed/items".to_owned(),
                "feed:topics/items@0.2.0".to_owned()
            )])
        );
    }

    // An app appends only to its own topics, never to its acknowledgements, and only under a name
    // that is a WIT namespace.
    #[test]
    fn refuses_imports_it_may_not_append_to() {
        let foreign = topics("site", &["feed:topics/items"], &[]);
        assert!(
            matches!(foreign, Err(Refused::Foreign { .. })),
            "{foreign:?}"
        );
        let reserved = topics("site", &["site:topics/position"], &[]);
        assert!(
            matches!(reserved, Err(Refused::Reserved { .. })),
            "{reserved:?}"
        );
        let unnamed = topics("dev-3", &["dev:topics/items"], &[]);
        assert!(
            matches!(unnamed, Err(Refused::Namespace { .. })),
            "{unnamed:?}"
        );
        let consumer = topics("dev-3", &[], &[]).expect("an app consuming nothing");
        assert_eq!(consumer, Topics::default());
    }

    // A topic's interface holds a `handle` of a topic's shape.
    #[test]
    fn refuses_a_topic_of_another_shape() {
        let refused = topics_of(
            "site",
            "world app { import site:topics/pages; }",
            &["site:topics/pages"],
            "handle: async func(key: string);",
        );
        assert!(matches!(refused, Err(Refused::Shape { .. })), "{refused:?}");
    }

    // Every message names the interface and the rule it breaks.
    #[test]
    fn messages_name_the_rule() {
        let interface = || "feed:topics/items".to_owned();
        let messages = [
            Refused::Foreign {
                interface: interface(),
            },
            Refused::Namespace {
                interface: interface(),
            },
            Refused::Reserved {
                interface: interface(),
            },
            Refused::Shape {
                interface: interface(),
            },
        ]
        .map(|refused| refused.to_string());
        expect_test::expect![[r#"
            [
                "imports `feed:topics/items`, another app's topic",
                "imports `feed:topics/items`, but the app's name is no WIT namespace: each word between `-` starts with a letter",
                "imports `feed:topics/items`, whose name the app's acknowledgements hold",
                "`feed:topics/items` has no `handle: async func(key: list<u8>, value: option<T>, blobs: list<blob>) -> result<_, refusal>`",
            ]
        "#]].assert_debug_eq(&messages);
    }
}
