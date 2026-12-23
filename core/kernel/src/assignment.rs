//! What a kernel runs, and where a call to each component is delivered.

use std::collections::BTreeMap;

use schema::declaration::{self, Component, Declaration, Refused};
use schema::{Interface, Name};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Assignment {
    /// Every component of the declaration.
    components: BTreeMap<Name, Component>,
    at: BTreeMap<Name, At>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum At {
    Here,
    Host(Name),
    Nowhere,
}

impl Assignment {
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

    pub(crate) fn runs(&self) -> impl Iterator<Item = (&Name, &Component)> {
        let here = |name: &Name| self.at.get(name) == Some(&At::Here);
        (self.components.iter()).filter(move |(name, _)| here(name))
    }

    pub(crate) fn run(&self, name: &Name) -> Option<&Component> {
        let here = self.at.get(name) == Some(&At::Here);
        self.components.get(name).filter(|_| here)
    }

    /// Returns the component that answers `interface`, and where, or `None` unless one component
    /// alone does.
    pub(crate) fn answering(&self, interface: &Interface) -> Option<(&Name, &At)> {
        let target = declaration::answering(&self.components, interface)?;
        Some((target, self.at.get(target).unwrap_or(&At::Nowhere)))
    }

    pub(crate) fn admits(
        &self,
        sender: &Name,
        target: &Name,
        interface: &Interface,
    ) -> Result<(), Refused> {
        declaration::admits(&self.components, sender, target, interface)
    }
}
