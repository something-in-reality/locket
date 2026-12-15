//! [`Assignment`]: what a kernel runs, and where each import of those components is delivered.
//!
//! A kernel has two inputs: its assignment, and its membership, the declaration it applies, which
//! decides who it admits and which hosts are the database's members. A host derives both from
//! the declaration it applies ([`Assignment::of`]). The operator's kernel is given the
//! components the command places on the operator ([`Assignment::new`]), and its membership is
//! the running declaration.

use std::collections::BTreeMap;

use schema::declaration::{self, Component, Declaration, Source};
use schema::{Name, native};

/// The components a kernel runs, and the target of each of their imports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Assignment {
    /// The components the kernel runs, by name.
    pub(crate) components: BTreeMap<Name, Component>,
    /// The target of each import that a route binds, by component and interface.
    routes: BTreeMap<(Name, String), Route>,
}

/// The target of an import: the component that serves it, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Route {
    /// The component that serves the import.
    pub(crate) target: Name,
    /// Whether the target is a native component.
    pub(crate) native: bool,
    /// Where the target runs.
    pub(crate) at: At,
}

/// Where a request to a component is delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum At {
    /// On this kernel.
    Here,
    /// On the kernel of this host.
    Host(Name),
    /// Nowhere: no host runs the component.
    Nowhere,
}

impl Assignment {
    /// Returns the assignment of the host `host` under `declaration`: each component the
    /// declaration places on the host, and each of their imports routed among all the
    /// declaration's components, delivered on the host the declaration chooses
    /// ([`Declaration::host`]).
    pub(crate) fn of(declaration: &Declaration, host: &Name) -> Assignment {
        let placed = declaration.components.iter();
        let components = placed
            .filter(|(_, component)| component.runs_on(host))
            .map(|(name, component)| (name.clone(), component.clone()))
            .collect();
        Assignment::routed(components, &declaration.components, |target| {
            let chosen = declaration.host(target, host);
            match chosen.and_then(|chosen| declaration.hosts.get_key_value(chosen)) {
                Some((chosen, _)) if chosen == host => At::Here,
                Some((chosen, _)) => At::Host(chosen.clone()),
                None => At::Nowhere,
            }
        })
    }

    /// Returns the assignment of the operator's kernel: `components`, and each native component
    /// except `shell`, which only a host runs, with each import routed among them and delivered on
    /// this kernel.
    pub(crate) fn new(mut components: BTreeMap<Name, Component>) -> Assignment {
        let natives = native::components();
        let natives = natives
            .into_iter()
            .filter(|(name, _, _)| name.as_str() != native::SHELL);
        for (name, world, grants) in natives {
            components.entry(name).or_insert(Component {
                source: Source::Native,
                world,
                hosts: Vec::new(),
                hostnames: Vec::new(),
                settings: BTreeMap::new(),
                grants,
                memory: 0,
            });
        }
        let reachable = components.clone();
        Assignment::routed(components, &reachable, |_| At::Here)
    }

    /// Returns the assignment of `components`, with each of their imports routed among
    /// `reachable` and delivered where `at` places the target.
    fn routed(
        components: BTreeMap<Name, Component>,
        reachable: &BTreeMap<Name, Component>,
        at: impl Fn(&str) -> At,
    ) -> Assignment {
        let mut routes = BTreeMap::new();
        for (name, component) in &components {
            for interface in &component.world.imports {
                let Some(target) = declaration::route(reachable, name, interface) else {
                    continue;
                };
                let route = Route {
                    target: target.parse().expect("a component's key is a name"),
                    native: reachable[target].source == Source::Native,
                    at: at(target),
                };
                routes.insert((name.clone(), interface.clone()), route);
            }
        }
        Assignment { components, routes }
    }

    /// Returns the target of the import `interface` of the component `component`, if a route
    /// binds it.
    pub(crate) fn route(&self, component: &Name, interface: &str) -> Option<&Route> {
        self.routes.get(&(component.clone(), interface.to_owned()))
    }

    /// Returns whether `target` is a native component the kernel runs.
    pub(crate) fn native(&self, target: &str) -> bool {
        let component = self.components.get(target);
        component.is_some_and(|component| component.source == Source::Native)
    }
}

#[cfg(test)]
mod tests {
    use schema::declaration::World;
    use schema::interface::DATABASE;
    use schema::test::{CLOUD, GUEST, SITE, declaration};

    use super::*;

    /// The interface `callee` exports and `caller` imports.
    const CALL: &str = "test:call/call@1.0.0";

    /// Returns a WebAssembly component from the release with `world`, on `hosts`.
    fn component(world: World, hosts: &[Name]) -> Component {
        Component {
            source: Source::Release,
            world,
            hosts: hosts.to_vec(),
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants: Default::default(),
            memory: 1 << 20,
        }
    }

    /// Returns `caller`, which imports [`CALL`] and `locket:database`, on `hosts`.
    fn caller(hosts: &[Name]) -> (Name, Component) {
        let world = World {
            imports: vec![CALL.to_owned(), DATABASE.to_owned()],
            exports: Vec::new(),
        };
        (Name::from_static("caller"), component(world, hosts))
    }

    /// Returns `callee`, which exports [`CALL`], on `hosts`.
    fn callee(hosts: &[Name]) -> (Name, Component) {
        let world = World {
            imports: Vec::new(),
            exports: vec![CALL.to_owned()],
        };
        (Name::from_static("callee"), component(world, hosts))
    }

    /// Returns the canonical declaration with `caller` on every host but the laptop, and
    /// `callee` on `callees`.
    fn calling(callees: &[Name]) -> Declaration {
        let mut declaration = declaration();
        declaration
            .components
            .extend([caller(&[CLOUD, GUEST]), callee(callees)]);
        declaration
    }

    /// Returns where the assignment of `host` under `declaration` delivers `caller`'s import of
    /// [`CALL`].
    fn delivered(declaration: &Declaration, host: &Name) -> At {
        let assignment = Assignment::of(declaration, host);
        let route = assignment.route(&caller(&[]).0, CALL).expect("a route");
        assert_eq!(route.target.as_str(), "callee");
        route.at.clone()
    }

    #[test]
    fn a_host_runs_each_component_the_declaration_places_on_it() {
        let declaration = declaration();
        for host in declaration.hosts.keys() {
            let assignment = Assignment::of(&declaration, host);
            let placed = declaration.components.iter();
            let placed: Vec<_> = placed
                .filter(|(_, c)| c.runs_on(host))
                .map(|(n, _)| n)
                .collect();
            assert_eq!(assignment.components.keys().collect::<Vec<_>>(), placed);
        }
        let cloud = Assignment::of(&declaration, &CLOUD);
        assert!(cloud.components.contains_key(&SITE));
        assert!(
            !Assignment::of(&declaration, &GUEST)
                .components
                .contains_key(&SITE)
        );
    }

    #[test]
    fn an_import_is_delivered_here_where_its_target_runs_here_and_otherwise_on_its_host() {
        assert_eq!(delivered(&calling(&[CLOUD]), &CLOUD), At::Here);
        assert_eq!(delivered(&calling(&[CLOUD]), &GUEST), At::Host(CLOUD));
    }

    #[test]
    fn an_import_whose_target_no_host_runs_is_delivered_nowhere() {
        assert_eq!(delivered(&calling(&[]), &GUEST), At::Nowhere);
    }

    #[test]
    fn the_operator_runs_its_components_and_every_native_but_shell_with_each_import_here() {
        let assignment = Assignment::new(BTreeMap::from([caller(&[]), callee(&[])]));
        let names: Vec<_> = assignment.components.keys().map(Name::as_str).collect();
        let expected = [
            "callee",
            "caller",
            native::KERNEL,
            native::DATABASE,
            native::PROC,
        ];
        let mut expected: Vec<_> = expected.into_iter().collect();
        expected.sort_unstable();
        assert_eq!(names, expected);
        let called = assignment.route(&caller(&[]).0, CALL).expect("a route");
        assert_eq!(
            (called.target.as_str(), called.native, &called.at),
            ("callee", false, &At::Here)
        );
        let stored = assignment.route(&caller(&[]).0, DATABASE).expect("a route");
        assert_eq!(
            (stored.target.as_str(), stored.native, &stored.at),
            (native::DATABASE, true, &At::Here)
        );
    }
}
