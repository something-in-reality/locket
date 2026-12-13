//! What a builder does, as pure functions of the declaration and the builds it reads: the command
//! that realises a derivation, whether a path its store lacks is built ([`next`]), and how a
//! request for that path is answered ([`answer`]).

use locket::schema::declaration::{Built, Declaration};
use locket::schema::nix::{Build, BuildError, BuildStage, Derivation, Due, StorePath, due};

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

/// What a builder does of a store path its store lacks, as [`next`] decides it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Act<'a> {
    /// Nothing: the builder does not make it.
    Unmade,
    /// Nothing: its build of the declaration's serial failed so, which stands until a declaration
    /// of a newer serial.
    Failed(&'a BuildError),
    /// Begins its build of the declaration's serial: publishes it `Building`, then realises it.
    Begin,
    /// Resumes its build of the declaration's serial, which has not ended.
    Resume,
}

/// Returns what a builder does under `declaration` of a store path its store lacks, `built` being
/// how it makes the path, `None` where it does not, and `last` the newest build of `built`'s
/// derivation: as [`due`] states of `last`, where a build that ended `Ok` is begun again, as the
/// store lacks what it made.
pub(crate) fn next<'a>(
    declaration: &Declaration,
    built: Option<&Built>,
    last: Option<&'a Build>,
) -> Act<'a> {
    if built.is_none() {
        return Act::Unmade;
    }
    let stage = last.map(|build| &build.stage);
    match (due(declaration.serial, last.map(Build::attempt)), stage) {
        (Due::Done, Some(BuildStage::Done(Err(error)))) => Act::Failed(error),
        (Due::Resume, _) => Act::Resume,
        (Due::Begin | Due::Done, _) => Act::Begin,
    }
}

/// Returns why the builder does not serve `path`, which its store lacks and of which it does
/// `act`: `retry` while it is being built, and `reject` where its build failed or the builder
/// does not make it.
pub(crate) fn answer(act: &Act<'_>, path: &StorePath) -> locket::schema::Error {
    use locket::schema::Error::{Reject, Retry};
    match act {
        Act::Unmade => Reject(format!("`{path}` is not in the declaration")),
        Act::Failed(error) => Reject(format!("failed to build `{path}`: {error}")),
        Act::Begin | Act::Resume => Retry(format!("`{path}` is still building")),
    }
}

/// Returns how the builder `host` makes `path` under `declaration`; `None` where it does not.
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
    use locket::schema::declaration::Platform;
    use locket::schema::nix::Exited;
    use locket::schema::test::{CLOUD, GUEST, built, declaration, path};

    use super::*;

    /// Returns why a build fails.
    fn failure() -> BuildError {
        BuildError::Exited(Exited {
            program: "nix".to_owned(),
            status: 1,
            output: String::new(),
        })
    }

    /// Returns the build of `made` of `serial` at `stage`.
    fn build(made: &Built, serial: u64, stage: BuildStage) -> Build {
        Build {
            derivation: made.derivation.path.clone(),
            serial,
            stage,
        }
    }

    #[test]
    fn a_lacking_path_is_built_once_per_serial_and_again_where_its_build_held() {
        let declaration = Declaration {
            serial: 2,
            ..declaration()
        };
        let made = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let failed = failure();
        let builds = [
            None,
            Some(build(&made, 1, BuildStage::Done(Err(failed.clone())))),
            Some(build(&made, 2, BuildStage::Building)),
            Some(build(&made, 2, BuildStage::Done(Ok(())))),
            Some(build(&made, 2, BuildStage::Done(Err(failed.clone())))),
        ];
        let acts: Vec<Act<'_>> = (builds.iter())
            .map(|last| next(&declaration, Some(&made), last.as_ref()))
            .collect();
        let expected = [
            Act::Begin,
            Act::Begin,
            Act::Resume,
            Act::Begin,
            Act::Failed(&failed),
        ];
        assert_eq!(acts, expected);
    }

    #[test]
    fn a_store_answers_retry_while_building_and_reject_once_failed_or_unmade() {
        let declaration = declaration();
        let made = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let failed = failure();
        let answer = |built: Option<&Built>, stage: Option<BuildStage>| {
            let last = stage.map(|stage| build(&made, declaration.serial, stage));
            answer(&next(&declaration, built, last.as_ref()), &made.path)
        };
        assert_matches!(answer(Some(&made), None), Retry(_));
        assert_matches!(answer(Some(&made), Some(BuildStage::Building)), Retry(_));
        let held = Some(BuildStage::Done(Ok(())));
        assert_matches!(answer(Some(&made), held), Retry(_));
        let stands = Some(BuildStage::Done(Err(failed)));
        assert_matches!(answer(Some(&made), stands), Reject(_));
        assert_matches!(answer(None, None), Reject(_));
        let making = |path: &StorePath| making(&declaration, GUEST.as_str(), path);
        assert_eq!(making(&made.path), Some(&made));
        assert_eq!(making(&path("unmade")), None);
    }

    #[test]
    fn a_build_realises_with_nixs_own_substituters() {
        let derivation = built("site", Platform::Aarch64Linux).derivation;
        let realised = format!("{}^*", derivation.path);
        assert_eq!(arguments(&derivation), ["build", "--no-link", &realised]);
    }
}
