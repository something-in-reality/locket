//! The names of the interfaces of WASI a component imports and exports.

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
    fn a_wasi_interface_is_matched_at_any_version() {
        assert!(is("wasi:http/handler@0.3.0", "wasi:http/handler"));
        assert!(is("wasi:http/handler@0.3.2", "wasi:http/handler"));
        assert!(!is("wasi:http/handlers@0.3.0", "wasi:http/handler"));
        assert!(!is("wasi:http/client@0.3.0", "wasi:http/handler"));
    }
}
