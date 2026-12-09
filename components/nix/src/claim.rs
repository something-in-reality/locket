//! Whether a builder claims a derivation: a pure function of the declaration, the builder's host,
//! and the derivation's run as read.
//!
//! A builder builds the derivations of its host's platform. It claims one whose run holds no
//! event; one whose run a builder on its own host holds, which its instance before a restart
//! left; and one whose run a builder on a host the declaration no longer states holds. A run built
//! or failed is not claimed again.

use locket::schema::declaration::Declaration;
use locket::schema::nix::{Derivation, Run, State};

/// Returns whether the builder on `host` claims `derivation`, whose run reads `run`.
pub fn claims(
    declaration: &Declaration,
    host: &str,
    derivation: &Derivation,
    run: Option<&Run>,
) -> bool {
    let Some(builder) = declaration.hosts.get(host) else {
        return false;
    };
    if builder.platform != derivation.platform {
        return false;
    }
    match run.map(|run| &run.state) {
        None => true,
        Some(State::Building { host: by, .. }) => {
            by == host || !declaration.hosts.contains_key(by.as_str())
        }
        Some(State::Built { .. } | State::Failed { .. }) => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use locket::schema::declaration::{Host, Platform};
    use locket::schema::nix::StorePath;

    use super::*;

    const LINUX: Platform = Platform::X86_64Linux;

    fn host(platform: Platform) -> Host {
        Host {
            id: iroh_base::SecretKey::from_bytes(&[0; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform,
            system: None,
            machine: None,
            network: BTreeMap::new(),
        }
    }

    /// The builders `exeter` and `york` on Linux, and `mac` on Darwin.
    fn declaration() -> Declaration {
        Declaration {
            locket: locket::schema::Name::from_static("test"),
            serial: 1,
            hosts: BTreeMap::from([
                (locket::schema::Name::from_static("exeter"), host(LINUX)),
                (locket::schema::Name::from_static("york"), host(LINUX)),
                (
                    locket::schema::Name::from_static("mac"),
                    host(Platform::Aarch64Darwin),
                ),
            ]),
            stores: vec![locket::schema::Name::from_static("exeter")],
            edges: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
        }
    }

    fn derivation(platform: Platform) -> Derivation {
        Derivation {
            path: StorePath(format!("/nix/store/{}-app.drv", "0".repeat(32))),
            platform,
        }
    }

    fn run(state: State) -> Run {
        Run {
            derivation: derivation(LINUX).path,
            state,
        }
    }

    fn building(host: &str) -> Run {
        run(State::Building {
            host: host.parse().expect("a name"),
            built: 0,
            line: String::new(),
        })
    }

    #[test]
    fn a_builder_claims_an_unclaimed_derivation_of_its_platform_alone() {
        let declaration = declaration();
        assert!(claims(&declaration, "exeter", &derivation(LINUX), None));
        assert!(!claims(&declaration, "mac", &derivation(LINUX), None));
        assert!(claims(
            &declaration,
            "mac",
            &derivation(Platform::Aarch64Darwin),
            None
        ));
        assert!(
            !claims(&declaration, "bath", &derivation(LINUX), None),
            "not declared"
        );
    }

    #[test]
    fn a_builder_takes_over_its_own_claim_and_leaves_another_declared_builder_s() {
        let declaration = declaration();
        let linux = derivation(LINUX);
        assert!(claims(
            &declaration,
            "exeter",
            &linux,
            Some(&building("exeter"))
        ));
        assert!(!claims(
            &declaration,
            "exeter",
            &linux,
            Some(&building("york"))
        ));
    }

    #[test]
    fn a_claim_of_a_builder_no_longer_declared_is_taken_over() {
        let declaration = declaration();
        assert!(claims(
            &declaration,
            "exeter",
            &derivation(LINUX),
            Some(&building("gone"))
        ));
    }

    #[test]
    fn a_built_or_failed_derivation_is_not_claimed() {
        let declaration = declaration();
        let built = run(State::Built {
            outputs: Vec::new(),
            component: None,
        });
        let failed = run(State::Failed {
            host: locket::schema::Name::from_static("exeter"),
            reason: "exit status 1".into(),
        });
        for run in [built, failed] {
            assert!(!claims(
                &declaration,
                "exeter",
                &derivation(LINUX),
                Some(&run)
            ));
        }
    }
}
