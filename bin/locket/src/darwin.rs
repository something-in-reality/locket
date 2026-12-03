//! `serve`: a darwin host's process on its Mac, `locket daemon <host> --config <file> --secrets
//! <link>`, which the host's system runs under launchd as its primary user
//! ([`daemon::darwin::serve`]). It finds the locket as each reaching verb does
//! ([`Settings::source`]), and its identity derives from the root seed the Mac holds.

use anyhow::Result;
use identity::{Credential, Names};

use crate::settings::{self, Settings};

/// Serves as the darwin host `arguments` names of the locket this machine belongs to, until
/// launchd stops the process ([`daemon::darwin::serve`]). Finds the locket as each reaching verb
/// does ([`Settings::source`]), holds its identity to the root seed, and derives the host's
/// credential from that seed.
///
/// # Errors
///
/// The root seed or the locket failing to read, the root seed being other than the locket's,
/// and what [`daemon::darwin::serve`] returns.
pub(crate) async fn serve(settings: &Settings, arguments: daemon::Daemon) -> Result<()> {
    let root = settings::root()?;
    let membership = settings.source(None)?.membership(&root)?;
    let pinned = membership.locket();
    pinned.verify(&root.child(membership.name()))?;
    let names = Names {
        locket: membership.name().clone(),
        host: arguments.host,
    };
    let credential = Credential::new(&root, names, pinned.relay().cloned());
    daemon::darwin::serve(credential, &arguments.config, &arguments.secrets).await
}
