//! What a builder does, as pure functions of the declaration and the builds it reads: the command
//! that realises a derivation, and how it answers for a path its store lacks.

use locket::schema::declaration::{Built, Declaration};
use locket::schema::nix::{Build, Derivation, Due, StorePath, due};

/// The prefix of the links of [`ROOTS`](nix_store::store::ROOTS) that root what a builder made.
pub const BUILT: &str = "built";

/// Returns the arguments of `nix` that realise every output of `derivation`, substituting what it
/// needs from nix's own substituters.
pub fn arguments(derivation: &Derivation) -> Vec<String> {
    let head = ["build", "--no-link"].map(str::to_owned);
    head.into_iter()
        .chain([format!("{}^*", derivation.path)])
        .collect()
}

/// Returns why the builder `host` does not serve `path`, which its store lacks, under
/// `declaration`, `build` being the build of the derivation that makes it: `retry` while that
/// build of the declaration's serial is due or under way, and `reject` where it failed or the
/// builder does not make the path.
pub fn unserved(
    declaration: &Declaration,
    host: &str,
    path: &StorePath,
    build: Option<&Build>,
) -> locket::schema::Error {
    use locket::schema::Error::{Reject, Retry};
    let made = declaration.builds(host).any(|built| built.path == *path);
    if !made {
        return Reject(format!("`{path}` is not held"));
    }
    let attempt = build.map(Build::attempt);
    match (
        due(declaration.serial, attempt),
        attempt.and_then(|attempt| attempt.ended),
    ) {
        (Due::Begin | Due::Resume, _) => Retry(format!("`{path}` is being built")),
        (Due::Done, Some(Err(why))) => Reject(format!("`{path}` failed to build: {why}")),
        (Due::Done, _) => Reject(format!("`{path}` is not held")),
    }
}

/// Returns the derivation that makes `path`, of what the builder `host` makes under
/// `declaration`.
pub fn making<'a>(declaration: &'a Declaration, host: &str, path: &StorePath) -> Option<&'a Built> {
    declaration.builds(host).find(|built| built.path == *path)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use expect_test::expect;
    use locket::schema::Name;
    use locket::schema::declaration::{Host, Platform};
    use locket::schema::nix::BuildStage;

    use super::*;

    const OUT: &str = "/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-nixos-system-york";

    fn built() -> Built {
        Built {
            path: StorePath(OUT.into()),
            derivation: Derivation {
                path: StorePath(format!("{OUT}.drv")),
                platform: Platform::X86_64Linux,
            },
        }
    }

    /// Returns the declaration of serial 2 of `york`, a builder of its own system.
    fn declaration() -> Declaration {
        let host = Host {
            id: iroh_base::SecretKey::from_bytes(&[0; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::X86_64Linux,
            system: Some(built()),
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        };
        Declaration {
            locket: Name::from_static("test"),
            serial: 2,
            hosts: BTreeMap::from([(Name::from_static("york"), host)]),
            logs: Vec::new(),
            objects: Vec::new(),
            builders: vec![Name::from_static("york")],
            edges: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
        }
    }

    fn build(serial: u64, stage: BuildStage) -> Build {
        Build {
            derivation: built().derivation.path,
            serial,
            stage,
        }
    }

    #[test]
    fn a_derivation_is_realised_whole_from_nix_s_own_substituters() {
        expect![[r#"
            [
                "build",
                "--no-link",
                "/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-nixos-system-york.drv^*",
            ]
        "#]]
        .assert_debug_eq(&arguments(&built().derivation));
    }

    // A path the builder lacks is answered `retry` while its build of this serial is due, and
    // `reject` once it failed or where the builder does not make it.
    #[test]
    fn a_path_being_built_is_retried_and_one_that_failed_or_is_not_made_rejected() {
        use locket::schema::Error::{Reject, Retry};
        let declaration = declaration();
        let path = StorePath(OUT.into());
        let answer = |build: Option<Build>| unserved(&declaration, "york", &path, build.as_ref());
        assert!(matches!(answer(None), Retry(_)));
        assert!(matches!(
            answer(Some(build(1, BuildStage::Done(Err("old".into()))))),
            Retry(_)
        ));
        assert!(matches!(
            answer(Some(build(2, BuildStage::Building))),
            Retry(_)
        ));
        assert!(matches!(
            answer(Some(build(2, BuildStage::Done(Err("exit 1".into()))))),
            Reject(_)
        ));
        let other = StorePath("/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a".into());
        assert!(matches!(
            unserved(&declaration, "york", &other, None),
            Reject(_)
        ));
        assert!(matches!(
            unserved(&declaration, "bath", &path, None),
            Reject(_)
        ));
        assert_eq!(making(&declaration, "york", &path), Some(&built()));
    }
}
