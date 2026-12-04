//! [`Sessions`], commands run on the locket's hosts over its SSH, and [`Child`], one running.

use std::io;
use std::pin::Pin;

use async_trait::async_trait;
use identity::Name;

use crate::driver::Reach;
use crate::error::Result;

/// Runs commands on the locket's hosts as the operator's user, each over the session `locket
/// ssh` opens: how a driver acts on the host that holds its machines from another machine, as
/// libvirt's `qemu+ssh` reaches its host.
#[async_trait]
pub trait Sessions: Send + Sync {
    /// Starts `argv` on `host`, in its user's home, and returns it running.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`](crate::Error::Unavailable) when the host does not answer on the
    /// locket's network, and [`Error::Refused`](crate::Error::Refused) when its sshd refuses the
    /// session.
    async fn spawn(&self, host: &Name, argv: &[String]) -> Result<Child>;
}

/// A command running on a host: its standard input and output as one stream, and its exit.
pub struct Child {
    /// Its standard input, written, and output, read; shutting the stream down ends the input.
    pub stdio: Reach,
    /// Its exit code once it exits, as a shell's `$?` states it: its status, or 128 plus the
    /// number of the signal that ended it.
    pub status: Pin<Box<dyn Future<Output = io::Result<u8>> + Send>>,
}

impl std::fmt::Debug for Child {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Child").finish_non_exhaustive()
    }
}
