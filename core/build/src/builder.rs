//! Which builder builds a host's system, the platforms a builder emulates for it, and the image a
//! new machine for a host boots.

use std::collections::BTreeSet;

use declaration::{Class, Host, Locket};
use nix::Platform;

/// Returns the builder that builds `host`'s system among `declaration`'s builders: for a NixOS
/// host, the first builder whose own platform is the host's, else the first builder, which builds
/// it under emulation. `None` for a darwin host, which builds its own system, and when the locket
/// has no builder.
#[must_use]
pub fn builder<'a>(declaration: &'a Locket, host: &Host) -> Option<&'a Host> {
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
pub(crate) fn emulated_systems(declaration: &Locket, builder: &Host) -> BTreeSet<Platform> {
    declaration
        .hosts()
        .filter(|host| host.class() == Class::Nixos && host.platform() != builder.platform())
        .filter(|host| {
            self::builder(declaration, host).is_some_and(|built| built.name() == builder.name())
        })
        .map(Host::platform)
        .collect()
}

/// Returns whether a new machine for `host` boots its own image, which carries its whole system,
/// rather than the base image of its platform: whether the locket cannot deliver its system
/// once it boots. The base image delivers a host's system when the log answers it, as one held by
/// another host does, and a builder other than the host builds the system. So a host boots its
/// own image when it holds the log, and when no builder but itself builds its system; that is the
/// bootstrap, and every other host boots the base image and converges from it.
#[must_use]
pub fn boots_own_image(declaration: &Locket, host: &Host) -> bool {
    let log = declaration.topology().roles().log() == host.name();
    log || builder(declaration, host).is_none_or(|builder| builder.name() == host.name())
}

#[cfg(test)]
mod tests {
    use identity::Name;
    use std::fs;

    use super::*;
    use crate::flake::tests::{fixture_declaration, known_root};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// Opens the declaration of `locket`, the text of a locket's file that imports nothing, beside
    /// the Google Cloud project `acme-infra`.
    fn declared(locket: &str) -> Locket {
        let declaration = tempfile::tempdir().expect("a directory");
        let dir = declaration.path().join("chain");
        fs::create_dir_all(&dir).expect("the clusters' directory");
        let projects = declaration.path().join("accounts/google-cloud");
        fs::create_dir_all(&projects).expect("the provider's directory");
        fs::write(projects.join("acme-infra.toml"), "number = 123456789012\n")
            .expect("the project's file");
        let file = dir.join("dev.toml");
        fs::write(&file, locket).expect("the locket's file");
        Locket::open(&file, &known_root()).expect("the declaration")
    }

    // A declaration with `roles` and three NixOS hosts, `a` on aarch64, `b` and `c` on x86_64,
    // and a darwin host `laptop` on aarch64.
    fn with(roles: &str) -> Locket {
        declared(&format!(
            r#"
            [locket]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            nix-darwin = "github:nix-darwin/nix-darwin"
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
        let declaration = with("store = [\"a\"]\nbuilder = [\"b\", \"c\", \"a\"]");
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

        let declaration = with("store = [\"a\"]\nbuilder = [\"b\", \"c\"]");
        let host = |text: &str| declaration.host(&name(text)).expect("the host");
        assert_eq!(
            emulated_systems(&declaration, host("b")),
            BTreeSet::from([Platform::Aarch64Linux])
        );
        assert!(emulated_systems(&declaration, host("c")).is_empty());

        let declaration = with("store = [\"a\"]");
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

    /// Returns whether `host` boots its own image in a declaration of `roles` and the hosts of
    /// [`with`], with `c` a Compute Engine instance.
    fn own_image(host: &str, roles: &str) -> bool {
        let declaration = declared(&format!(
            r#"
            [locket]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            nix-darwin = "github:nix-darwin/nix-darwin"
            [roles]
            {roles}
            [hosts.a]
            system = "aarch64-linux"
            [hosts.b]
            system = "x86_64-linux"
            [hosts.c]
            system = {{ project = "acme-infra", zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "64GiB" }}
            "#
        ));
        boots_own_image(
            &declaration,
            declaration.host(&name(host)).expect("the host"),
        )
    }

    // The log's host boots its own image: no log answers it until it serves one.
    #[test]
    fn the_logs_host_boots_its_own_image() {
        assert!(own_image("c", "store = [\"c\"]\nbuilder = [\"a\"]"));
        assert!(own_image("a", "store = [\"a\"]\nbuilder = [\"b\"]"));
    }

    // A host no builder builds, or that builds its own system, boots its own image: nothing else
    // builds its system.
    #[test]
    fn a_host_without_another_builder_boots_its_own_image() {
        assert!(own_image("b", "store = [\"a\"]"));
        assert!(own_image("b", "store = [\"a\"]\nbuilder = [\"b\", \"a\"]"));
        assert!(own_image("c", "store = [\"a\"]\nbuilder = [\"c\", \"a\"]"));
    }

    // A host another builder builds, of its platform or under emulation, boots the base image,
    // whatever it holds beside the log and wherever it runs: a cloud host, an object host and a
    // builder another builder builds alike.
    #[test]
    fn a_host_another_builder_builds_boots_the_base_image() {
        assert!(!own_image("c", "store = [\"b\"]\nbuilder = [\"a\"]"));
        assert!(!own_image("c", "store = [\"b\"]\nbuilder = [\"b\"]"));
        assert!(!own_image(
            "c",
            "store = [\"b\", \"c\"]\nbuilder = [\"a\", \"c\"]"
        ));
        assert!(!own_image("b", "store = [\"a\"]\nbuilder = [\"a\"]"));
    }

    // In declaration's fixture the log's host and a builder of its own platform boot their own
    // images, and a host the log's host builds boots the base image.
    #[test]
    fn fixture_hosts_boot_as_the_rule_says() {
        let declaration = fixture_declaration();
        for (host, own) in [("dev-3", true), ("local-server", true), ("dev-5", false)] {
            let declared = declaration.host(&name(host)).expect("the host");
            assert_eq!(boots_own_image(&declaration, declared), own, "{host}");
        }
    }
}
