//! The contract between a builder and the belmont a declaration pins: [`Evaluator`], that
//! belmont's `belmont-nixos` built, and [`Evaluation`], one line of what its `evaluate` writes.
//!
//! The builder runs
//!
//! ```text
//! belmont-nixos evaluate <declaration> <cluster> <builder>
//! ```
//!
//! where `<declaration>` is the store path of the declaration's directory, `<cluster>` the
//! cluster's name and `<builder>` the builder's host id. The program writes one line to standard
//! output per host that builder builds for, and exits zero:
//!
//! ```text
//! <host id> <derivation path> <output path>
//! ```
//!
//! three fields separated by one space, each line ended by `\n`: the host's id in hex, the store
//! path of its system's `.drv` file, and the store path of that system's toplevel. The arguments
//! and the line are read and written by different belmont versions, so their shape is fixed.

use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::str::FromStr;

use identity::{Host, Id, Name};
use nix::{Derivation, Expression, FlakeRef, Output, Platform, StorePath, System, Tree};
use tokio::process::Command;

use crate::error::{Error, Result};

/// The expression that names a pinned belmont's packages for a platform.
const PACKAGES: &str = "{ belmont, system }: (builtins.getFlake belmont).packages.${system}";

/// The package of the evaluator, and its program.
const PROGRAM: &str = "belmont-nixos";

/// What a line of the contract holds.
const LINE: &str = "a host id, a derivation path and an output path, separated by one space";

/// One host's system as the pinned belmont evaluated it: the host's id and its system's
/// derivation. `Display` writes the line and `FromStr` reads it.
///
/// # Examples
///
/// ```
/// use build::Evaluation;
///
/// let line = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb \
///             /nix/store/0lr3b4cs3qb5mq3xd3gk7mhvffkf8p7a-nixos-system-dev-3-26.11.drv \
///             /nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11";
/// let evaluation: Evaluation = line.parse()?;
/// assert_eq!(evaluation.to_string(), line);
/// assert!("fade3997 /nix/store".parse::<Evaluation>().is_err());
/// # Ok::<(), build::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Evaluation {
    /// The host the system is for.
    pub host: Id<Host>,
    /// The system's derivation.
    pub derivation: Derivation<System>,
}

impl fmt::Display for Evaluation {
    /// Writes the line: the host's id, the derivation's path and its output's path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {}",
            self.host,
            self.derivation.drv_path(),
            self.derivation.out_path()
        )
    }
}

impl FromStr for Evaluation {
    type Err = Error;

    /// Parses a line, without its `\n`.
    ///
    /// # Errors
    ///
    /// [`Error::Evaluation`] when the line holds other than three fields separated by one space,
    /// or a field breaks the grammar of its value.
    fn from_str(line: &str) -> Result<Self> {
        let refused = || Error::Evaluation {
            expected: LINE,
            found: line.to_owned(),
        };
        let [host, drv_path, out_path] = line
            .split(' ')
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| refused())?;
        let store_path = |text: &str| text.parse::<StorePath>().map_err(|_| refused());
        Ok(Evaluation {
            host: host.parse().map_err(|_| refused())?,
            derivation: Derivation::new(store_path(drv_path)?, store_path(out_path)?),
        })
    }
}

/// A pinned belmont's `belmont-nixos`, built: the program that evaluates every declaration that
/// pins its belmont.
///
/// [`Evaluator::derivation`] evaluates the package of a pin, and
/// [`Derivation::build`](nix::Derivation::build) builds it, so a builder runs the evaluator its
/// declaration pins and its own code parses no declaration.
///
/// # Examples
///
/// A builder's evaluation of the newest declaration:
///
/// ```no_run
/// use std::path::Path;
///
/// use build::Evaluator;
/// use identity::{Host, Id, Name};
/// use nix::{Daemon, FlakeRef, Platform, Tree};
///
/// # async fn pass(
/// #     belmont: &FlakeRef,
/// #     declaration: &Tree,
/// #     cluster: &Name,
/// #     builder: Id<Host>,
/// #     daemon: &mut Daemon,
/// # ) -> build::Result<()> {
/// let evaluator = Evaluator::derivation(belmont, Platform::X86_64Linux)
///     .await?
///     .build(daemon, Path::new("/var/lib/belmont/evaluator"))
///     .await?;
/// for evaluation in evaluator.evaluate(declaration, cluster, builder).await? {
///     println!("{evaluation}");
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Evaluator {
    store_path: StorePath,
}

impl Evaluator {
    /// Evaluates the `belmont-nixos` package for `platform` of the belmont `belmont` names, a
    /// locked reference.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the evaluation fails.
    pub async fn derivation(belmont: &FlakeRef, platform: Platform) -> Result<Derivation<Self>> {
        Ok(Expression::new(PACKAGES)
            .argstr("belmont", belmont)
            .argstr("system", platform)
            .evaluate(PROGRAM)
            .await?)
    }

    /// Runs the evaluator over the declaration `infra` holds for the cluster `cluster`, and
    /// returns its system of each host `builder` builds for.
    ///
    /// The evaluator's standard error is this process's.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the evaluator fails to run, [`Error::Evaluator`] when it exits
    /// unsuccessfully, and [`Error::Evaluation`] when a line it writes breaks the contract.
    pub async fn evaluate(
        &self,
        infra: &Tree,
        cluster: &Name,
        builder: Id<Host>,
    ) -> Result<Vec<Evaluation>> {
        let mut command = Command::new(PathBuf::from(&self.store_path).join("bin").join(PROGRAM));
        command
            .arg("evaluate")
            .arg(PathBuf::from(infra.store_path()))
            .arg(cluster.as_str())
            .arg(builder.to_string())
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let output = command.output().await?;
        if !output.status.success() {
            return Err(Error::Evaluator {
                command: format!("{:?}", command.as_std()),
                status: output.status,
            });
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::parse)
            .collect()
    }
}

impl Output for Evaluator {
    type Error = Error;

    /// Returns the evaluator nix built at `out_path`.
    fn from_out_path(out_path: StorePath) -> Result<Self> {
        Ok(Evaluator {
            store_path: out_path,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// A store path of `name`, under a digest of nix's base32 alphabet.
    fn store_path() -> impl Strategy<Value = StorePath> {
        ("[0-9a-df-np-sv-z]{32}", "[a-z][a-z0-9.-]{0,20}").prop_map(|(digest, name)| {
            format!("/nix/store/{digest}-{name}")
                .parse()
                .expect("a store path")
        })
    }

    fn evaluation() -> impl Strategy<Value = Evaluation> {
        (any::<[u8; 32]>(), store_path(), store_path()).prop_map(|(seed, drv_path, out_path)| {
            Evaluation {
                host: identity::SecretKey::from_bytes(&seed)
                    .public()
                    .to_string()
                    .parse()
                    .expect("an id"),
                derivation: Derivation::new(drv_path, out_path),
            }
        })
    }

    proptest! {
        #[test]
        fn evaluation_round_trips_through_its_line(evaluation in evaluation()) {
            let line = evaluation.to_string();
            prop_assert_eq!(line.split(' ').count(), 3);
            prop_assert_eq!(line.parse::<Evaluation>().expect("the line reads back"), evaluation);
        }
    }

    // The line's bytes are fixed: a later belmont reads what an earlier one wrote.
    #[test]
    fn line_is_the_known_answer() {
        let line = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb \
                    /nix/store/0lr3b4cs3qb5mq3xd3gk7mhvffkf8p7a-nixos-system-dev-3-26.11.drv \
                    /nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11";
        let evaluation: Evaluation = line.parse().expect("the line");
        assert_eq!(
            evaluation.host.to_string(),
            "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        );
        assert_eq!(
            evaluation.derivation.out_path().to_string(),
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11"
        );
        assert_eq!(evaluation.to_string(), line);
    }

    // A line of another shape is refused with the shape expected and the line found.
    #[test]
    fn malformed_line_is_refused_with_what_was_expected() {
        let id = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb";
        let drv = "/nix/store/0lr3b4cs3qb5mq3xd3gk7mhvffkf8p7a-nixos-system-dev-3-26.11.drv";
        let out = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11";
        for line in [
            String::new(),
            format!("{id} {drv}"),
            format!("{id} {drv} {out} {out}"),
            format!("{id}  {drv} {out}"),
            format!("{id}\t{drv}\t{out}"),
            format!("dev-3 {drv} {out}"),
            format!("{id} {drv} nixos-system"),
        ] {
            let refusal = line.parse::<Evaluation>().expect_err(&line);
            let Error::Evaluation { expected, found } = &refusal else {
                panic!("{line}: {refusal}");
            };
            assert_eq!(*expected, LINE);
            assert_eq!(found, &line);
            assert_eq!(
                refusal.to_string(),
                format!("expected {LINE}, found `{line}`")
            );
        }
    }
}
