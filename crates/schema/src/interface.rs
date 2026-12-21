//! [`Interface`], the name of an interface of a WIT package, and the name of each interface of
//! locket's WIT root: a module for each package, with a constant for each of its interfaces,
//! generated from the WIT.

use std::borrow::Cow;

use semver::{Comparator, Op, Version};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

include!(concat!(env!("OUT_DIR"), "/interface.rs"));

/// An interface of a WIT package, as a world names it: `<namespace>:<package>/<interface>`,
/// followed by `@` and the package's version if the package has one, such as
/// `wasi:http/handler@0.3.2`.
///
/// The namespace, the package and the interface are each a label: words joined by `-`, each a
/// letter followed by letters and digits, all lowercase or all uppercase. The version is a
/// semantic version. An interface is written and read as its text, and is encoded in postcard as
/// a string. Deserializing parses the text.
///
/// # Examples
///
/// ```
/// use schema::Interface;
///
/// const HANDLER: Interface = Interface::from_static("wasi:http/handler@0.3.2");
/// let earlier: Interface = "wasi:http/handler@0.3.0".parse()?;
/// assert!(HANDLER.serves(&earlier));
/// assert_eq!(HANDLER.package(), "wasi:http");
/// for refused in ["", "wasi:http", "wasi:http/handler@0.3", "Wasi:http/handler", "handler"] {
///     assert!(refused.parse::<Interface>().is_err(), "{refused}");
/// }
/// # Ok::<(), schema::ParseError>(())
/// ```
///
/// A constant that is not an interface fails to compile:
///
/// ```compile_fail,E0080
/// const HANDLER: schema::Interface = schema::Interface::from_static("wasi:http/handler@0.3");
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Interface(Cow<'static, str>);

identity::text!(
    Interface,
    is_interface,
    "an interface is `<namespace>:<package>/<interface>`, then `@<version>` if versioned",
    ParseError,
    |text| ParseError::new("interface", text)
);

impl Interface {
    /// Returns the namespace of the interface's package: `wasi` for `wasi:http/handler@0.3.2`.
    #[must_use]
    pub fn namespace(&self) -> &str {
        (self.0.split_once(':')).map_or(&self.0, |(namespace, _)| namespace)
    }

    /// Returns the interface's package without its version: `wasi:http` for
    /// `wasi:http/handler@0.3.2`.
    #[must_use]
    pub fn package(&self) -> &str {
        (self.0.split_once('/')).map_or(&self.0, |(package, _)| package)
    }

    /// Returns the interface without its version: `wasi:http/handler` for
    /// `wasi:http/handler@0.3.2`.
    #[must_use]
    pub fn unversioned(&self) -> &str {
        (self.0.split_once('@')).map_or(&self.0, |(unversioned, _)| unversioned)
    }

    /// Returns whether `self` and `other` are one interface of one package, at any versions.
    #[must_use]
    pub fn eq_ignore_version(&self, other: &Interface) -> bool {
        self.unversioned() == other.unversioned()
    }

    /// Returns whether an export of `self` serves an import of `import`: both are one interface
    /// of one package, and the export's version is compatible with the import's as Cargo's caret
    /// requirement defines it. The major versions are equal, or below 1.0.0 the minor ones, and
    /// the export's version is at least the import's, so an export may add functions to those
    /// an import calls. An interface without a version serves only itself.
    ///
    /// # Examples
    ///
    /// ```
    /// use schema::Interface;
    ///
    /// let interface = |text: &str| text.parse::<Interface>();
    /// assert!(interface("a:b/c@1.2.0")?.serves(&interface("a:b/c@1.0.0")?));
    /// assert!(!interface("a:b/c@1.0.0")?.serves(&interface("a:b/c@1.2.0")?));
    /// assert!(!interface("a:b/c@2.0.0")?.serves(&interface("a:b/c@1.0.0")?));
    /// # Ok::<(), schema::ParseError>(())
    /// ```
    #[must_use]
    pub fn serves(&self, import: &Interface) -> bool {
        match (self.version(), import.version()) {
            (Some(at), Some(wanted)) => self.eq_ignore_version(import) && caret(wanted, at),
            (None, None) => self == import,
            (Some(_), None) | (None, Some(_)) => false,
        }
    }

    /// Returns the text of the interface's version, if it has one.
    fn version(&self) -> Option<&str> {
        self.0.split_once('@').map(|(_, version)| version)
    }
}

/// Returns whether the version `at` meets the caret requirement of the version `wanted`. Each is
/// the version of an [`Interface`], which [`is_interface`] checks is a semantic version, as
/// `semver` parses it.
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

/// Returns whether `bytes` are `namespace:package/interface`, each a [label](is_label), followed
/// by `@` and a [version](is_version) or by nothing.
const fn is_interface(bytes: &[u8]) -> bool {
    let Some(colon) = position(bytes, b':', 0) else {
        return false;
    };
    let Some(slash) = position(bytes, b'/', colon + 1) else {
        return false;
    };
    let end = match position(bytes, b'@', slash + 1) {
        Some(at) => at,
        None => bytes.len(),
    };
    is_label(bytes, 0, colon)
        && is_label(bytes, colon + 1, slash)
        && is_label(bytes, slash + 1, end)
        && (end == bytes.len() || is_version(bytes, end + 1))
}

/// Returns the position of the first `byte` in `bytes`, starting at `from`.
const fn position(bytes: &[u8], byte: u8, from: usize) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == byte {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// Returns whether `bytes` from `start` to `end` are a label of the component model: words joined
/// by `-`, each a letter followed by letters and digits, all lowercase or all uppercase.
const fn is_label(bytes: &[u8], start: usize, end: usize) -> bool {
    let mut at = start;
    loop {
        if at >= end {
            return false;
        }
        let upper = bytes[at].is_ascii_uppercase();
        if !upper && !bytes[at].is_ascii_lowercase() {
            return false;
        }
        at += 1;
        while at < end && bytes[at] != b'-' {
            let byte = bytes[at];
            let cased = if upper {
                byte.is_ascii_uppercase()
            } else {
                byte.is_ascii_lowercase()
            };
            if !cased && !byte.is_ascii_digit() {
                return false;
            }
            at += 1;
        }
        if at == end {
            return true;
        }
        at += 1;
    }
}

/// Returns whether `bytes` from `start` are a semantic version as `semver` parses it:
/// `major.minor.patch`, each a [number](number), then `-` and the pre-release's
/// [identifiers](identifiers) if it has one, then `+` and the build metadata's if it has any.
const fn is_version(bytes: &[u8], start: usize) -> bool {
    let mut at = start;
    let mut part = 0;
    while part < 3 {
        if part > 0 {
            if at >= bytes.len() || bytes[at] != b'.' {
                return false;
            }
            at += 1;
        }
        at = match number(bytes, at) {
            Some(end) => end,
            None => return false,
        };
        part += 1;
    }
    if at < bytes.len() && bytes[at] == b'-' {
        at = match identifiers(bytes, at + 1, true) {
            Some(end) => end,
            None => return false,
        };
    }
    if at < bytes.len() && bytes[at] == b'+' {
        at = match identifiers(bytes, at + 1, false) {
            Some(end) => end,
            None => return false,
        };
    }
    at == bytes.len()
}

/// The largest number of a version, `u64::MAX`, as text.
const LARGEST: &[u8] = b"18446744073709551615";

/// Returns the end of the number of a version that begins at `start`: `0`, or digits that do not
/// begin with `0`, at most `u64::MAX`.
const fn number(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    let digits = end - start;
    if digits == 0 || (digits > 1 && bytes[start] == b'0') || digits > LARGEST.len() {
        return None;
    }
    if digits == LARGEST.len() {
        let mut at = 0;
        while at < digits {
            if bytes[start + at] != LARGEST[at] {
                return if bytes[start + at] < LARGEST[at] {
                    Some(end)
                } else {
                    None
                };
            }
            at += 1;
        }
    }
    Some(end)
}

/// Returns the end of the identifiers of a pre-release or of build metadata that begin at
/// `start`: identifiers of ASCII letters, digits and `-`, none empty, joined by `.`, which end at
/// `+` or at the end of `bytes`. An identifier of a pre-release, which is `numbered`, that has
/// only digits has no leading `0`.
const fn identifiers(bytes: &[u8], start: usize, numbered: bool) -> Option<usize> {
    let mut at = start;
    loop {
        let begin = at;
        let mut digits = true;
        while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'-') {
            digits = digits && bytes[at].is_ascii_digit();
            at += 1;
        }
        if at == begin || (numbered && digits && at - begin > 1 && bytes[begin] == b'0') {
            return None;
        }
        if at < bytes.len() && bytes[at] == b'.' {
            at += 1;
            continue;
        }
        return Some(at);
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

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

    proptest! {
        // A version is an interface's exactly when `semver` parses it, so `serves` reads the
        // version of every interface.
        #[test]
        fn a_version_is_an_interfaces_exactly_when_semver_parses_it(
            version in "[0-9]{1,21}\\.[0-9]{1,3}\\.[0-9]{1,3}(-[0-9a-zA-Z.-]{0,6})?(\\+[0-9a-zA-Z.-]{0,6})?",
        ) {
            let parsed = format!("a:b/c@{version}").parse::<Interface>();
            prop_assert_eq!(parsed.is_ok(), Version::parse(&version).is_ok(), "{}", version);
        }
    }

    #[test]
    fn the_largest_number_of_a_version_is_u64_max() {
        let at = |number: &str| format!("a:b/c@{number}.0.0").parse::<Interface>().is_ok();
        assert!(at("18446744073709551615"));
        assert!(!at("18446744073709551616"));
        assert!(!at("99999999999999999999"));
        assert!(at("9999999999999999999"));
    }
}
