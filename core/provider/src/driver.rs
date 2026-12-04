//! [`Driver`]: what makes a host's machine exist and holds it to its table, and [`Existing`], the
//! driver of one that exists already.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use identity::{Credential, Name};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::error::{Error, Result};
use crate::image::Image;
use crate::plan::{Change, Outcome};
use crate::required::{Host, Required, Requirement};

/// Makes the machines of one kind exist, and holds them to their hosts' tables: creates, sets in
/// place, replaces and deletes them.
///
/// A driver is registered by the cargo feature of `bin/locket` that links it, under its
/// [`kind`](Driver::kind); a host whose `machine` names that kind is the driver's.
#[async_trait]
pub trait Driver: Send + Sync {
    /// Returns the kind, as a host's `machine = { <kind> = { .. } }` names it.
    fn kind(&self) -> &'static str;

    /// Reads the machines of its kind and returns the change each needs, by host.
    ///
    /// A host whose machine cannot be read because what holds it does not answer is named in
    /// [`Machines::unavailable`] and planned no change, and the other hosts are planned.
    ///
    /// The machine of a host of `required` whose `machine` is of this kind is created where
    /// absent, and set in place or replaced where it differs from its table. A driver that
    /// replaces machines marks the machine of a host that has reported
    /// ([`Host::reported`](crate::Host::reported)) in place, and replaces an unmarked one whose
    /// host has not, which boots its image again; it never replaces a marked one so. A machine that carries the mark of `required`'s locket, of a host `required`
    /// no longer has, is deleted.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when what holds the machines or a host's table refuses the read.
    async fn plan(&self, required: &Required) -> Result<Machines>;

    /// Makes `change`, which [`Driver::plan`] planned for `host`'s machine, and returns how it
    /// ended, calling `report` with each [`Stage`] it enters.
    ///
    /// A machine it creates or replaces boots `boot`. The machine is read again first: a change
    /// it no longer needs is [`Outcome::Left`].
    ///
    /// # Errors
    ///
    /// As [`Driver::plan`], when the machine cannot be read again; a change that fails is an
    /// [`Outcome::Failed`].
    async fn apply(
        &self,
        required: &Required,
        host: &Name,
        change: &Change,
        boot: Option<Boot<'_>>,
        report: &mut (dyn FnMut(Stage) + Send),
    ) -> Result<Outcome>;

    /// Opens a stream to the machine's SSH server, the way in before it answers on the locket's
    /// network.
    ///
    /// # Errors
    ///
    /// As [`Driver::plan`]; [`Error::Unreachable`] for a machine the locket's network alone
    /// reaches.
    async fn reach(&self, host: &Host) -> Result<Reach>;

    /// Returns the newest output of the machine's console, which shows why a machine that does
    /// not answer on the locket's network stopped.
    ///
    /// # Errors
    ///
    /// As [`Driver::plan`]; [`Error::Unreachable`] for a machine with no console but the
    /// locket's network.
    async fn console(&self, host: &Host) -> Result<String>;
}

/// A stage of a change a driver makes, as `deploy` shows it while it waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// It enters a stage: what it does or waits on, as `uploading the disk`.
    Enters(String),
    /// Of the stage's upload, `sent` bytes of `total` are sent.
    Sent {
        /// The bytes sent.
        sent: u64,
        /// The bytes to send.
        total: u64,
    },
}

/// The machines of a driver's kind, as it plans them.
#[derive(Debug, Default)]
pub struct Machines {
    /// The change of each machine that needs one, by its host.
    pub changes: BTreeMap<Name, Change>,
    /// The hosts whose machines the driver could not read, what holds them not answering
    /// ([`Error::Unavailable`]), each with that error: `deploy` skips their machines.
    pub unavailable: BTreeMap<Name, Arc<Error>>,
    /// What `deploy` prints beside the changes and acts on in no way.
    pub notes: Vec<String>,
    /// The requirements its machines meet as they are made, with nothing for a provider to do.
    pub satisfies: BTreeSet<Requirement>,
}

/// What a machine a driver creates or replaces boots: an image, and the host's credential, placed
/// where its first boot reads it.
#[derive(Debug, Clone, Copy)]
pub struct Boot<'a> {
    /// The image.
    pub image: &'a Image,
    /// The host's credential.
    pub credential: &'a Credential<identity::Host>,
}

/// A byte stream, both ways.
pub trait ReadWrite: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> ReadWrite for T {}

/// A stream to a machine's SSH server.
pub type Reach = Box<dyn ReadWrite>;

/// The driver of a machine that exists already: a host that states no `machine`.
///
/// Its machine is the host itself, never created, and reached on the locket's network alone.
#[derive(Debug, Clone, Copy, Default)]
pub struct Existing;

#[async_trait]
impl Driver for Existing {
    fn kind(&self) -> &'static str {
        "existing"
    }

    async fn plan(&self, _: &Required) -> Result<Machines> {
        Ok(Machines::default())
    }

    async fn apply(
        &self,
        _: &Required,
        _: &Name,
        _: &Change,
        _: Option<Boot<'_>>,
        _: &mut (dyn FnMut(Stage) + Send),
    ) -> Result<Outcome> {
        Ok(Outcome::Left(String::from(
            "a machine that exists is never changed",
        )))
    }

    async fn reach(&self, host: &Host) -> Result<Reach> {
        Err(Error::Unreachable {
            host: host.name.clone(),
        })
    }

    async fn console(&self, host: &Host) -> Result<String> {
        Err(Error::Unreachable {
            host: host.name.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use identity::{Name, Root, Seed};
    use nix::Platform;

    use super::*;
    use crate::requirements::Requirements;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// The host `laptop` of the locket `dev`, a Mac with no machine of a provider.
    fn host() -> Host {
        let locket = Seed::<Root>::generate().child(&name("dev"));
        Host {
            name: name("laptop"),
            id: locket.child(&name("laptop")).id(),
            system: Platform::Aarch64Darwin,
            machine: None,
            requirements: Requirements::default(),
            public_keys: BTreeMap::new(),
            reported: None,
        }
    }

    // An existing machine plans no machine, and is reached on the locket's network alone, which
    // also carries its console.
    #[tokio::test]
    async fn an_existing_machine_is_never_changed() {
        let driver: Box<dyn Driver> = Box::new(Existing);
        let host = host();
        let required = Required {
            locket: crate::Locket {
                name: name("dev"),
                id: Seed::<Root>::generate().child(&name("dev")).id(),
            },
            hosts: BTreeMap::from([(host.name.clone(), host.clone())]),
        };
        let planned = driver.plan(&required).await.expect("the plan");
        assert!(planned.changes.is_empty() && planned.unavailable.is_empty());
        let reached = driver.reach(&host).await;
        assert!(
            matches!(&reached, Err(Error::Unreachable { host: unreachable }) if *unreachable == host.name),
            "{:?}",
            reached.err()
        );
        let console = driver.console(&host).await;
        assert!(matches!(console, Err(Error::Unreachable { .. })));
    }
}
