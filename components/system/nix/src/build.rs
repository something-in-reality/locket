//! The decisions of a builder, as pure functions of the declaration and the builds it reads: the
//! command that realises a derivation, whether a path missing from its store is built ([`next`]),
//! and how a request for that path is answered ([`answer`]).

use locket::schema::declaration::{Built, Declaration};
use locket::schema::nix::{Build, BuildError, BuildStage, Derivation, StorePath};
use system::{Due, due};

/// The prefix of the links in [`ROOTS`](system::store::ROOTS) that root a builder's outputs.
pub(crate) const BUILT: &str = "built";

/// Returns the `nix` arguments that realise every output of `derivation`, fetching its
/// dependencies from nix's own substituters.
pub(crate) fn arguments(derivation: &Derivation) -> Vec<String> {
    let head = ["build", "--no-link"].map(str::to_owned);
    head.into_iter()
        .chain([format!("{}^*", derivation.path)])
        .collect()
}

/// The action a builder takes for a store path missing from its store, as decided by [`next`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Act<'a> {
    /// Does nothing, because the builder does not build the path.
    Unmade,
    /// Does nothing, because the build for the declaration's serial failed with this error. The
    /// failure remains until a declaration with a newer serial.
    Failed(&'a BuildError),
    /// Starts the build for the declaration's serial: publishes it as `Building`, then realises it.
    Begin,
    /// Resumes the build for the declaration's serial, which has not finished.
    Resume,
}

/// Returns the action a builder takes under `declaration` for a store path missing from its
/// store. `built` describes how the builder builds the path, or is `None` if it does not, and
/// `last` is the newest build of `built`'s derivation. The action follows what [`due`] returns
/// for `last`, except that a build that ended `Ok` is started again, because the store no longer
/// has its output.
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

/// Returns the error for a request for `path`, made under the declaration of `serial`, which is
/// missing from the builder's store and for which the builder takes `act` under `declaration`:
/// `retry` while the path is being built, or while `declaration` is older than the requester's;
/// otherwise `reject`, naming `declaration`'s serial, if its build failed or the builder does not
/// build it.
pub(crate) fn answer(
    declaration: &Declaration,
    serial: u64,
    act: &Act<'_>,
    path: &StorePath,
) -> locket::schema::Error {
    use locket::schema::Error::{Reject, Retry};
    let held = declaration.serial;
    match act {
        _ if held < serial => Retry(format!(
            "declaration {held} is older than the requester's, {serial}"
        )),
        Act::Unmade => Reject(format!("`{path}` is not in declaration {held}")),
        Act::Failed(error) => Reject(format!(
            "failed to build `{path}` for declaration {held}: {error}"
        )),
        Act::Begin | Act::Resume => Retry(format!("`{path}` is still building")),
    }
}

/// Returns how the builder `host` builds `path` under `declaration`, or `None` if it does not.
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
    use locket::schema::kernel::Exit;
    use locket::schema::nix::Exited;
    use locket::schema::test::{CLOUD, GUEST, built, declaration, path};

    use super::*;

    /// Returns a build error.
    fn failure() -> BuildError {
        BuildError::Exited(Exited {
            program: "nix".to_owned(),
            status: Exit::Exited(1),
            output: String::new(),
        })
    }

    /// Returns the build of `made` for `serial` at `stage`.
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
            let act = next(&declaration, built, last.as_ref());
            answer(&declaration, declaration.serial, &act, &made.path)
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
    fn a_store_whose_declaration_is_older_than_the_requesters_answers_retry_where_it_would_refuse()
    {
        let declaration = declaration();
        let unmade = path("unmade");
        let newer = declaration.serial + 1;
        let refused = answer(&declaration, declaration.serial, &Act::Unmade, &unmade);
        assert_matches!(refused, Reject(text) if text.contains("declaration 1"));
        let behind = answer(&declaration, newer, &Act::Unmade, &unmade);
        assert_matches!(behind, Retry(_));
    }

    #[test]
    fn a_build_realises_with_nixs_own_substituters() {
        let derivation = built("site", Platform::Aarch64Linux).derivation;
        let realised = format!("{}^*", derivation.path);
        assert_eq!(arguments(&derivation), ["build", "--no-link", &realised]);
    }
}
