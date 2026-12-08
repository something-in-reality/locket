//! The declaration a manifest states, given what its files evaluated to, and the machines its
//! hosts state.

use std::collections::BTreeMap;

use identity::{Credential, Format as _, Name, Names, Root, Seed};
use locket::declaration::{Component, Declaration, Grants, Host, Hosts, Platform, Setting, Source};
use locket::machine::{Machine, Ports};
use locket::provider::Resource as _;
use locket::{Blob, Request as _, log, nix};
use manifest::Manifest;
use world::{Wasi, World};
use zeroize::Zeroizing;

use crate::evaluation::listening;
use crate::resources::EDGE;

/// The component whose key on each of its hosts signs persons' tokens.
pub(crate) const ISSUER: &str = "authentication";

/// The name a component of an operator's holds its sealed settings by, each sealed as to a host
/// of that name.
pub(crate) const OPERATOR: &str = "operator";

/// What a manifest's files evaluated to.
#[derive(Debug, Default)]
pub(crate) struct Gathered {
    /// Each switched host's system, by host.
    pub(crate) systems: BTreeMap<String, nix::Derivation>,
    /// Each component's source and world, by component.
    pub(crate) components: BTreeMap<String, (Source, World)>,
    /// The plaintext of each secret, by component and secret.
    pub(crate) secrets: BTreeMap<(String, String), Zeroizing<Vec<u8>>>,
}

/// Returns the declaration `manifest` states, with what its files evaluated to, its hosts' ids
/// and its issuers derived from `root`, and each secret sealed to each host its component runs on.
///
/// # Errors
///
/// Returns every problem of the declaration: those of [`Declaration::problems`]; a component
/// that was not evaluated or whose secret was not read; a grant of an import its world lacks; a
/// machine whose provider does not handle `locket:machine@1`; and names served while no host
/// runs [`EDGE`].
pub(crate) fn declaration(
    manifest: &Manifest,
    root: &Seed<Root>,
    mut gathered: Gathered,
) -> Result<Declaration, Vec<String>> {
    let locket = root.child(&manifest.name);
    let mut problems = Vec::new();
    let hosts = manifest
        .hosts
        .iter()
        .map(|(name, host)| {
            let stated = Host {
                id: *locket.child(name).id().as_bytes(),
                platform: host.platform,
                system: gathered.systems.remove(name.as_str()),
                machine: host.machine.clone(),
            };
            (name.to_string(), stated)
        })
        .collect();
    let mut components = BTreeMap::new();
    for (name, stated) in &manifest.components {
        let Some((source, world)) = gathered.components.remove(name.as_str()) else {
            problems.push(format!("`{name}` was not evaluated"));
            continue;
        };
        problems.extend(unimported(name.as_str(), &stated.grants, &world));
        let mut settings: BTreeMap<String, Setting> = stated
            .settings
            .iter()
            .map(|(key, value)| (key.clone(), Setting::Value(value.clone())))
            .collect();
        let holders: Vec<&str> = match &stated.hosts {
            Hosts::Named(hosts) => hosts.iter().map(String::as_str).collect(),
            Hosts::Operator => vec![OPERATOR],
        };
        for secret in &stated.secrets {
            let key = (name.to_string(), secret.to_string());
            let Some(plaintext) = gathered.secrets.get(&key) else {
                problems.push(format!("secret `{secret}` of `{name}` was not read"));
                continue;
            };
            let aad = [name.as_str().as_bytes(), secret.as_str().as_bytes()];
            let sealed = holders
                .iter()
                .filter_map(|&holder| {
                    let seed = locket.child(&holder.parse().ok()?);
                    Some((holder.to_owned(), seed.seal(&aad, plaintext).encode()))
                })
                .collect();
            settings.insert(secret.to_string(), Setting::Sealed(sealed));
        }
        let component = Component {
            source,
            world: world.lines,
            hosts: stated.hosts.clone(),
            names: stated.names.clone(),
            access: stated.access.clone(),
            settings,
            grants: stated.grants.clone(),
            memory: stated.memory,
        };
        components.insert(name.to_string(), component);
    }
    let issuer: Name = ISSUER.parse().expect("`authentication` is a DNS label");
    let issuers = placed(manifest, ISSUER)
        .iter()
        .map(|host| *locket.child(host).component(&issuer).id().as_bytes())
        .collect();
    let declaration = Declaration {
        locket: manifest.name.to_string(),
        hosts,
        components,
        issuers,
    };

    let providers = declaration.handlers(Machine::PACKAGE);
    for (name, host) in &manifest.hosts {
        if let Some(machine) = &host.machine
            && !providers.contains(&machine.provider.as_str())
        {
            problems.push(format!(
                "`{name}` is made by `{}`, which does not handle `{}`",
                machine.provider,
                Machine::PACKAGE
            ));
        }
    }
    let named = declaration
        .components
        .iter()
        .filter(|(_, component)| !component.names.is_empty());
    if placed(manifest, EDGE).is_empty() {
        problems.extend(
            named.map(|(name, _)| format!("`{name}` serves names, and no host runs `{EDGE}`")),
        );
    }
    problems.extend(declaration.problems());
    problems.sort();
    problems.dedup();
    if problems.is_empty() {
        Ok(declaration)
    } else {
        Err(problems)
    }
}

/// Returns the machines `declaration`'s hosts state, by the component that provides each: each
/// with the image of its platform among `images`, its host's credential minted under `root`, and
/// the ports its host admits, those of `ports` and those its components listen on.
///
/// A credential names the hosts of the component that handles `locket:log@1` as its store hosts.
///
/// # Errors
///
/// Returns the platform `images` holds no image of.
pub(crate) fn machines(
    manifest: &Manifest,
    root: &Seed<Root>,
    declaration: &Declaration,
    ports: &BTreeMap<String, Ports>,
    images: &BTreeMap<Platform, Blob>,
) -> Result<BTreeMap<String, Vec<Machine>>, String> {
    let stores = declaration
        .handler(log::Request::PACKAGE)
        .map_or_else(Vec::new, |log| placed(manifest, log));
    let mut machines: BTreeMap<String, Vec<Machine>> = BTreeMap::new();
    for (name, host) in &manifest.hosts {
        let Some(stated) = &host.machine else {
            continue;
        };
        let image = images
            .get(&host.platform)
            .ok_or_else(|| format!("no image of `{}`", host.platform.as_str()))?;
        let names = Names {
            locket: manifest.name.clone(),
            host: name.clone(),
        };
        let credential = Credential::new(root, names, &stores, None);
        let mut admitted = ports.get(name.as_str()).cloned().unwrap_or_default();
        admitted.tcp.extend(listening(manifest, name));
        admitted.tcp.sort_unstable();
        admitted.tcp.dedup();
        let machine = Machine {
            host: name.to_string(),
            platform: host.platform,
            settings: stated.settings.clone(),
            image: image.clone(),
            credential: credential.to_bytes().to_vec(),
            addresses: Vec::new(),
            ports: admitted,
        };
        machines
            .entry(stated.provider.clone())
            .or_default()
            .push(machine);
    }
    Ok(machines)
}

/// Returns the hosts of `manifest` that run `component`, in its order.
fn placed(manifest: &Manifest, component: &str) -> Vec<Name> {
    match manifest
        .components
        .get(component)
        .map(|component| &component.hosts)
    {
        Some(Hosts::Named(hosts)) => hosts.iter().filter_map(|host| host.parse().ok()).collect(),
        Some(Hosts::Operator) | None => Vec::new(),
    }
}

/// Returns a problem for each grant of `component` that scopes an import `world` lacks.
fn unimported(component: &str, grants: &Grants, world: &World) -> Vec<String> {
    let sockets = &grants.sockets;
    let scopes = [
        (
            "filesystem",
            !grants.filesystem.is_empty(),
            world.wasi.contains(&Wasi::Filesystem),
        ),
        (
            "state",
            grants.state,
            world.wasi.contains(&Wasi::Filesystem),
        ),
        (
            "sockets",
            !sockets.listen.is_empty() || !sockets.connect.is_empty(),
            world.wasi.contains(&Wasi::Sockets),
        ),
        (
            "http",
            !grants.http.is_empty(),
            world.wasi.contains(&Wasi::HttpClient),
        ),
        ("proc", !grants.proc.is_empty(), world.proc),
    ];
    scopes
        .into_iter()
        .filter(|&(_, granted, imported)| granted && !imported)
        .map(|(grant, _, _)| {
            format!("`{component}` is granted `{grant}`, which its world does not import")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use identity::Sealed;
    use locket::declaration::Line;
    use locket::{Hash, Interface};

    use super::*;

    const MANIFEST: &str = r#"
        name = "home"
        [hosts.exeter]
        platform = "aarch64-linux"
        modules = ["base"]
        machine = { google-cloud = { zone = "z" } }
        [hosts.laptop]
        platform = "aarch64-darwin"
        [components.log]
        hosts = ["exeter"]
        grants = { state = true }
        [components.authentication]
        hosts = ["exeter"]
        [components.reverse-proxy]
        hosts = ["exeter"]
        grants = { sockets = { listen = [443] } }
        [components.google-cloud]
        hosts = "operator"
        secrets = ["token"]
        [components.site]
        source = "site"
        hosts = ["exeter", "laptop"]
        names = ["example.org"]
        secrets = ["password"]
        settings = { greeting = "hello" }
    "#;

    fn root() -> Seed<Root> {
        Seed::from_words(&(["abandon"; 23].join(" ") + " art")).expect("the zero key")
    }

    fn blob(byte: u8) -> Blob {
        Blob {
            hash: Hash([byte; 32]),
            size: 1,
            media_type: "application/wasm".into(),
        }
    }

    fn line(package: &str, interface: Interface) -> Line {
        Line {
            package: package.into(),
            interface,
        }
    }

    fn world(lines: Vec<Line>, wasi: &[Wasi]) -> World {
        World {
            package: "component:x".into(),
            name: "x".into(),
            lines,
            wasi: wasi.iter().copied().collect::<BTreeSet<_>>(),
            proc: false,
        }
    }

    fn gathered() -> Gathered {
        let system = nix::Derivation {
            path: "/nix/store/a-system.drv".into(),
            platform: Platform::Aarch64Linux,
            closure: blob(1),
        };
        let components = [
            (
                "log",
                world(
                    vec![line("locket:log@1", Interface::Handler)],
                    &[Wasi::Filesystem],
                ),
            ),
            ("authentication", world(vec![], &[])),
            ("reverse-proxy", world(vec![], &[Wasi::Sockets])),
            (
                "google-cloud",
                world(vec![line("locket:machine@1", Interface::Handler)], &[]),
            ),
            (
                "site",
                world(vec![line("locket:log@1", Interface::Producer)], &[]),
            ),
        ];
        Gathered {
            systems: [("exeter".to_owned(), system)].into(),
            components: components
                .into_iter()
                .map(|(name, world)| (name.to_owned(), (Source::Blob(blob(2)), world)))
                .collect(),
            secrets: [
                (
                    ("google-cloud".to_owned(), "token".to_owned()),
                    Zeroizing::new(b"t".to_vec()),
                ),
                (
                    ("site".to_owned(), "password".to_owned()),
                    Zeroizing::new(b"p".to_vec()),
                ),
            ]
            .into(),
        }
    }

    #[test]
    fn declaration_derives_ids_issuers_and_sealed_settings() {
        let (root, manifest) = (root(), Manifest::parse(MANIFEST).expect("a manifest"));
        let declaration = declaration(&manifest, &root, gathered()).expect("a declaration");
        let locket = root.child(&manifest.name);
        let exeter = locket.child(&"exeter".parse().expect("a name"));
        assert_eq!(declaration.hosts["exeter"].id, *exeter.id().as_bytes());
        assert_eq!(
            declaration.hosts["exeter"]
                .system
                .as_ref()
                .map(|system| system.closure.hash),
            Some(Hash([1; 32]))
        );
        assert_eq!(declaration.hosts["laptop"].system, None);
        let issuer = exeter.component(&"authentication".parse().expect("a name")).id();
        assert_eq!(declaration.issuers, [*issuer.as_bytes()]);

        let site = &declaration.components["site"];
        assert_eq!(site.settings["greeting"], Setting::Value("hello".into()));
        let Setting::Sealed(sealed) = &site.settings["password"] else {
            panic!("a sealed setting");
        };
        assert_eq!(sealed.keys().collect::<Vec<_>>(), ["exeter", "laptop"]);
        let opened = exeter.open(
            &[b"site", b"password"],
            &Sealed::decode(&sealed["exeter"]).expect("sealed"),
        );
        assert_eq!(*opened.expect("opens"), b"p");

        let Setting::Sealed(sealed) = &declaration.components["google-cloud"].settings["token"]
        else {
            panic!("a sealed setting");
        };
        let operator = locket.child(&OPERATOR.parse().expect("a name"));
        let opened = operator.open(
            &[b"google-cloud", b"token"],
            &Sealed::decode(&sealed[OPERATOR]).expect("sealed"),
        );
        assert_eq!(*opened.expect("opens"), b"t");
    }

    #[test]
    fn problems_refuse_the_declaration() {
        let manifest =
            Manifest::parse(&MANIFEST.replace("google-cloud = { zone", "hypervisor = { zone"))
                .expect("a manifest");
        let mut gathered = gathered();
        gathered
            .components
            .get_mut("reverse-proxy")
            .expect("reverse-proxy")
            .1
            .wasi
            .clear();
        gathered.secrets.clear();
        let problems = declaration(&manifest, &root(), gathered).expect_err("problems");
        assert_eq!(
            problems,
            [
                "`exeter` is made by `hypervisor`, which does not handle `locket:machine@1`",
                "`reverse-proxy` is granted `sockets`, which its world does not import",
                "secret `password` of `site` was not read",
                "secret `token` of `google-cloud` was not read",
            ]
        );
    }

    #[test]
    fn machines_carry_image_credential_and_ports() {
        let (root, manifest) = (root(), Manifest::parse(MANIFEST).expect("a manifest"));
        let declaration = declaration(&manifest, &root, gathered()).expect("a declaration");
        let ports = [(
            "exeter".to_owned(),
            Ports {
                tcp: vec![25],
                udp: vec![4433],
            },
        )]
        .into();
        let images = [(Platform::Aarch64Linux, blob(3))].into();
        let made = machines(&manifest, &root, &declaration, &ports, &images).expect("machines");
        let [machine] = &made["google-cloud"][..] else {
            panic!("one machine");
        };
        assert_eq!(
            (machine.host.as_str(), &machine.image),
            ("exeter", &blob(3))
        );
        assert_eq!(
            machine.ports,
            Ports {
                tcp: vec![25, 443],
                udp: vec![4433]
            }
        );
        let credential = Credential::<identity::Host>::try_from(machine.credential.as_slice())
            .expect("a credential");
        let locket = root.child(&manifest.name);
        let exeter = locket.child(&"exeter".parse().expect("a name"));
        assert_eq!(credential.seed().id(), exeter.id());
        assert_eq!(credential.stores(), [exeter.id()]);

        let refused = machines(&manifest, &root, &declaration, &ports, &BTreeMap::new());
        assert_eq!(
            refused.expect_err("no image"),
            "no image of `aarch64-linux`"
        );
    }
}
