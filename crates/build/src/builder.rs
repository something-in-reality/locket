//! Which builder builds a host's system, the platforms a builder emulates for it, and the image a
//! new machine for a host boots.

use std::collections::BTreeSet;

use declaration::{Class, Declaration, Host, Machine};
use nix::Platform;
use protocol::Role;

/// Returns the builder that builds `host`'s system among `declaration`'s builders: for a NixOS
/// host, the first builder whose own platform is the host's, else the first builder, which builds
/// it under emulation. `None` for a darwin host, which builds its own system, and when the cluster
/// has no builder.
#[must_use]
pub fn builder<'a>(declaration: &'a Declaration, host: &Host) -> Option<&'a Host> {
    if host.class() == Class::Darwin {
        return None;
    }
    let mut builders = declaration
        .topology()
        .roles()
        .builder()
        .iter()
        .filter_map(|name| declaration.host(name).ok());
    builders
        .clone()
        .find(|builder| builder.platform() == host.platform())
        .or_else(|| builders.next())
}

/// Returns the platforms `builder` builds for under emulation: those of the NixOS hosts it builds
/// other than its own, NixOS's `boot.binfmt.emulatedSystems`.
pub(crate) fn emulated_systems(declaration: &Declaration, builder: &Host) -> BTreeSet<Platform> {
    declaration
        .hosts()
        .filter(|host| host.class() == Class::Nixos && host.platform() != builder.platform())
        .filter(|host| {
            self::builder(declaration, host).is_some_and(|built| built.name() == builder.name())
        })
        .map(Host::platform)
        .collect()
}

/// Returns whether a new machine for `host` boots its own image, which carries its closure:
/// whether no running host could build or serve its first closure, or the machine is a Compute
/// Engine instance, whose first boot then carries what Compute needs of its system. That is so
/// when it holds the log, is an object host, or builds its own system, when no builder can build
/// it, and when it is a cloud host.
#[must_use]
pub fn boots_own_image(declaration: &Declaration, host: &Host) -> bool {
    let mut held = declaration.topology().roles().held(host.name());
    matches!(host.machine(), Machine::Cloud(_))
        || held.any(|role| matches!(role, Role::Log | Role::Object))
        || builder(declaration, host).is_none_or(|builder| builder.name() == host.name())
}

#[cfg(test)]
mod tests {
    use identity::Name;
    use std::fs;

    use super::*;
    use crate::flake::tests::{copy, fixture, fixture_declaration, known_root};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// Opens the declaration of `cluster`, the text of a cluster's file that imports nothing.
    fn declared(cluster: &str) -> Declaration {
        let declaration = tempfile::tempdir().expect("a directory");
        let dir = declaration.path().join("clusters");
        fs::create_dir_all(&dir).expect("the clusters' directory");
        let file = dir.join("dev.toml");
        fs::write(&file, cluster).expect("the cluster's file");
        Declaration::open(&file, &known_root()).expect("the declaration")
    }

    // A declaration with `roles` and three NixOS hosts, `a` on aarch64, `b` and `c` on x86_64,
    // and a darwin host `laptop` on aarch64.
    fn with(roles: &str) -> Declaration {
        declared(&format!(
            r#"
            [cluster]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            nix-darwin = "github:nix-darwin/nix-darwin"
            belmont = "github:something-in-reality/belmont"
            [roles]
            {roles}
            [hosts.a]
            system = "aarch64-linux"
            [hosts.b]
            system = "x86_64-linux"
            [hosts.c]
            system = "x86_64-linux"
            [hosts.laptop]
            system = "aarch64-darwin"
            "#
        ))
    }

    // A NixOS host is built by the first builder of its own platform, else by the first builder,
    // which then builds its platform under emulation; a darwin host is built by no builder, and
    // its platform is emulated by none.
    #[test]
    fn builder_is_the_first_of_the_hosts_platform() {
        let declaration = with("log = \"a\"\nbuilder = [\"b\", \"c\", \"a\"]");
        let host = |text: &str| declaration.host(&name(text)).expect("the host");
        let assigned = |text: &str| builder(&declaration, host(text)).map(Host::name);
        assert_eq!(assigned("a"), Some(&name("a")));
        assert_eq!(assigned("c"), Some(&name("b")));
        assert_eq!(assigned("laptop"), None);
        for text in ["a", "b", "c"] {
            assert!(
                emulated_systems(&declaration, host(text)).is_empty(),
                "{text}"
            );
        }

        let declaration = with("log = \"a\"\nbuilder = [\"b\", \"c\"]");
        let host = |text: &str| declaration.host(&name(text)).expect("the host");
        assert_eq!(
            emulated_systems(&declaration, host("b")),
            BTreeSet::from([Platform::Aarch64Linux])
        );
        assert!(emulated_systems(&declaration, host("c")).is_empty());

        let declaration = with("log = \"a\"");
        let host = |text: &str| declaration.host(&name(text)).expect("the host");
        assert_eq!(builder(&declaration, host("b")), None);
    }

    // Each fixture host's builder: a builder builds its own system, and a plain host is built by
    // the first builder of its platform.
    #[test]
    fn fixture_hosts_are_built_by_the_builders_of_their_platform() {
        let declaration = fixture_declaration();
        let host = |text: &str| declaration.host(&name(text)).expect("the host");
        for text in ["local-server", "dev-3"] {
            assert_eq!(builder(&declaration, host(text)), Some(host(text)));
            assert!(emulated_systems(&declaration, host(text)).is_empty());
        }
        assert_eq!(builder(&declaration, host("dev-5")), Some(host("dev-3")));
    }

    /// Returns whether `host` boots its own image in a copy of declaration's fixture whose
    /// cluster's file has `from` replaced by `to`.
    fn own_image(host: &str, from: &str, to: &str) -> bool {
        let declaration = tempfile::tempdir().expect("a directory");
        copy(&fixture(), declaration.path());
        let file = declaration.path().join("clusters/dev.toml");
        let manifest = fs::read_to_string(&file).expect("the cluster's file");
        assert!(
            manifest.contains(from),
            "the cluster's file states `{from}`"
        );
        fs::write(&file, manifest.replacen(from, to, 1)).expect("the cluster's file");
        let declaration = Declaration::open(&file, &known_root()).expect("the edited fixture");
        boots_own_image(
            &declaration,
            declaration.host(&name(host)).expect("the host"),
        )
    }

    const OBJECT: &str = r#"object  = ["dev-3", "local-server"]"#;
    const BUILDER: &str = r#"builder = ["dev-3", "local-server"]"#;

    // The log's host, an object host and a builder of its own system boot their own images; a host
    // built by another builder boots the base image.
    #[test]
    fn new_machine_boots_its_own_image_when_no_host_could_build_or_serve_it() {
        for (host, own) in [("local-server", true), ("dev-3", true), ("dev-5", false)] {
            assert_eq!(own_image(host, OBJECT, OBJECT), own, "{host}");
        }
    }

    // Each condition alone gives the plain host its own image.
    #[test]
    fn each_condition_alone_boots_the_host_its_own_image() {
        let log = (r#"log     = "dev-3""#, r#"log     = "dev-5""#);
        let object = (OBJECT, r#"object  = ["dev-3", "local-server", "dev-5"]"#);
        let builder = (BUILDER, r#"builder = ["dev-5", "dev-3", "local-server"]"#);
        let cloud = (
            "[hosts.dev-5]\nsystem        = \"aarch64-linux\"\n",
            "[hosts.dev-5]\nsystem        = { project = \"acme-infra\", zone = \"us-central1-a\", \
             machine-type = \"c4a-standard-4\", disk = \"64GiB\" }\n",
        );
        for (from, to) in [log, object, builder, cloud] {
            assert!(own_image("dev-5", from, to), "{to}");
        }
    }
}
