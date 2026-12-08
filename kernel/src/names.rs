//! The names of a component's imports and exports.

use locket::Interface;

/// The five interfaces of a package.
const INTERFACES: [Interface; 5] = [
    Interface::Client,
    Interface::Handler,
    Interface::Producer,
    Interface::Reader,
    Interface::Consumer,
];

/// Returns the package, by name and major version, and the interface the import or export
/// `name` is: `locket:blob@1` and [`Interface::Client`] for `locket:blob/client@1.0.0`.
///
/// Returns `None` for an interface of WASI, and for one that is none of a package's five.
pub(crate) fn line(name: &str) -> Option<(String, Interface)> {
    let (package, rest) = name.split_once('/')?;
    let (interface, version) = rest.split_once('@')?;
    if package.starts_with("wasi:") {
        return None;
    }
    let interface = INTERFACES
        .into_iter()
        .find(|known| known.as_str() == interface)?;
    let major = version
        .split('.')
        .next()
        .filter(|major| !major.is_empty())?;
    Some((format!("{package}@{major}"), interface))
}

/// Returns whether `name` is the WASI interface `interface` at any version: whether
/// `wasi:http/handler@0.3.0` is `wasi:http/handler`.
pub(crate) fn is(name: &str, interface: &str) -> bool {
    name.strip_prefix(interface)
        .is_some_and(|version| version.starts_with('@'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_its_package_by_major_version_and_its_interface() {
        assert_eq!(
            line("locket:blob/client@1.0.0"),
            Some(("locket:blob@1".into(), Interface::Client))
        );
        assert_eq!(
            line("acme:proofs/producer@2.3.4"),
            Some(("acme:proofs@2".into(), Interface::Producer))
        );
        assert_eq!(
            line("locket:log/handler@1.0.0"),
            Some(("locket:log@1".into(), Interface::Handler))
        );
        for other in [
            "wasi:http/handler@0.3.0",
            "wasi:cli/run@0.3.0",
            "locket:plug/types@1.0.0",
            "locket:proc/proc@1.0.0",
            "locket:blob/client",
            "locket:blob/client@",
        ] {
            assert_eq!(line(other), None, "{other}");
        }
    }

    #[test]
    fn a_wasi_interface_is_matched_at_any_version() {
        assert!(is("wasi:http/handler@0.3.0", "wasi:http/handler"));
        assert!(is("wasi:http/handler@0.3.2", "wasi:http/handler"));
        assert!(!is("wasi:http/handlers@0.3.0", "wasi:http/handler"));
        assert!(!is("wasi:http/client@0.3.0", "wasi:http/handler"));
    }
}
