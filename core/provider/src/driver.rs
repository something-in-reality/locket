//! [`Driver`]: what makes a host's machine exist, and [`Existing`], the driver of one that does.

use std::fmt;
use std::path::PathBuf;

use async_trait::async_trait;
use identity::Credential;
use nix::Platform;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::error::{Error, Result};
use crate::required::Host;

/// Makes the machines of one kind exist.
///
/// A driver is registered by the cargo feature of `bin/locket` that links it, under its
/// [`kind`](Driver::kind); a host whose `machine` names that kind is the driver's.
#[async_trait]
pub trait Driver: Send + Sync {
    /// Returns the kind, as a host's `machine = { <kind> = { .. } }` names it.
    fn kind(&self) -> &'static str;

    /// Returns the host's machine, or `None` where it has none.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when what holds the machine does not answer, [`Error::Refused`]
    /// when it or the host's table refuses the read.
    async fn observe(&self, host: &Host) -> Result<Option<Machine>>;

    /// Makes the host's machine, booting `image` with `credential` placed where its first boot
    /// reads it, and returns it.
    ///
    /// # Errors
    ///
    /// As [`Driver::observe`].
    async fn create(&self, host: &Host, image: &Image, credential: &Credential)
    -> Result<Machine>;

    /// Opens a stream to the machine's SSH server, the way in before it answers on the locket's
    /// network.
    ///
    /// # Errors
    ///
    /// As [`Driver::observe`]; [`Error::Unreachable`] for a machine the locket's network alone
    /// reaches.
    async fn reach(&self, host: &Host) -> Result<Reach>;
}

/// A host's machine, as its driver observed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// Its id where it runs: an instance's, a guest's or the host's name.
    pub id: String,
    /// What differs between the machine and the host's table, each
    /// `<field>: <held> -> <declared>`; empty when it is as declared.
    pub differences: Vec<String>,
}

/// A disk image a NixOS host's machine boots from, its ESP holding no credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// The raw disk image.
    pub path: PathBuf,
    /// The platform it boots.
    pub system: Platform,
}

/// A byte stream, both ways.
pub trait ReadWrite: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> ReadWrite for T {}

/// A stream to a machine's SSH server.
pub struct Reach(Box<dyn ReadWrite>);

impl Reach {
    /// Returns a reach over `stream`.
    #[must_use]
    pub fn new(stream: impl ReadWrite + 'static) -> Self {
        Reach(Box::new(stream))
    }

    /// Returns the stream.
    #[must_use]
    pub fn into_stream(self) -> Box<dyn ReadWrite> {
        self.0
    }
}

impl fmt::Debug for Reach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Reach").finish_non_exhaustive()
    }
}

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

    async fn observe(&self, host: &Host) -> Result<Option<Machine>> {
        Ok(Some(Machine {
            id: host.name.to_string(),
            differences: Vec::new(),
        }))
    }

    async fn create(&self, host: &Host, _: &Image, _: &Credential) -> Result<Machine> {
        Err(Error::Unreachable {
            host: host.name.clone(),
        })
    }

    async fn reach(&self, host: &Host) -> Result<Reach> {
        Err(Error::Unreachable {
            host: host.name.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requirements::Requirements;
    use identity::{Root, Seed};

    fn host() -> Host {
        let locket = Seed::<Root>::generate().child(&"dev".parse().unwrap());
        Host {
            name: "laptop".parse().unwrap(),
            id: locket.child(&"laptop".parse().unwrap()).id(),
            system: Platform::Aarch64Darwin,
            machine: None,
            requirements: Requirements::default(),
        }
    }

    #[tokio::test]
    async fn an_existing_machine_is_observed_and_never_created() {
        let driver: Box<dyn Driver> = Box::new(Existing);
        let machine = driver.observe(&host()).await.unwrap().unwrap();
        assert_eq!(machine.id, "laptop");
        assert!(matches!(
            driver.reach(&host()).await,
            Err(Error::Unreachable { .. })
        ));
    }
}
