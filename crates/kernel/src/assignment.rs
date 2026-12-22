//! [`Assignment`]: what a kernel runs, and where a call to each component is delivered.
//!
//! A kernel has two inputs: its assignment, and its membership, the declaration it applies, which
//! decides who it admits and which hosts are the database's members. A host derives both from
//! the declaration it applies ([`Assignment::of`]). The operator's kernel is given the
//! components the command places on the operator, to which it adds its own and each native
//! component registered with it ([`Assignment::new`]), and its membership is the running
//! declaration.

use std::collections::BTreeMap;

use schema::declaration::{Component, Declaration};
use schema::{Interface, Name, native};

/// The components a kernel runs, and where each component it reaches runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Assignment {
    /// The components the kernel runs, by name.
    pub(crate) components: BTreeMap<Name, Component>,
    /// Where a call to each component is delivered, by the component's name.
    at: BTreeMap<Name, At>,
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
    /// declaration places on the host, with a call to any of the declaration's components delivered
    /// on the host the declaration chooses ([`Declaration::host`]).
    pub(crate) fn of(declaration: &Declaration, host: &Name) -> Assignment {
        let placed = declaration.components.iter();
        let placed = placed.filter(|(_, component)| component.runs_on(host));
        let components = placed.map(|(name, component)| (name.clone(), component.clone()));
        let at = declaration.components.keys().map(|target| {
            let chosen = declaration.host(target, Some(host));
            let at = match chosen.filter(|chosen| declaration.hosts.contains_key(*chosen)) {
                Some(chosen) if chosen == host => At::Here,
                Some(chosen) => At::Host(chosen.clone()),
                None => At::Nowhere,
            };
            (target.clone(), at)
        });
        Assignment {
            components: components.collect(),
            at: at.collect(),
        }
    }

    /// Returns the assignment of the operator's kernel: `components`, the kernel's own component,
    /// and each native component for which `registered` returns true, with a call to any of them
    /// delivered on this kernel.
    pub(crate) fn new(
        mut components: BTreeMap<Name, Component>,
        registered: impl Fn(&Name) -> bool,
    ) -> Assignment {
        let natives = native::components(&[], &[]).into_iter();
        let assigned = natives.filter(|(name, _)| *name == native::KERNEL || registered(name));
        for (name, component) in assigned {
            components.entry(name).or_insert(component);
        }
        let at = components.keys().map(|name| (name.clone(), At::Here));
        Assignment {
            at: at.collect(),
            components,
        }
    }

    /// Returns the component that answers the import `interface` of the component `component`, and
    /// where, or `None` unless the import is connected to one component alone.
    pub(crate) fn target(&self, component: &Name, interface: &Interface) -> Option<(&Name, &At)> {
        let instance = &self.components.get(component)?.instance;
        let target = instance.connections.target(interface)?;
        Some((target, self.at.get(target).unwrap_or(&At::Nowhere)))
    }
}

#[cfg(test)]
mod tests {
    use schema::connection::{Connections, Names};
    use schema::declaration::{Instance, Source, World};
    use schema::interface::database::READ;
    use schema::test::{CLOUD, GUEST, SITE, declaration};

    use super::*;

    /// The interface `callee` exports and `caller` imports.
    const CALL: Interface = Interface::from_static("test:call/call@1.0.0");

    /// Returns a WebAssembly component from the release with `world` and `connections`, on `hosts`.
    fn component(world: World, connections: Connections, hosts: &[Name]) -> Component {
        Component {
            instance: Instance {
                source: Source::Release,
                world,
                settings: BTreeMap::new(),
                connections,
                memory: Some(1 << 20),
            },
            hosts: hosts.to_vec(),
            operator: false,
            hostnames: Vec::new(),
            sealed: BTreeMap::new(),
        }
    }

    /// Returns `caller`, which imports [`CALL`], connected to `callee`, and `locket:database/read`,
    /// connected to the database, on `hosts`.
    fn caller(hosts: &[Name]) -> (Name, Component) {
        let world = World {
            imports: vec![CALL, READ],
            exports: Vec::new(),
        };
        let connections = Connections::default()
            .with(CALL, Name::from_static("callee"), [Names::ALL])
            .with(READ, native::DATABASE, [Names::ALL]);
        (
            Name::from_static("caller"),
            component(world, connections, hosts),
        )
    }

    /// Returns `callee`, which exports [`CALL`], on `hosts`.
    fn callee(hosts: &[Name]) -> (Name, Component) {
        let world = World {
            imports: Vec::new(),
            exports: vec![CALL],
        };
        (
            Name::from_static("callee"),
            component(world, Connections::default(), hosts),
        )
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
        let (target, at) = assignment
            .target(&caller(&[]).0, &CALL)
            .expect("one component");
        assert_eq!(target.as_str(), "callee");
        at.clone()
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
        let target = |interface: &Interface| assignment.target(&names[1], interface);
        assert_eq!(target(&CALL), Some((&names[0], &At::Here)));
        assert_eq!(target(&READ), Some((&native::DATABASE, &At::Here)));
        assert_eq!(target(&schema::interface::database::WRITE), None);
    }

    #[test]
    fn the_operator_runs_no_native_that_is_not_registered() {
        let assignment = Assignment::new(BTreeMap::new(), |_| false);
        let names: Vec<_> = assignment.components.keys().collect();
        assert_eq!(names, [&native::KERNEL]);
    }
}
