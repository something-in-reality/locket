//! The `locket` command: the operator's kernel, with a person in front of it.
//!
//! The command is run by the operator, on any machine. It reads the key, the locket's files
//! ([`files`]) and the release it is installed with ([`Release`]), and runs a kernel of its own in
//! its process: the operator's kernel, which is no host and is in no declaration. Its endpoint's
//! key is the locket's, which every host admits. It runs the components the files state of the
//! command ([`manifest::Declared::command`]): `deploy`, the provider of each vendor whose accounts
//! the files state, with its token opened as a setting, and `nix-cache` on a loopback port the
//! command chooses. Its state is kept under the command's state directory by the locket's name.
//!
//! [`Command::deploy`] is the deploy: a sequence of decisions over what was observed, each
//! refusing with a [`Refusal`] before anything outside the locket changes ([`deploy`]); run on
//! a Mac the files name as a host, it brings that Mac in ([`darwin`]).
//! [`Command::status`] and [`Command::logs`] read the log, [`Command::ssh`] opens a shell on a
//! host, [`Command::cost`] asks each account's provider what the account cost, and
//! [`files::seal`] seals a secret at its path in the locket's directory. A deploy holds each
//! account under `accounts/` to its file through its vendor's provider. What a person reads is
//! [`render`]'s.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use futures::future::BoxFuture;
use identity::{Locket, RelayUrl, Root, Seed};
use kernel::{Clock, Directories};
use schema::Name;
use schema::declaration::Component;

mod accounts;
mod cost;
pub mod darwin;
pub mod deploy;
pub mod files;
pub mod follow;
pub mod key;
pub mod new;
pub mod release;
pub mod render;
mod send;
pub mod status;
pub mod update;

pub use crate::darwin::Machine;
pub use crate::deploy::{Options, Refusal};
pub use crate::release::Release;

/// Returns the builder of the operator's kernel of the locket named, whose key is the seed given,
/// running the components given, in the directories given, its endpoint bound on the locket's
/// relay where it states one: what differs on the machine the command runs on, which a test
/// replaces.
pub type Operator = Box<
    dyn FnOnce(
            Name,
            Seed<Locket>,
            Option<RelayUrl>,
            BTreeMap<Name, Component>,
            Directories,
        ) -> BoxFuture<'static, anyhow::Result<kernel::Builder>>
        + Send,
>;

/// A host as a command names it: `[LOCKET/]HOST`, its locket named where the directory is a
/// chain whose lockets state hosts of that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRef {
    /// The locket; the one locket the directory states where `None`.
    pub locket: Option<Name>,
    /// The host.
    pub host: Name,
}

impl std::str::FromStr for HostRef {
    type Err = identity::Error;

    /// Parses `[LOCKET/]HOST`.
    fn from_str(text: &str) -> Result<HostRef, identity::Error> {
        Ok(match text.split_once('/') {
            Some((locket, host)) => HostRef {
                locket: Some(locket.parse()?),
                host: host.parse()?,
            },
            None => HostRef {
                locket: None,
                host: text.parse()?,
            },
        })
    }
}

impl fmt::Display for HostRef {
    /// Writes `[LOCKET/]HOST`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.locket {
            Some(locket) => write!(f, "{locket}/{}", self.host),
            None => write!(f, "{}", self.host),
        }
    }
}

/// How a command ends, as its exit code states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Every host runs the declaration; nothing failed.
    Converged,
    /// A refusal, a build, a switch or a change failed.
    Failed,
    /// The command line was refused.
    Usage,
    /// Hosts are still on their way.
    Unfinished,
    /// An interrupt ended the command; the hosts continue.
    Interrupted,
}

impl From<Exit> for u8 {
    fn from(exit: Exit) -> u8 {
        match exit {
            Exit::Converged => 0,
            Exit::Failed => 1,
            Exit::Usage => 2,
            Exit::Unfinished => 75,
            Exit::Interrupted => 130,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(u8::from(exit))
    }
}

/// A run of the command: the key, the locket's directory and the locket named in it, the release
/// the command is installed with, how the operator's kernel is made on this machine, and the
/// machine.
pub struct Command {
    /// The key.
    pub root: Seed<Root>,
    /// Where the command finds the locket.
    pub directory: Within,
    /// The locket the command acts on; the one locket the directory states where `None`.
    pub locket: Option<Name>,
    /// The release.
    pub release: Release,
    /// The directories of the operator's kernel: a path a `filesystem` grant names is under
    /// `root`, and each locket's state is `state/<locket>`.
    pub directories: Directories,
    /// Makes the operator's kernel.
    pub operator: Operator,
    /// The machine the command runs on, which a deploy brings in where it is a Mac the files name
    /// as a host.
    pub machine: Machine,
    /// The clock of the command and its kernel, on which a deploy's waits are measured.
    pub clock: Arc<dyn Clock>,
}

/// Where a command finds the locket: the directory it runs in, the current one or the one `-C`
/// names, each absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Within {
    /// The current directory. `deploy`, `diff` and `cost` read the locket's files in it or the
    /// nearest directory above it that holds them; `status`, `logs` and `ssh` read this machine's
    /// membership, as the host's system installs it.
    Current(PathBuf),
    /// The directory `-C` names. Every command reads the locket's files in it or the nearest
    /// directory above it that holds them.
    Named(PathBuf),
}

impl Within {
    /// Returns the directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Within::Current(path) | Within::Named(path) => path,
        }
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Command")
            .field("directory", &self.directory)
            .field("locket", &self.locket)
            .field("release", &self.release)
            .field("directories", &self.directories)
            .field("machine", &self.machine)
            .finish_non_exhaustive()
    }
}
