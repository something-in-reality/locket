use std::collections::BTreeMap;

use locket_core::{AppName, Argument, Configuration, Record, Signed, Step, Switched};
use wasmtime::{Result, bail, format_err};
use wit_parser::{
    InterfaceId, Resolve, WorldItem, WorldKey,
    decoding::{DecodedWasm, decode},
};

use crate::{Shape, shape::Kind};

/// The world of a component: what an app needs, and what it does with events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct World {
    /// The parameters by their names.
    pub parameters: BTreeMap<String, Parameter>,
    /// The event types that the app handles, by their names, such as `switched@1`.
    pub handles: BTreeMap<String, Shape>,
    /// The event types that the app reads.
    pub reads: BTreeMap<String, Shape>,
    /// The event types that the app publishes.
    pub publishes: BTreeMap<String, Shape>,
    /// Whether the app answers web requests.
    pub web: bool,
    /// The interface of each event type that is imported, by its name in the component.
    pub(crate) imports: BTreeMap<String, String>,
    /// The interface of each event type that is handled.
    pub(crate) exports: BTreeMap<String, String>,
    /// The imports that the runtime does not provide.
    unknown: Vec<String>,
}

/// The kind of a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parameter {
    /// An account at an external service, `locket:host/account`.
    Account,
    /// The programs of a host, `locket:host/root`.
    Root,
    /// A text, `locket:host/setting`.
    Setting,
}

impl World {
    /// Reads the world of a component.
    ///
    /// The world contains the functions that the component uses, which can be fewer than its source
    /// declares.
    ///
    /// # Errors
    ///
    /// Returns an error if `component` is not a component, or if an event type has a value that
    /// can't be published, such as a stream.
    pub fn of(component: &[u8]) -> Result<Self> {
        let decoded = decode(component).map_err(|error| format_err!("{error:#}"))?;
        let DecodedWasm::Component(resolve, id) = decoded else {
            bail!("this is a WIT package, and not a component");
        };
        let mut world = Self::default();
        for (key, item) in &resolve.worlds[id].imports {
            let name = resolve.name_world_key(key);
            match item {
                WorldItem::Interface { id, .. } => world.import(&resolve, name, key, *id)?,
                WorldItem::Function(_) => world.unknown.push(name),
                WorldItem::Type { .. } => {}
            }
        }
        for (key, item) in &resolve.worlds[id].exports {
            let WorldItem::Interface { id, .. } = item else { continue };
            let name = resolve.name_world_key(key);
            if name.starts_with("wasi:http/handler@") {
                world.web = true;
            } else if let Some(ty) = type_name(&resolve, *id)
                && let Some(ty) = ty.strip_prefix("on-")
            {
                let handle = resolve.interfaces[*id].functions.get("handle");
                let shape = handle
                    .and_then(|handle| Kind::new(&resolve, &handle.params.last()?.ty).ok())
                    .and_then(
                        |kind| if let Kind::Option(it) = kind { Some(Shape(*it)) } else { None },
                    );
                let Some(shape) = shape else { bail!("`{name}` has no value that is an event") };
                world.handles.insert(ty.to_owned(), shape);
                world.exports.insert(ty.to_owned(), name);
            }
        }
        Ok(world)
    }

    fn import(
        &mut self,
        resolve: &Resolve,
        name: String,
        key: &WorldKey,
        id: InterfaceId,
    ) -> Result<()> {
        const PROVIDED: [&str; 5] =
            ["locket:log/blob@", "wasi:cli/", "wasi:clocks/", "wasi:random/", "wasi:http/types@"];

        let interface = &resolve.interfaces[id];
        let functions = &interface.functions;
        if functions.is_empty() || PROVIDED.iter().any(|it| name.starts_with(it)) {
            return Ok(());
        }
        let declared = resolve.id_of(id).unwrap_or_default();
        if matches!(key, WorldKey::Name(_)) {
            let kind = match declared.split('@').next() {
                Some("locket:host/account") => Parameter::Account,
                Some("locket:host/root") => Parameter::Root,
                Some("locket:host/setting") => Parameter::Setting,
                _ => {
                    self.unknown.push(name);
                    return Ok(());
                }
            };
            self.parameters.insert(name, kind);
            return Ok(());
        }
        let of_event = |name: &String| matches!(name.as_str(), "read" | "list" | "publish");
        let shape = Shape::of_interface(resolve, id).filter(|_| functions.keys().all(of_event));
        let (Some(ty), Some(shape)) = (type_name(resolve, id), shape) else {
            self.unknown.push(name);
            return Ok(());
        };
        if functions.contains_key("publish") {
            self.publishes.insert(ty.clone(), shape.clone());
        }
        if functions.contains_key("read") || functions.contains_key("list") {
            self.reads.insert(ty.clone(), shape);
        }
        if let Some(other) = self.imports.insert(ty.clone(), name.clone()) {
            bail!("`{name}` and `{other}` are both the event type `{ty}`");
        }
        Ok(())
    }
}

/// Returns the name of an event type: that of its interface, and the major version of its package.
fn type_name(resolve: &Resolve, id: InterfaceId) -> Option<String> {
    let interface = &resolve.interfaces[id];
    let version = resolve.packages[interface.package?].name.version.as_ref()?;
    Some(format!("{}@{}", interface.name.as_deref()?, version.major))
}

/// Links the apps of a configuration, and returns the shapes of the event types that are new.
///
/// Every import of an app has a source: the runtime, an argument, or, for the event types that it
/// reads or handles, an app, a host or an earlier event. `published` contains the shapes that the
/// log has as `shape/<type>`, and a deployment publishes those that this function returns.
///
/// # Errors
///
/// Returns each import without a source, each argument without a parameter, and each event type
/// that has two shapes.
pub fn link(
    apps: &BTreeMap<AppName, (World, BTreeMap<String, Argument>)>,
    published: &BTreeMap<String, Shape>,
) -> Result<BTreeMap<String, Shape>, Vec<LinkError>> {
    let mut errors = Vec::new();
    let mut new = BTreeMap::<String, Shape>::new();
    for (app, (world, arguments)) in apps {
        let mut error = |text| errors.push(LinkError(format!("app `{app}` {text}")));
        for name in &world.unknown {
            error(format!("imports `{name}`, which Locket does not provide"));
        }
        for (name, parameter) in &world.parameters {
            match (parameter, arguments.get(name)) {
                (Parameter::Account, Some(Argument::Account { .. }))
                | (Parameter::Root, Some(Argument::Root(_)))
                | (Parameter::Setting, Some(Argument::Setting(_))) => {}
                (Parameter::Account, _) => error(format!(
                    "needs the account `{name}`: set `{name}` to its origin, and add \
                     `apps/{app}/{name}.secret`"
                )),
                (Parameter::Root, _) => error(format!(
                    "runs programs as root on `{name}`: set `{name}` to `{{ root = \"<host>\"; }}`"
                )),
                (Parameter::Setting, _) => {
                    error(format!("needs the setting `{name}`: set `{name}` to a text"));
                }
            }
        }
        if world.web && !arguments.contains_key("address") {
            error("answers HTTP: set `address`".to_owned());
        }
        for name in arguments.keys() {
            if !(world.parameters.contains_key(name) || world.web && name == "address") {
                error(format!("has no parameter `{name}`"));
            }
        }
        for ty in world.publishes.keys().filter(|ty| of_core(ty)) {
            // r[step.publisher]
            let mut others = apps.iter().filter(|(_, (it, _))| it.publishes.contains_key(ty));
            if !OF_ONE_APP.contains(&ty.as_str()) {
                error(format!("publishes `{ty}`, which only Locket publishes"));
            } else if let Some((other, _)) = others.find(|(other, _)| *other != app) {
                error(format!("publishes `{ty}`, which app `{other}` publishes"));
            }
        }
        for (verb, types) in [("handles", &world.handles), ("reads", &world.reads)] {
            for ty in types.keys() {
                let by_app = apps.values().any(|(world, _)| world.publishes.contains_key(ty));
                if !(by_app || of_core(ty) || published.contains_key(ty)) {
                    error(format!("{verb} `{ty}`, which nothing publishes"));
                }
            }
        }
        for (ty, shape) in world.handles.iter().chain(&world.reads).chain(&world.publishes) {
            let known = published.get(ty).or_else(|| Shape::core().get(ty)).or_else(|| new.get(ty));
            if known.is_some_and(|known| known != shape) {
                error(format!("declares another shape of `{ty}` than the locket has"));
            } else if !published.contains_key(ty) {
                new.insert(ty.clone(), shape.clone());
            }
        }
    }
    if errors.is_empty() { Ok(new) } else { Err(errors) }
}

/// The event types of the core that one app publishes, `switch`.
const OF_ONE_APP: [&str; 2] = [Step::TYPE, Switched::TYPE];

/// Returns whether the event type is one of Locket.
fn of_core(ty: &str) -> bool {
    Shape::core().contains_key(ty) || ty == Shape::TYPE || ty == <Signed<Configuration>>::TYPE
}

/// An error returned when an app of a configuration can't be linked.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LinkError(String);
