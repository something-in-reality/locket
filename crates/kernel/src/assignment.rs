//! [`Assignment`]: what a kernel runs, and where each import of those components is delivered.
//!
//! A kernel has two inputs: its assignment, and its membership, the declaration it applies, which
//! decides who it admits and which hosts are the database's members. A host derives both from
//! the declaration it applies ([`Assignment::of`]). The operator's kernel is given the
//! components the command places on the operator, to which it adds its own and each native
//! component registered with it ([`Assignment::new`]), and its membership is the running
//! declaration.

use std::collections::BTreeMap;

use schema::declaration::{self, Component, Declaration};
use schema::{Interface, Name, native};

/// The components a kernel runs, and the target of each of their imports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Assignment {
    /// The components the kernel runs, by name.
    pub(crate) components: BTreeMap<Name, Component>,
    /// The target of each import that a route binds, by component and interface.
    routes: BTreeMap<Name, BTreeMap<Interface, Route>>,
}

/// The target of an import: the component that serves it, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Route {
    /// The component that serves the import.
    pub(crate) target: Name,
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
            let chosen = declaration.host(target, Some(host));
            match chosen.filter(|chosen| declaration.hosts.contains_key(*chosen)) {
                Some(chosen) if chosen == host => At::Here,
                Some(chosen) => At::Host(chosen.clone()),
                None => At::Nowhere,
            }
        })
    }

    /// Returns the assignment of the operator's kernel: `components`, the kernel's own component,
    /// and each native component for which `registered` returns true, with each import routed
    /// among them and delivered on this kernel.
    pub(crate) fn new(
        mut components: BTreeMap<Name, Component>,
        registered: impl Fn(&Name) -> bool,
    ) -> Assignment {
        let natives = native::components(&[]).into_iter();
        let assigned = natives.filter(|(name, _)| *name == native::KERNEL || registered(name));
        for (name, component) in assigned {
            components.entry(name).or_insert(component);
        }
        let reachable = components.clone();
        Assignment::routed(components, &reachable, |_| At::Here)
    }

    /// Returns the assignment of `components`, with each of their imports routed among
    /// `reachable` and delivered where `at` places the target.
    fn routed(
        components: BTreeMap<Name, Component>,
        reachable: &BTreeMap<Name, Component>,
        at: impl Fn(&Name) -> At,
    ) -> Assignment {
        let mut routes: BTreeMap<Name, BTreeMap<Interface, Route>> = BTreeMap::new();
        for (name, component) in &components {
            for interface in &component.instance.world.imports {
                let Some(target) = declaration::route(reachable, name, interface) else {
                    continue;
                };
                let route = Route {
                    target: target.clone(),
                    at: at(target),
                };
                let routed = routes.entry(name.clone()).or_default();
                routed.insert(interface.clone(), route);
            }
        }
        Assignment { components, routes }
    }

    /// Returns the target of the import `interface` of the component `component`, if a route
    /// binds it.
    pub(crate) fn route(&self, component: &Name, interface: &Interface) -> Option<&Route> {
        self.routes.get(component)?.get(interface)
    }

    /// Returns the target of the import of the component `component` that `export`, an interface
    /// the kernel serves at its own version, serves ([`Interface::serves`]): an import of that
    /// version or an earlier compatible one, if a route binds it.
    pub(crate) fn served(&self, component: &Name, export: &Interface) -> Option<&Route> {
        let imports = &self.components.get(component)?.instance.world.imports;
        (imports.iter())
            .filter(|import| export.serves(import))
            .find_map(|import| self.route(component, import))
    }
}

#[cfg(test)]
mod tests {
    use schema::declaration::{Instance, Source, World};
    use schema::interface::database::DATABASE;
    use schema::test::{CLOUD, GUEST, SITE, declaration};

    use super::*;

    /// The interface `callee` exports and `caller` imports.
    const CALL: Interface = Interface::from_static("test:call/call@1.0.0");

    /// Returns a WebAssembly component from the release with `world`, on `hosts`.
    fn component(world: World, hosts: &[Name]) -> Component {
        Component {
            instance: Instance {
                source: Source::Release,
                world,
                settings: BTreeMap::new(),
                grants: Default::default(),
                memory: Some(1 << 20),
            },
            hosts: hosts.to_vec(),
            operator: false,
            hostnames: Vec::new(),
            sealed: BTreeMap::new(),
        }
    }

    /// Returns `caller`, which imports [`CALL`] and `locket:database`, on `hosts`.
    fn caller(hosts: &[Name]) -> (Name, Component) {
        let world = World {
            imports: vec![CALL, DATABASE],
            exports: Vec::new(),
        };
        (Name::from_static("caller"), component(world, hosts))
    }

    /// Returns `callee`, which exports [`CALL`], on `hosts`.
    fn callee(hosts: &[Name]) -> (Name, Component) {
        let world = World {
            imports: Vec::new(),
            exports: vec![CALL],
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
        let route = assignment.route(&caller(&[]).0, &CALL).expect("a route");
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
    fn an_import_the_kernel_serves_at_a_later_compatible_version_is_found_by_that_version() {
        let mut declaration = calling(&[CLOUD]);
        let callee = callee(&[]).0;
        let exporter = declaration.components.get_mut(&callee).expect("the callee");
        let later = Interface::from_static("test:call/call@1.2.0");
        exporter.instance.world.exports = vec![later.clone()];
        let assignment = Assignment::of(&declaration, &CLOUD);
        let caller = caller(&[]).0;
        let served = |export| {
            assignment
                .served(&caller, export)
                .map(|route| &route.target)
        };
        assert_eq!(served(&later), Some(&callee));
        let incompatible = Interface::from_static("test:call/call@2.0.0");
        assert_eq!(served(&incompatible), None);
    }

    #[test]
    fn the_operator_runs_its_components_its_own_and_each_registered_native_with_each_import_here() {
        let components = BTreeMap::from([caller(&[]), callee(&[])]);
        let assignment = Assignment::new(components, |name| *name == native::DATABASE);
        let names: Vec<_> = assignment.components.keys().cloned().collect();
        let mut expected = vec![
            callee(&[]).0,
            caller(&[]).0,
            native::KERNEL,
            native::DATABASE,
        ];
        expected.sort_unstable();
        assert_eq!(names, expected);
        let called = assignment.route(&caller(&[]).0, &CALL).expect("a route");
        assert_eq!((called.target.as_str(), &called.at), ("callee", &At::Here));
        let stored = assignment
            .route(&caller(&[]).0, &DATABASE)
            .expect("a route");
        assert_eq!((&stored.target, &stored.at), (&native::DATABASE, &At::Here));
    }

    #[test]
    fn the_operator_runs_no_native_that_is_not_registered() {
        let assignment = Assignment::new(BTreeMap::new(), |_| false);
        let names: Vec<_> = assignment.components.keys().collect();
        assert_eq!(names, [&native::KERNEL]);
    }
}
