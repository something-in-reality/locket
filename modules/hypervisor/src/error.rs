//! [`Error`], what the driver of guests fails with, carried as a [`provider::Error`]'s source.

use std::io;
use std::path::PathBuf;

use identity::Name;
use nix::Platform;

use crate::guest::{Guest, Size};

/// What the driver of guests fails with.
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
    #[error("a guest runs `{}`, not `{system}`", Guest::SYSTEM)]
    System {
        /// The platform stated.
        system: Platform,
    },
    /// This machine is not the guest's Mac, which alone makes it.
    #[error("a guest is made on its Mac `{mac}`, not on this machine")]
    Elsewhere {
        /// The guest's Mac.
        mac: Name,
    },
    /// The image's partition table failed to read.
    #[error("failed to read the partition table of `{}`", path.display())]
    Partitions {
        /// The image.
        path: PathBuf,
        /// Why.
        #[source]
        source: gpt::GptError,
    },
    /// The image's partition table holds no ESP.
    #[error("no ESP in the partition table of `{}`", path.display())]
    Esp {
        /// The image.
        path: PathBuf,
    },
    /// A file of the guest, its disk, its directory or the hypervisor's file of it, failed to
    /// read or write; or a disk is at its path already.
    #[error("failed to read or write `{}`", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The guest's sshd did not answer through the hypervisor.
    #[error("failed to connect to the guest through `{}`", program.display())]
    Connect {
        /// The hypervisor's program.
        program: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
}

impl Error {
    /// Returns whether asking again may succeed: a guest that did not answer may yet.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect { .. } => true,
            Error::Kind
            | Error::Table(_)
            | Error::Size { .. }
            | Error::Memory { .. }
            | Error::System { .. }
            | Error::Elsewhere { .. }
            | Error::Partitions { .. }
            | Error::Esp { .. }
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
