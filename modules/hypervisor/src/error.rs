//! [`Error`], the driver's error, carried as a [`provider::Error`]'s source.

use std::io;
use std::path::PathBuf;

use identity::Name;
use nix::Platform;

use crate::guest::{Guest, Size};

/// An error of the driver of guests.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The host's machine is of no kind or of another kind than `hypervisor`.
    #[error("expected a machine of kind `{}`", Guest::KIND)]
    Kind,
    /// The machine table is out of the grammar.
    #[error("invalid table of kind `{}`", Guest::KIND)]
    Table(#[source] toml::de::Error),
    /// A size is no whole number with a binary unit.
    #[error("invalid size `{text}`: expected a whole number and a binary unit, as `12GiB`")]
    Size {
        /// The text.
        text: String,
    },
    /// The guest's memory is below what the hypervisor starts a guest with.
    #[error(
        "memory `{memory}` below the hypervisor's minimum `{}`",
        Guest::MINIMUM_MEMORY
    )]
    Memory {
        /// The memory stated.
        memory: Size,
    },
    /// The guest's platform is not the one a guest runs.
    #[error("unsupported platform `{system}`: a guest runs `{}`", Guest::SYSTEM)]
    System {
        /// The platform stated.
        system: Platform,
    },
    /// A command on the guest's Mac failed to carry its streams or its exit.
    #[error("failed to {action} the guest on Mac `{mac}`")]
    Run {
        /// The guest's Mac.
        mac: Name,
        /// What the command does to the guest, as `read the console of`.
        action: &'static str,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// A command on the guest's Mac exited with a failure.
    #[error("failed to {action} the guest on Mac `{mac}`: exited with {code}")]
    Exited {
        /// The guest's Mac.
        mac: Name,
        /// What the command does to the guest, as `read the console of`.
        action: &'static str,
        /// Its exit code.
        code: u8,
    },
    /// The guest's stamped disk, or the hypervisor's file of it, failed to read or write.
    #[error("failed to read or write `{}`", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// The guest's sshd did not answer through the hypervisor.
    #[error("failed to connect to the guest through `{}`", program.display())]
    Connect {
        /// The hypervisor's program.
        program: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
}

impl Error {
    /// Returns whether asking again may succeed: a guest, or a session with its Mac, that did
    /// not answer may yet.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect { .. } | Error::Run { .. } => true,
            Error::Kind
            | Error::Table(_)
            | Error::Size { .. }
            | Error::Memory { .. }
            | Error::System { .. }
            | Error::Exited { .. }
            | Error::Io { .. } => false,
        }
    }

    /// Returns this error of `host` as the driver's: unavailable where transient, refused
    /// otherwise.
    pub(crate) fn of(self, host: &Name) -> provider::Error {
        let what = host.to_string();
        if self.is_transient() {
            provider::Error::Unavailable {
                what,
                source: Box::new(self),
            }
        } else {
            provider::Error::Refused {
                what,
                source: Box::new(self),
            }
        }
    }
}
