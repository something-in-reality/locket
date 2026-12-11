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
    use std::assert_matches;

    use locket::schema::Error::{Reject, Retry};
    use locket::schema::nix::{BuildError, Exited};
    use locket::schema::declaration::Platform;
    use locket::schema::test::{CLOUD, GUEST, built, declaration, path};

    use super::*;

    #[test]
    fn a_store_answers_retry_while_building_and_reject_once_failed() {
        let declaration = declaration();
        let made = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let build = |stage| Build {
            derivation: made.derivation.path.clone(),
            serial: declaration.serial,
            stage,
        };
        let failed = BuildError::Exited(Exited {
            program: "nix".to_owned(),
            status: 1,
            output: String::new(),
        });
        let answer = |path: &StorePath, stage: Option<BuildStage>| {
            unserved(
                &declaration,
                GUEST.as_str(),
                path,
                stage.map(build).as_ref(),
            )
        };
        assert_matches!(answer(&made.path, None), Retry(_));
        assert_matches!(answer(&made.path, Some(BuildStage::Building)), Retry(_));
        assert_matches!(answer(&made.path, Some(BuildStage::Done(Ok(())))), Retry(_));
        assert_matches!(
            answer(&made.path, Some(BuildStage::Done(Err(failed)))),
            Reject(_)
        );
        assert_matches!(answer(&path("unmade"), None), Reject(_));
    }

    #[test]
    fn a_build_realises_with_nixs_own_substituters() {
        let derivation = built("site", Platform::Aarch64Linux).derivation;
        let realised = format!("{}^*", derivation.path);
        assert_eq!(arguments(&derivation), ["build", "--no-link", &realised]);
    }
}
