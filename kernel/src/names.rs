//! The names of the interfaces of WASI a component imports and exports.

/// Returns whether `name` is the WASI interface `interface` at any version: whether
/// `wasi:http/handler@0.3.0` is `wasi:http/handler`.
pub(crate) fn is(name: &str, interface: &str) -> bool {
    name.strip_prefix(interface)
        .is_some_and(|version| version.starts_with('@'))
}

/// Returns whether `name` is an interface of a package of WASI the kernel serves to every
/// component with no grant, at any version: `wasi:cli`, `wasi:clocks`, `wasi:random`. A
/// component's language runtime imports them beside its world, and they reach nothing outside it.
pub(crate) fn ungranted(name: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| name.starts_with(package))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wasi_interface_is_matched_at_any_version() {
        assert!(is("wasi:http/handler@0.3.0", "wasi:http/handler"));
        assert!(is("wasi:http/handler@0.3.2", "wasi:http/handler"));
        assert!(!is("wasi:http/handlers@0.3.0", "wasi:http/handler"));
        assert!(!is("wasi:http/client@0.3.0", "wasi:http/handler"));
    }

    #[test]
    fn the_packages_served_with_no_grant_are_cli_clocks_and_random() {
        assert!(ungranted("wasi:cli/environment@0.3.2"));
        assert!(ungranted("wasi:clocks/system-clock@0.3.2"));
        assert!(ungranted("wasi:random/random@0.3.2"));
        assert!(!ungranted("wasi:filesystem/preopens@0.3.2"));
        assert!(!ungranted("wasi:sockets/types@0.3.2"));
    }
}
