//! The `locket` command: the kernel of the host it runs on, with a person in front of it.
//!
//! The command runs on a host of `locket.toml` like any other: the one that runs the component
//! that exports `locket:deploy/deploy`. That host has no modules, so locket switches no system
//! of it and its kernel runs in the command alone; it is on whichever machine a person types at,
//! and may share that machine with a host whose kernel runs as a service, each with its own key.
//! `deploy` and the providers that reach a vendor over HTTP are placed on it. A provider that
//! runs where its machines do, as `hypervisor` on a Mac, is a component of that machine's host,
//! which the command reaches by the route, as any component is reached.
//!
//! The command alone reads the key. It derives its host's credential from the key and starts
//! that host's kernel ([`Machine`]), with the release it is installed with ([`Release`]), and
//! sends its requests as the native component `locket`. [`key`] writes the credential of a host
//! whose machine exists, which no provider makes.
//!
//! [`Command::deploy`] is the deploy: a sequence of decisions over what was observed, each
//! refusing with a [`Refusal`] before anything outside the locket changes ([`deploy`]).
//! [`Command::status`] and [`Command::logs`] read the log, [`Command::ssh`] opens a shell on a
//! host, and [`files::seal`] seals a secret at its path in the locket's directory. What a person
//! reads is [`render`]'s.

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;

use futures::future::BoxFuture;
use identity::{Credential, Host, Root, Seed};
use kernel::Directories;

pub mod deploy;
pub mod files;
pub mod follow;
pub mod key;
pub mod new;
pub mod records;
pub mod release;
pub mod render;
mod send;
pub mod status;
pub mod update;

pub use crate::deploy::{Options, Refusal};
pub use crate::release::Release;

/// The machine the command runs on: what its host's kernel is made of.
pub struct Machine {
    /// The directories of its kernel: a path a `filesystem` grant names is under `root`.
    pub directories: Directories,
    /// Returns the builder of its kernel, of the host whose credential it is given, with the
    /// directories given and what else differs on the machine, its endpoint bound: before the
    /// command adds the release and its own component.
    #[allow(
        clippy::type_complexity,
        reason = "the one constructor of the command's kernel"
    )]
    pub kernel: Box<
        dyn FnOnce(
                Credential<Host>,
                Directories,
            ) -> BoxFuture<'static, net::Result<kernel::Builder>>
            + Send,
    >,
}

impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Machine")
            .field("directories", &self.directories)
            .finish_non_exhaustive()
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

/// A run of the command: the key, the locket's directory, the release the command is installed
/// with, and the machine it runs on.
pub struct Command {
    /// The key.
    pub root: Seed<Root>,
    /// The locket's directory, which holds `locket.toml`.
    pub directory: PathBuf,
    /// The release.
    pub release: Release,
    /// The machine.
    pub machine: Machine,
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Command")
            .field("directory", &self.directory)
            .field("release", &self.release)
            .field("machine", &self.machine)
            .finish_non_exhaustive()
    }
}
