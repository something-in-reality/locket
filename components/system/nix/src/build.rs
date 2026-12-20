//! The decisions of a builder, as pure functions of the declaration and the builds it reads: the
//! command that realises a derivation, whether a path missing from its store is built ([`next`]),
//! how a request for that path is answered ([`answer`]), with each [`Refusal`] typed, and which
//! builders are asked for a path it neither holds nor builds ([`others`]).

use std::collections::BTreeSet;

use locket::schema::declaration::{Built, Declaration};
use locket::schema::{Name, Transient};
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
    Unbuilt,
    /// Does nothing, because the build for the declaration's serial failed with this error. The
    /// failure remains until a declaration with a newer serial.
    Failed(&'a BuildError),
    /// Starts the build for the declaration's serial: publishes it as `Building`, then realises it.
    Begin,
    /// Resumes the build for the declaration's serial, which has not finished.
    Resume,
}

/// Returns the action a builder takes under the declaration of `serial` for a store path missing
/// from its store. `built` describes how the builder builds the path, or is `None` if it does
/// not, and `last` is the newest build of `built`'s derivation. The action follows what [`due`]
/// returns for `last`, whose outcome is present only where it failed: the store lacks the output
/// of a build that ended `Ok`.
pub(crate) fn next<'a>(serial: u64, built: Option<&Built>, last: Option<&'a Build>) -> Act<'a> {
    if built.is_none() {
        return Act::Unbuilt;
    }
    let failed = last.and_then(|build| match &build.stage {
        BuildStage::Done(Err(error)) => Some(error),
        BuildStage::Done(Ok(())) | BuildStage::Building => None,
    });
    match due(serial, last.map(Build::attempt), failed.is_some()) {
        Due::Begin => Act::Begin,
        Due::Resume => Act::Resume,
        Due::Done => failed.map_or(Act::Begin, Act::Failed),
    }
}

/// Why a builder refuses a request for a store path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Refusal {
    /// The builder's declaration is older than the requester's, which may assign it the path.
    #[error("declaration {current} is older than the requester's, {serial}")]
    Behind {
        /// The serial of the builder's declaration.
        current: u64,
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
    #[error("failed to build `{path}` for declaration {current}")]
    Failed {
        /// The path.
        path: StorePath,
        /// The serial of the builder's declaration.
        current: u64,
        /// Why the build failed.
        #[source]
        error: BuildError,
    },
    /// The builder has received no declaration yet.
    #[error("no declaration")]
    Undeclared,
    /// The host is not a builder in its declaration of serial `current`, which is the
    /// requester's `serial` or newer where the refusal is final.
    #[error("not a builder in declaration {current}")]
    Unbuilding {
        /// The serial of the builder's declaration.
        current: u64,
        /// The serial of the requester's declaration.
        serial: u64,
    },
    /// The store lacks the path, which it had when its narinfo was served.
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
            Refusal::Unbuilding { current, serial } => current < serial,
            Refusal::Failed { .. } | Refusal::Keyless => false,
        }
    }
}

/// Returns the refusal of a request for `path`, sent under the declaration of `serial`, which is
/// missing from the builder's store and for which the builder takes `act` under its declaration
/// of serial `current`: [`Refusal::Behind`] while that is older than the requester's,
/// [`Refusal::Building`] while the path is being built, and [`Refusal::Failed`] once its build
/// failed. Returns nothing for a path the builder does not build, which has no narinfo.
pub(crate) fn answer(
    current: u64,
    serial: u64,
    act: &Act<'_>,
    path: &StorePath,
) -> Result<(), Refusal> {
    match act {
        _ if current < serial => Err(Refusal::Behind { current, serial }),
        Act::Unbuilt => Ok(()),
        Act::Failed(error) => Err(Refusal::Failed {
            path: path.clone(),
            current,
            error: (*error).clone(),
        }),
        Act::Begin | Act::Resume => Err(Refusal::Building { path: path.clone() }),
    }
}

/// Returns the builders that the builder `host` asks for a path its store lacks and it does not
/// build: the builder of each platform of `declaration` ([`Declaration::builder`]) other than
/// `host`, by name.
pub(crate) fn others<'a>(declaration: &'a Declaration, host: &Name) -> BTreeSet<&'a Name> {
    let platforms = (declaration.builders.iter()).flat_map(|builder| &builder.platforms);
    let builders = platforms.filter_map(|platform| declaration.builder(*platform));
    let others = builders.map(|builder| &builder.host);
    others.filter(|builder| *builder != host).collect()
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::{Builder, Platform};
    use locket::schema::kernel::Exit;
    use locket::schema::nix::Exited;
    use locket::schema::test::{CLOUD, GUEST, LAPTOP, built, declaration, path};

    use super::*;

    /// Returns a build error.
    fn failure() -> BuildError {
        BuildError::Exited(Exited {
            program: "nix".to_owned(),
            status: Exit::Exited(1),
            output: String::new(),
        })
    }

    /// Returns the build of `built` for `serial` at `stage`.
    fn build(built: &Built, serial: u64, stage: BuildStage) -> Build {
        Build {
            derivation: built.derivation.path.clone(),
            serial,
            stage,
        }
    }

    #[test]
    fn a_lacking_path_is_built_once_per_serial_and_again_where_its_build_succeeded() {
        let declaration = Declaration {
            serial: 2,
            ..declaration()
        };
        let built = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let failed = failure();
        let builds = [
            None,
            Some(build(&built, 1, BuildStage::Done(Err(failed.clone())))),
            Some(build(&built, 2, BuildStage::Building)),
            Some(build(&built, 2, BuildStage::Done(Ok(())))),
            Some(build(&built, 2, BuildStage::Done(Err(failed.clone())))),
        ];
        let acts: Vec<Act<'_>> = (builds.iter())
            .map(|last| next(declaration.serial, Some(&built), last.as_ref()))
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
    fn a_store_refuses_a_path_while_building_or_once_failed_and_has_no_narinfo_if_unbuilt() {
        let declaration = declaration();
        let built = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let failed = failure();
        let answer = |assigned: Option<&Built>, stage: Option<BuildStage>| {
            let last = stage.map(|stage| build(&built, declaration.serial, stage));
            let act = next(declaration.serial, assigned, last.as_ref());
            answer(declaration.serial, declaration.serial, &act, &built.path)
        };
        let building = Err(Refusal::Building {
            path: built.path.clone(),
        });
        assert_eq!(answer(Some(&built), None), building);
        assert_eq!(answer(Some(&built), Some(BuildStage::Building)), building);
        assert_eq!(
            answer(Some(&built), Some(BuildStage::Done(Ok(())))),
            building
        );
        let ended = Some(BuildStage::Done(Err(failed.clone())));
        let refused = Err(Refusal::Failed {
            path: built.path.clone(),
            current: declaration.serial,
            error: failed,
        });
        assert_eq!(answer(Some(&built), ended), refused);
        assert_eq!(answer(None, None), Ok(()));
    }

    #[test]
    fn a_store_whose_declaration_is_older_than_the_requesters_refuses_for_now() {
        let declaration = declaration();
        let (unbuilt, current) = (path("unbuilt"), declaration.serial);
        assert_eq!(answer(current, current, &Act::Unbuilt, &unbuilt), Ok(()));
        let behind = answer(current, current + 1, &Act::Unbuilt, &unbuilt);
        let refusal = Refusal::Behind {
            current,
            serial: current + 1,
        };
        assert_eq!(behind, Err(refusal.clone()));
        assert!(refusal.is_transient());
    }

    #[test]
    fn a_refusal_is_final_once_the_build_failed_or_a_declaration_as_new_builds_nothing() {
        let path = path("system");
        let failed = Refusal::Failed {
            path: path.clone(),
            current: 2,
            error: failure(),
        };
        let unbuilding = |current, serial| Refusal::Unbuilding { current, serial };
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

    #[test]
    fn a_builder_asks_the_first_builder_of_each_platform_but_itself() {
        let mut declaration = declaration();
        let linux = BTreeSet::from([Platform::Aarch64Linux]);
        let key = declaration.builders[0].key.clone();
        let first = Builder {
            host: CLOUD,
            platforms: linux,
            key,
        };
        declaration.builders.insert(0, first);
        let asked = [CLOUD, GUEST, LAPTOP].map(|host| {
            let others = others(&declaration, &host).into_iter();
            others.cloned().collect::<Vec<_>>()
        });
        let expected = [vec![LAPTOP], vec![CLOUD, LAPTOP], vec![CLOUD]];
        assert_eq!(asked, expected);
    }
}
