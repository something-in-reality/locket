//! What a builder does, as pure functions of the declaration and the builds it reads: the command
//! that realises a derivation, and how it answers for a path its store lacks.

use locket::schema::declaration::{Built, Declaration};
use locket::schema::nix::{Build, BuildStage, Derivation, Due, StorePath, due};

/// The prefix of the links of [`ROOTS`](nix_store::store::ROOTS) that root what a builder made.
pub(crate) const BUILT: &str = "built";

/// Returns the arguments of `nix` that realise every output of `derivation`, substituting what it
/// needs from nix's own substituters.
pub(crate) fn arguments(derivation: &Derivation) -> Vec<String> {
    let head = ["build", "--no-link"].map(str::to_owned);
    head.into_iter()
        .chain([format!("{}^*", derivation.path)])
        .collect()
}

/// Returns why the builder `host` does not serve `path`, which its store lacks, under
/// `declaration`, `build` being the build of the derivation that makes it: `retry` while that
/// build of the declaration's serial is due or under way, or ended `Ok`, as the builder makes
/// again what its store lost; and `reject` where it failed or the builder does not make the path.
pub(crate) fn unserved(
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
    let failed = build.and_then(|build| match &build.stage {
        BuildStage::Done(Err(error)) => Some(error),
        BuildStage::Done(Ok(())) | BuildStage::Building => None,
    });
    match (due(declaration.serial, attempt), failed) {
        (Due::Begin | Due::Resume, _) => Retry(format!("`{path}` is being built")),
        (Due::Done, Some(error)) => Reject(format!("`{path}` failed to build: {error}")),
        (Due::Done, None) => Retry(format!("`{path}` is being built again")),
    }
}

/// Returns the derivation that makes `path`, of what the builder `host` makes under
/// `declaration`.
pub(crate) fn making<'a>(
    declaration: &'a Declaration,
    host: &str,
    path: &StorePath,
) -> Option<&'a Built> {
    declaration.builds(host).find(|built| built.path == *path)
}

#[cfg(test)]
mod tests {
    use locket::schema::nix::BuildError;
    use schema_test::test::{GUEST, LAPTOP, declaration};

    use super::*;

    fn build(derivation: &StorePath, serial: u64, stage: BuildStage) -> Build {
        Build {
            derivation: derivation.clone(),
            serial,
            stage,
        }
    }

    #[test]
    fn a_derivation_is_realised_whole_from_nix_s_own_substituters() {
        let built = declaration().hosts[&GUEST]
            .system
            .clone()
            .expect("a system");
        let realised = format!("{}^*", built.derivation.path);
        assert_eq!(
            arguments(&built.derivation),
            ["build", "--no-link", realised.as_str()]
        );
    }

    // A path the builder lacks is answered `retry` while its build of this serial is due or ended
    // `Ok`, as the builder makes again what its store lost, and `reject` once it failed or where
    // the builder does not make it.
    #[test]
    fn a_path_being_built_is_retried_and_one_that_failed_or_is_not_made_rejected() {
        use locket::schema::Error::{Reject, Retry};
        let declaration = Declaration {
            serial: 2,
            ..declaration()
        };
        let built = declaration.hosts[&GUEST].system.clone().expect("a system");
        let (path, derivation) = (built.path.clone(), built.derivation.path.clone());
        let answer =
            |build: Option<Build>| unserved(&declaration, GUEST.as_str(), &path, build.as_ref());
        assert!(matches!(answer(None), Retry(_)));
        let unreadable = || BuildError::Unreadable {
            what: "store path".into(),
            printed: String::new(),
        };
        let older = build(&derivation, 1, BuildStage::Done(Err(unreadable())));
        assert!(matches!(answer(Some(older)), Retry(_)));
        let building = build(&derivation, 2, BuildStage::Building);
        assert!(matches!(answer(Some(building)), Retry(_)));
        let failed = build(&derivation, 2, BuildStage::Done(Err(unreadable())));
        assert!(matches!(answer(Some(failed)), Reject(_)));
        let lost = build(&derivation, 2, BuildStage::Done(Ok(())));
        assert!(matches!(answer(Some(lost)), Retry(_)));
        let other = declaration.hosts[&LAPTOP]
            .system
            .clone()
            .expect("a system")
            .path;
        let unmade = unserved(&declaration, GUEST.as_str(), &other, None);
        assert!(matches!(unmade, Reject(_)));
        assert!(matches!(
            unserved(&declaration, "absent", &path, None),
            Reject(_)
        ));
        assert_eq!(making(&declaration, GUEST.as_str(), &path), Some(&built));
    }
}
