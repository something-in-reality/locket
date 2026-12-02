//! A darwin host on its Mac: [`Mac`], the value `locket deploy` takes to bring the Mac up as the
//! host, and `serve`, the host's process.
//!
//! The Mac is the darwin host the first label of its host name names, or, while its name names
//! none, the one darwin host declared ([`Mac::find`]); on any other machine there is none. The
//! host's system sets the Mac's host name. A Mac switches itself: its process builds the system
//! the newest `Declaration` names for it and switches to it, as a NixOS host's does.
//! [`Mac::switch`] is that switch run by `locket deploy` on the Mac, for a Mac whose process has
//! yet to report or whose name names another host: when the system differs from the one the Mac
//! runs, or the name differs, it builds the system with the local nix daemon and switches to it
//! ([`daemon::darwin::switch`]). [`Mac::authorize`] has sudo ask for the password first, when it
//! needs one.
//!
//! `serve` is the Mac's process, `locket daemon <host> --config <file> --secrets <link>`, which
//! the host's system runs under launchd as its primary user ([`daemon::darwin::serve`]). It finds
//! the cluster as each reaching verb does
//! ([`Settings::source`](crate::settings::Settings::source)), and its identity derives from the
//! root seed the Mac holds.

use anyhow::{Context as _, Result};
use declaration::{Class, Declaration};
use identity::Name;
use nix::{Daemon, Derivation, System};

use crate::create::Disks;
use crate::live::Bar;

/// This Mac as a darwin host the cluster declares, and the disks it writes its guests.
pub(crate) struct Mac<'a> {
    declaration: &'a Declaration,
    host: &'a declaration::Host,
    disks: &'a Disks<'a>,
    /// Whether the Mac's host name names the host.
    named: bool,
}

impl<'a> Mac<'a> {
    /// Returns this Mac, whose host name is `nodename`, as the darwin host of the declaration of
    /// `disks` the first label of `nodename` names, in any case, or, when it names none, as the
    /// one darwin host declared; it writes its guests' disks with `disks`. `None` when the
    /// declaration holds neither, and on any machine but a Mac.
    pub(crate) fn find(disks: &'a Disks<'a>, nodename: &str) -> Option<Mac<'a>> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let declaration = disks.declaration();
        let host = host_of(declaration, nodename)?;
        Some(Mac {
            declaration,
            host,
            disks,
            named: names(nodename, host.name()),
        })
    }

    /// Returns the disks the Mac writes its guests.
    pub(crate) fn disks(&self) -> &'a Disks<'a> {
        self.disks
    }

    /// Returns the host.
    pub(crate) fn host(&self) -> &'a declaration::Host {
        self.host
    }

    /// Returns whether this Mac's host name names the host.
    pub(crate) fn named(&self) -> bool {
        self.named
    }

    /// Returns whether the Mac is the host as `derivation` declares it: it runs that system, and
    /// its host name names the host.
    fn is(&self, derivation: &Derivation<System>) -> bool {
        self.named && running().as_ref() == Some(&System::from(derivation))
    }

    /// Returns the guests of the host, which run on this Mac.
    pub(crate) fn guests(&self) -> impl Iterator<Item = &'a declaration::Host> + use<'a> {
        self.declaration.guests(self.host)
    }

    /// Asks for the user's password at the terminal when activating `derivation`, which the Mac
    /// is not yet ([`Mac::is`]), needs one ([`daemon::darwin::authorize`]).
    ///
    /// # Errors
    ///
    /// `sudo` failing to run, or the password refused.
    pub(crate) fn authorize(&self, derivation: &Derivation<System>) -> Result<()> {
        if self.is(derivation) {
            return Ok(());
        }
        daemon::darwin::authorize()
    }

    /// Makes this Mac the host: unless the Mac is it already ([`Mac::is`]), builds `derivation`,
    /// the host's system, through `daemon` and switches to it, which sets the host name, `bar` in
    /// each phase. Returns the system the Mac then runs.
    ///
    /// # Errors
    ///
    /// The build failing, and the switch failing, whose error holds the last lines of its
    /// output.
    pub(crate) async fn switch(
        &self,
        derivation: &Derivation<System>,
        daemon: &mut Daemon,
        bar: &mut Bar,
    ) -> Result<System> {
        let system = System::from(derivation);
        if self.is(derivation) {
            return Ok(system);
        }
        bar.phase("building");
        let link = tempfile::tempdir()?;
        let system = derivation
            .build(daemon, &link.path().join("system"), |_| {})
            .await
            .with_context(|| {
                format!("failed to build the system of host `{}`", self.host.name())
            })?;
        bar.phase("activating");
        bar.suspend(|| self.authorize(derivation))?;
        daemon::darwin::switch(self.declaration.name(), &system).await?;
        Ok(system)
    }
}

/// Serves as the darwin host `arguments` names of the cluster this machine belongs to, until
/// launchd stops the process ([`daemon::darwin::serve`]). Finds the cluster as each reaching verb
/// does ([`Settings::source`](crate::settings::Settings::source)), holds its identity to the root
/// seed, and derives the host's credential from that seed.
///
/// # Errors
///
/// The root seed or the cluster failing to read, the root seed being other than the cluster's,
/// and what [`daemon::darwin::serve`] returns.
#[cfg(target_os = "macos")]
pub(crate) async fn serve(
    settings: &crate::settings::Settings,
    arguments: daemon::Daemon,
) -> Result<()> {
    use identity::{Credential, Names};

    let root = crate::settings::root()?;
    let membership = settings.source(None)?.membership(&root)?;
    let pinned = membership.cluster();
    pinned.verify(&root.child(membership.name()))?;
    let names = Names {
        cluster: membership.name().clone(),
        host: arguments.host,
    };
    let credential = Credential::new(&root, names, pinned.relay().cloned());
    daemon::darwin::serve(credential, &arguments.config, &arguments.secrets).await
}

/// Returns the darwin host of `declaration` that `nodename` names, or, when it names none, the
/// one darwin host declared.
fn host_of<'a>(declaration: &'a Declaration, nodename: &str) -> Option<&'a declaration::Host> {
    let darwin = || {
        declaration
            .hosts()
            .filter(|host| host.class() == Class::Darwin)
    };
    darwin()
        .find(|host| names(nodename, host.name()))
        .or_else(|| {
            let mut darwin = darwin();
            match (darwin.next(), darwin.next()) {
                (Some(host), None) => Some(host),
                _ => None,
            }
        })
}

/// Returns this machine's host name.
pub(crate) fn nodename() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// Returns whether the machine whose host name is `nodename` is the host `name`: whether the first
/// label of `nodename` is `name`, as macOS appends `.local` to it.
pub(crate) fn names(nodename: &str, name: &Name) -> bool {
    nodename
        .split('.')
        .next()
        .is_some_and(|label| label.eq_ignore_ascii_case(name.as_str()))
}

/// Returns the system the Mac runs, or `None` before nix-darwin's first activation.
fn running() -> Option<System> {
    System::from_link(System::CURRENT).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // A machine is the host whose name is the first label of its host name, in any case.
    #[test]
    fn machine_is_the_host_its_host_name_names() {
        let laptop: Name = "laptop".parse().expect("a name");
        for nodename in ["laptop", "laptop.local", "Laptop.local"] {
            assert!(names(nodename, &laptop), "{nodename}");
        }
        for nodename in ["dev", "laptop-2", "mac.laptop", ""] {
            assert!(!names(nodename, &laptop), "{nodename}");
        }
    }
}
