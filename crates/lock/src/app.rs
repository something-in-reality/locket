//! An app: what `[apps.<name>]` declares of it (its source, the hosts that run it, its domain),
//! and [`App`], what a host that runs it resolves it to with the pin `cluster.lock` records.

use identity::Name;
use nix::FlakeRef;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::manifest::Hosts;
use crate::resolution::Pin;

/// An app as `[apps.<name>]` declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declared {
    /// Where its package is built from.
    pub(crate) source: Source,
    /// The hosts that run it.
    pub(crate) hosts: Hosts,
    /// The public domain the provisioner routes to it.
    #[serde(default)]
    pub(crate) domain: Option<String>,
}

/// An app's source: a flake reference and, after a `#`, the attribute of its package.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Source {
    pub(crate) reference: FlakeRef,
    pub(crate) attribute: Option<String>,
}

impl TryFrom<String> for Source {
    type Error = Error;

    /// Parses `<reference>[#<attribute>]`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the reference or the attribute is empty.
    fn try_from(text: String) -> Result<Self> {
        let (reference, attribute) = match text.split_once('#') {
            Some((reference, attribute)) => (reference, Some(attribute)),
            None => (text.as_str(), None),
        };
        if reference.is_empty() || attribute.is_some_and(str::is_empty) {
            return Err(Error::value(
                "a flake reference with an optional `#attribute`",
                text,
            ));
        }
        Ok(Source {
            reference: FlakeRef::from(reference.to_owned()),
            attribute: attribute.map(str::to_owned),
        })
    }
}

/// An app a host runs: its name, its pinned source and the attribute of its package there, and
/// its public domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The app's name, under which every host routes `<name>.localhost` to it.
    pub name: Name,
    /// The pin of its source.
    pub source: Pin,
    /// The attribute of its package in the source, or the source's default package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    /// The public domain the provisioner routes to it; an app without one is reachable from the
    /// cluster's hosts only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_is_a_reference_and_an_optional_attribute() {
        let source =
            Source::try_from("github:012-dev/belmont#status".to_owned()).expect("a source");
        assert_eq!(source.reference.to_string(), "github:012-dev/belmont");
        assert_eq!(source.attribute.as_deref(), Some("status"));
        let source = Source::try_from("github:012-dev/notes".to_owned()).expect("a source");
        assert_eq!(source.attribute, None);
        for text in ["", "#status", "github:012-dev/belmont#"] {
            let refusal = Source::try_from(text.to_owned()).expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{text}: {refusal}");
        }
    }
}
