//! The decisions of a builder, as pure functions of the declaration and the builds it reads: the
//! command that realises a derivation, whether a path missing from its store is built ([`next`]),
//! and how a request for that path is answered ([`answer`]), with each [`Refusal`] typed.

use locket::schema::Transient;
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

/// Why a builder refuses a request for a store path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Refusal {
    /// The builder's declaration is older than the requester's, which may assign it the path.
    #[error("declaration {held} is older than the requester's, {serial}")]
    Behind {
        /// The serial of the builder's declaration.
        held: u64,
        /// The serial of the requester's declaration.
        serial: u64,
    },
    /// The builder is building the path.
    #[error("`{path}` is still building")]
    Building {
        /// The path.
        path: StorePath,
    },
    /// The build of the path for the builder's declaration failed.
    #[error("failed to build `{path}` for declaration {held}")]
    Failed {
        /// The path.
        path: StorePath,
        /// The serial of the builder's declaration.
        held: u64,
        /// Why the build failed.
        #[source]
        error: BuildError,
    },
    /// The builder has received no declaration yet.
    #[error("no declaration")]
    Undeclared,
    /// The host is not a builder in its declaration of serial `held`, which is the requester's
    /// `serial` or newer where the refusal is final.
    #[error("not a builder in declaration {held}")]
    Unbuilding {
        /// The serial of the builder's declaration.
        held: u64,
        /// The serial of the requester's declaration.
        serial: u64,
    },
    /// The store does not hold the path, which it held when its narinfo was served.
    #[error("`{path}` is not in the store")]
    Absent {
        /// The path.
        path: StorePath,
    },
    /// The key that `locket:kernel/identity` derived is not an ed25519 key's 32 bytes.
    #[error("the derived key is not an ed25519 key")]
    Keyless,
    /// The program writing a NAR ended without its result.
    #[error("the NAR ended before its program did")]
    Cut,
}

impl Transient for Refusal {
    /// Returns whether a request refused so may succeed later: unless its build failed, the key
    /// is not one, or the builder's declaration, as new as the requester's, has it build nothing.
    fn is_transient(&self) -> bool {
        match self {
            Refusal::Behind { .. }
            | Refusal::Building { .. }
            | Refusal::Undeclared
            | Refusal::Absent { .. }
            | Refusal::Cut => true,
            Refusal::Unbuilding { held, serial } => held < serial,
            Refusal::Failed { .. } | Refusal::Keyless => false,
        }
    }
}

/// Returns the refusal of a request for `path`, made under the declaration of `serial`, which is
/// missing from the builder's store and for which the builder takes `act` under `declaration`:
/// [`Refusal::Behind`] while `declaration` is older than the requester's, [`Refusal::Building`]
/// while the path is being built, and [`Refusal::Failed`] once its build failed. Returns nothing
/// for a path the builder does not build, which has no narinfo.
pub(crate) fn answer(
    declaration: &Declaration,
    serial: u64,
    act: &Act<'_>,
    path: &StorePath,
) -> Result<(), Refusal> {
    let held = declaration.serial;
    match act {
        _ if held < serial => Err(Refusal::Behind { held, serial }),
        Act::Unmade => Ok(()),
        Act::Failed(error) => Err(Refusal::Failed {
            path: path.clone(),
            held,
            error: (*error).clone(),
        }),
        Act::Begin | Act::Resume => Err(Refusal::Building { path: path.clone() }),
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
    fn a_store_refuses_a_path_while_building_or_once_failed_and_has_no_narinfo_if_unmade() {
        let declaration = declaration();
        let made = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let failed = failure();
        let answer = |built: Option<&Built>, stage: Option<BuildStage>| {
            let last = stage.map(|stage| build(&made, declaration.serial, stage));
            let act = next(&declaration, built, last.as_ref());
            answer(&declaration, declaration.serial, &act, &made.path)
        };
        let building = Err(Refusal::Building {
            path: made.path.clone(),
        });
        assert_eq!(answer(Some(&made), None), building);
        assert_eq!(answer(Some(&made), Some(BuildStage::Building)), building);
        assert_eq!(
            answer(Some(&made), Some(BuildStage::Done(Ok(())))),
            building
        );
        let stands = Some(BuildStage::Done(Err(failed.clone())));
        let refused = Err(Refusal::Failed {
            path: made.path.clone(),
            held: declaration.serial,
            error: failed,
        });
        assert_eq!(answer(Some(&made), stands), refused);
        assert_eq!(answer(None, None), Ok(()));
        let making = |path: &StorePath| making(&declaration, GUEST.as_str(), path);
        assert_eq!(making(&made.path), Some(&made));
        assert_eq!(making(&path("unmade")), None);
    }

    #[test]
    fn a_store_whose_declaration_is_older_than_the_requesters_refuses_for_now() {
        let declaration = declaration();
        let (unmade, held) = (path("unmade"), declaration.serial);
        assert_eq!(answer(&declaration, held, &Act::Unmade, &unmade), Ok(()));
        let behind = answer(&declaration, held + 1, &Act::Unmade, &unmade);
        let refusal = Refusal::Behind {
            held,
            serial: held + 1,
        };
        assert_eq!(behind, Err(refusal.clone()));
        assert!(refusal.is_transient());
    }

    #[test]
    fn a_refusal_is_final_once_the_build_failed_or_a_declaration_as_new_builds_nothing() {
        let path = path("system");
        let failed = Refusal::Failed {
            path: path.clone(),
            held: 2,
            error: failure(),
        };
        let unbuilding = |held, serial| Refusal::Unbuilding { held, serial };
        let building = Refusal::Building { path };
        let transient = [failed, unbuilding(2, 2), unbuilding(1, 2), building]
            .map(|refusal| refusal.is_transient());
        assert_eq!(transient, [false, false, true, true]);
    }

    #[test]
    fn a_build_realises_with_nixs_own_substituters() {
        let derivation = built("site", Platform::Aarch64Linux).derivation;
        let realised = format!("{}^*", derivation.path);
        assert_eq!(arguments(&derivation), ["build", "--no-link", &realised]);
    }
}
