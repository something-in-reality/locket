use std::fmt;
use std::str::FromStr;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};
use crate::name::Name;

const EXPECTED: &str = "`<host>` or `<host>/<component>`";

/// A place in the tree below a locket: a host, or a component of one, written `vm` or `vm/nixos`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Path {
    pub host: Name,
    pub component: Option<Name>,
}

impl Path {
    /// Returns whether `other` is this place or below it.
    #[must_use]
    pub fn contains(&self, other: &Path) -> bool {
        self.host == other.host && (self.component.is_none() || self.component == other.component)
    }
}

impl From<Name> for Path {
    fn from(host: Name) -> Path {
        Path {
            host,
            component: None,
        }
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.component {
            Some(component) => write!(f, "{}/{component}", self.host),
            None => write!(f, "{}", self.host),
        }
    }
}

impl FromStr for Path {
    type Err = Error;

    fn from_str(text: &str) -> Result<Path> {
        let name = |part: &str| {
            part.parse::<Name>().map_err(|_| Error::Value {
                expected: EXPECTED,
                found: text.to_owned(),
                source: None,
            })
        };
        let (host, component) = match text.split_once('/') {
            Some((host, component)) => (host, Some(component)),
            None => (text, None),
        };
        Ok(Path {
            host: name(host)?,
            component: component.map(name).transpose()?,
        })
    }
}

#[cfg(feature = "test-utils")]
impl proptest::arbitrary::Arbitrary for Path {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<Path>;

    fn arbitrary_with((): Self::Parameters) -> Self::Strategy {
        use proptest::prelude::*;

        any::<(Name, Option<Name>)>()
            .prop_map(|(host, component)| Path { host, component })
            .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::Path;

    #[test]
    fn a_path_is_a_host_or_a_component_of_one() {
        for text in ["vm", "vm/nixos"] {
            let path: Path = text.parse().expect("a path");
            assert_eq!(path.to_string(), text);
        }
        for refused in ["", "/", "vm/", "/nixos", "vm/nixos/token", "VM"] {
            assert!(refused.parse::<Path>().is_err(), "{refused}");
        }
    }

    #[test]
    fn a_host_contains_itself_and_its_components_and_a_component_itself() {
        let paths = ["vm", "vm/nixos", "vm/proxy", "cloud", "cloud/nixos"];
        let paths = paths.map(|text| text.parse::<Path>().expect("a path"));
        let contained = |path: &Path| {
            let below = paths.iter().filter(|other| path.contains(other));
            below.map(ToString::to_string).collect::<Vec<_>>()
        };
        assert_eq!(contained(&paths[0]), ["vm", "vm/nixos", "vm/proxy"]);
        assert_eq!(contained(&paths[1]), ["vm/nixos"]);
        assert_eq!(contained(&paths[3]), ["cloud", "cloud/nixos"]);
    }
}
