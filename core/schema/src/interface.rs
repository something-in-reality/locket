//! [`Interface`], and each interface of locket's WIT as a constant, generated from the WIT.

use std::borrow::Cow;

use semver::{Comparator, Op, Version};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

include!(concat!(env!("OUT_DIR"), "/interface.rs"));

/// An interface of a WIT package, as a world names it: `wasi:http/handler@0.3.2`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Interface(Cow<'static, str>);

identity::text!(Interface, is_interface, ParseError, |text| ParseError::new(
    "interface",
    text
));

impl Interface {
    /// Returns the interface `text`, which the build script has read from the WIT.
    pub(crate) const fn read(text: &'static str) -> Interface {
        Interface(Cow::Borrowed(text))
    }

    #[must_use]
    pub fn namespace(&self) -> &str {
        (self.0.split_once(':')).map_or(&self.0, |(namespace, _)| namespace)
    }

    /// Returns the interface's package, without its version.
    #[must_use]
    pub fn package(&self) -> &str {
        (self.0.split_once('/')).map_or(&self.0, |(package, _)| package)
    }

    #[must_use]
    pub fn unversioned(&self) -> &str {
        (self.0.split_once('@')).map_or(&self.0, |(unversioned, _)| unversioned)
    }

    #[must_use]
    pub fn eq_ignore_version(&self, other: &Interface) -> bool {
        self.unversioned() == other.unversioned()
    }

    /// Returns whether an export of `self` serves an import of `import`: the same interface, at a
    /// version that Cargo's caret requirement admits.
    #[must_use]
    pub fn serves(&self, import: &Interface) -> bool {
        match (self.version(), import.version()) {
            (Some(at), Some(wanted)) => self.eq_ignore_version(import) && caret(wanted, at),
            (None, None) => self == import,
            (Some(_), None) | (None, Some(_)) => false,
        }
    }

    fn version(&self) -> Option<&str> {
        self.0.split_once('@').map(|(_, version)| version)
    }
}

fn caret(wanted: &str, at: &str) -> bool {
    let (Ok(wanted), Ok(at)) = (Version::parse(wanted), Version::parse(at)) else {
        return false;
    };
    let requirement = Comparator {
        op: Op::Caret,
        major: wanted.major,
        minor: Some(wanted.minor),
        patch: Some(wanted.patch),
        pre: wanted.pre,
    };
    requirement.matches(&at)
}

fn is_interface(text: &str) -> bool {
    let (unversioned, version) = match text.split_once('@') {
        Some((unversioned, version)) => (unversioned, Some(version)),
        None => (text, None),
    };
    let names = unversioned
        .split_once('/')
        .and_then(|(package, interface)| Some((package.split_once(':')?, interface)));
    names.is_some_and(|((namespace, package), interface)| {
        [namespace, package, interface].into_iter().all(is_label)
    }) && version.is_none_or(|version| Version::parse(version).is_ok())
}

/// Returns whether `text` is a label of the component model: words joined by `-`, each a letter followed by
/// letters and digits, all lowercase or all uppercase.
fn is_label(text: &str) -> bool {
    text.split('-').all(|word| {
        let is = |cased: fn(&char) -> bool| {
            word.starts_with(|first: char| cased(&first))
                && word.chars().all(|it| cased(&it) || it.is_ascii_digit())
        };
        is(char::is_ascii_lowercase) || is(char::is_ascii_uppercase)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(text: &str) -> Interface {
        text.parse().expect("an interface")
    }

    #[test]
    fn an_export_serves_an_import_of_its_interface_at_an_earlier_compatible_version() {
        let serves = |export, import| interface(export).serves(&interface(import));
        assert!(serves("a:b/c@1.2.0", "a:b/c@1.0.0"));
        assert!(serves("a:b/c@1.0.0", "a:b/c@1.0.0"));
        assert!(!serves("a:b/c@1.0.0", "a:b/c@1.2.0"));
        assert!(!serves("a:b/c@2.0.0", "a:b/c@1.0.0"));
        assert!(!serves("a:b/d@1.2.0", "a:b/c@1.0.0"));
        assert!(!serves("a:e/c@1.2.0", "a:b/c@1.0.0"));
        assert!(serves("wasi:http/handler@0.3.2", "wasi:http/handler@0.3.0"));
        assert!(!serves(
            "wasi:http/handler@0.4.0",
            "wasi:http/handler@0.3.0"
        ));
        assert!(serves(
            "wasi:config/store@0.2.0",
            "wasi:config/store@0.2.0-rc.1"
        ));
        assert!(!serves(
            "wasi:config/store@0.2.0-rc.1",
            "wasi:config/store@0.2.0"
        ));
    }

    #[test]
    fn an_interface_without_a_version_serves_only_itself() {
        let serves = |export, import| interface(export).serves(&interface(import));
        assert!(serves("a:b/c", "a:b/c"));
        assert!(!serves("a:b/c", "a:b/c@1.0.0"));
        assert!(!serves("a:b/c@1.0.0", "a:b/c"));
    }

    #[test]
    fn an_interface_names_its_namespace_package_and_unversioned_self() {
        let handler = interface("wasi:http/handler@0.3.2");
        assert_eq!(handler.namespace(), "wasi");
        assert_eq!(handler.package(), "wasi:http");
        assert_eq!(handler.unversioned(), "wasi:http/handler");
        assert!(handler.eq_ignore_version(&interface("wasi:http/handler@0.4.0")));
        assert!(handler.eq_ignore_version(&interface("wasi:http/handler")));
        assert!(!handler.eq_ignore_version(&interface("wasi:http/types@0.3.2")));
        assert_eq!(interface("a:b/c").unversioned(), "a:b/c");
    }

    #[test]
    fn an_interface_is_a_package_interface_of_labels_with_a_semantic_version() {
        let accepted = [
            "a:b/c",
            "wasi:http/handler@0.3.2",
            "wasi:config/store@0.2.0-rc.1",
            "my-org:my-pkg/my-iface@1.0.0+build.01",
            "a:b/HTTP-v2@1.0.0-0.alpha-1",
        ];
        for text in accepted {
            assert_eq!(interface(text).as_str(), text);
        }
        let refused = [
            "",
            "c",
            "a:b",
            "a/c",
            "a:b/c@",
            "a:b/c@1",
            "a:b/c@1.0",
            "a:b/c@01.0.0",
            "a:b/c@1.0.0-",
            "a:b/c@1.0.0-01",
            "a:b/c@1.0.0+",
            "a:b/c@1.0.0-a..b",
            "a:b/c@18446744073709551616.0.0",
            "a:b/c/d@1.0.0",
            "a:b:c/d@1.0.0",
            "A:b/Cd@1.0.0",
            "a:b/c-@1.0.0",
            "a:b/-c@1.0.0",
            "a:b/1c@1.0.0",
            "a:b/c@1.0.0@1.0.0",
        ];
        for text in refused {
            assert!(text.parse::<Interface>().is_err(), "{text}");
        }
    }
}
