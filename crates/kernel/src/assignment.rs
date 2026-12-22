//! [`Assignment`]: what a kernel runs, and where a call to each component is delivered.
//!
//! A host's kernel derives both from the declaration it applies ([`Assignment::of`]).

use std::collections::BTreeMap;

use schema::declaration::{self, Component, Declaration, Refused};
use schema::{Interface, Name};

/// The components a kernel knows, and where each of them runs for it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Assignment {
    /// Each component, by name: those the kernel runs, and every other of the declaration.
    components: BTreeMap<Name, Component>,
    /// Where a call to each component is delivered, by the component's name.
    at: BTreeMap<Name, At>,
}

/// Where a request to a component is delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum At {
    /// On this kernel, which runs it.
    Here,
    /// On the kernel of this host.
    Host(Name),
    /// Nowhere: no host runs the component.
    Nowhere,
}

impl Assignment {
    /// Returns the assignment of the host `host` under `declaration`: the host runs each component
    /// the declaration places on it, and a call to any other is delivered on the host the
    /// declaration chooses ([`Declaration::host`]).
    pub(crate) fn of(declaration: &Declaration, host: &Name) -> Assignment {
        let at = declaration.components.keys().map(|target| {
            let chosen = declaration.host(target, host);
            let at = match chosen.filter(|chosen| declaration.hosts.contains_key(*chosen)) {
                Some(chosen) if chosen == host => At::Here,
                Some(chosen) => At::Host(chosen.clone()),
                None => At::Nowhere,
            };
            (target.clone(), at)
        });
        Assignment {
            at: at.collect(),
            components: declaration.components.clone(),
        }
    }

    /// Returns each component the kernel runs, by name.
    pub(crate) fn runs(&self) -> impl Iterator<Item = (&Name, &Component)> {
        let here = |name: &Name| self.at.get(name) == Some(&At::Here);
        (self.components.iter()).filter(move |(name, _)| here(name))
    }

    /// Returns the component `name`, if the kernel runs it.
    pub(crate) fn run(&self, name: &Name) -> Option<&Component> {
        let here = self.at.get(name) == Some(&At::Here);
        self.components.get(name).filter(|_| here)
    }

    /// Returns the component that answers `interface`, and where, or `None` unless one component
    /// alone does ([`declaration::answering`]).
    pub(crate) fn answering(&self, interface: &Interface) -> Option<(&Name, &At)> {
        let target = declaration::answering(&self.components, interface)?;
        Some((target, self.at.get(target).unwrap_or(&At::Nowhere)))
    }

    /// Checks a call by the component `sender` of `interface` of the component `target`
    /// ([`declaration::admits`]).
    ///
    /// # Errors
    ///
    /// Returns [`Refused`] if the worlds of the two do not admit it.
    pub(crate) fn admits(
        &self,
        sender: &Name,
        target: &Name,
        interface: &Interface,
    ) -> Result<(), Refused> {
        declaration::admits(&self.components, sender, target, interface)
    }
}

#[cfg(test)]
mod tests {
    use schema::declaration::{Instance, Source, World};
    use schema::test::{CLOUD, GUEST, SITE, declaration};

    use super::*;

    /// The interface `callee` exports.
    const CALL: Interface = Interface::from_static("test:call/call@1.0.0");

    /// The component that exports [`CALL`].
    const CALLEE: Name = Name::from_static("callee");

    /// Returns [`CALLEE`], of the release, on `hosts`.
    fn callee(hosts: &[Name]) -> (Name, Component) {
        let component = Component {
            instance: Instance {
                source: Source::Release,
                world: World {
                    imports: Vec::new(),
                    exports: vec![CALL],
                },
                settings: BTreeMap::new(),
                memory: Some(1 << 20),
            },
            hosts: hosts.to_vec(),
            hostnames: Vec::new(),
            sealed: BTreeMap::new(),
            topics: BTreeMap::new(),
        };
        (CALLEE, component)
    }

    /// Returns the canonical declaration with [`CALLEE`] on `hosts`.
    fn calling(hosts: &[Name]) -> Declaration {
        let mut declaration = declaration();
        declaration.components.extend([callee(hosts)]);
        declaration
    }

    #[test]
    fn a_host_runs_each_component_the_declaration_places_on_it() {
        let declaration = declaration();
        for host in declaration.hosts.keys() {
            let assignment = Assignment::of(&declaration, host);
            let placed = declaration.components.iter();
            let placed: Vec<_> = placed.filter(|(_, c)| c.runs_on(host)).collect();
            assert_eq!(assignment.runs().collect::<Vec<_>>(), placed);
        }
        let runs = |host| Assignment::of(&declaration, host).run(&SITE).is_some();
        assert_eq!([&CLOUD, &GUEST].map(runs), [true, false]);
    }

    #[test]
    fn a_call_is_delivered_here_where_its_target_runs_here_and_otherwise_on_its_host() {
        for (hosts, host, expected) in [
            (vec![CLOUD], CLOUD, At::Here),
            (vec![CLOUD], GUEST, At::Host(CLOUD)),
            (vec![], GUEST, At::Nowhere),
        ] {
            let assignment = Assignment::of(&calling(&hosts), &host);
            assert_eq!(assignment.answering(&CALL), Some((&CALLEE, &expected)));
        }
    }
}
