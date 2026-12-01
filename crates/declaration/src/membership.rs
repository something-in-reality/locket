//! [`Membership`]: the cluster a machine belongs to, which its system installs at [`MEMBERSHIP`]:
//! the cluster's name and its [`Pinned`] identity, all public. TOML: `name`, and the `[cluster]`
//! table of the [`Pinned`] identity.

use std::io;
use std::path::Path;
use std::str::FromStr;

use identity::{Cluster, Host, Id, Name, RelayUrl, Root, Seed};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::manifest::Manifest;

/// The path each host's system installs its membership at, on both classes.
pub const MEMBERSHIP: &str = "/etc/belmont/cluster.toml";

/// A cluster's identity: its id, the id of the log's host, and its relay when it declares one.
/// The `[cluster]` table of a host's [`Membership`]. Each derives from the cluster's seed and the
/// declaration, so a verb reaches a host by its name with it alone: the host's id derives from the
/// cluster's seed, which [`Pinned::verify`] holds to the id, and its endpoint binds on
/// [`Pinned::relay`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pinned {
    pub(crate) id: Id<Cluster>,
    pub(crate) log: Id<Host>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) relay: Option<RelayUrl>,
}

impl Pinned {
    /// Returns the identity of the cluster whose seed is `cluster`, whose log is the host `log`
    /// and whose relay is `relay`.
    pub(crate) fn derive(cluster: &Seed<Cluster>, log: &Name, relay: Option<RelayUrl>) -> Self {
        Pinned {
            id: cluster.id(),
            log: cluster.child(log).id(),
            relay,
        }
    }

    /// Holds the identity to `cluster`, the seed of the cluster it names.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `cluster` derives another id than the identity names: the root seed
    /// is other than the one the cluster was created under.
    pub fn verify(&self, cluster: &Seed<Cluster>) -> Result<()> {
        let derived = cluster.id();
        if derived == self.id {
            Ok(())
        } else {
            Err(Error::Root {
                locked: self.id,
                derived,
            })
        }
    }

    /// Returns the id of the log's host.
    #[must_use]
    pub fn log(&self) -> Id<Host> {
        self.log
    }

    /// Returns the relay the cluster's endpoints use, or `None` for n0's.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.relay.as_ref()
    }
}

/// The cluster a machine belongs to: its name, and its identity.
/// [`Declaration::membership`](crate::Declaration::membership) returns each host's, which its
/// system installs at [`MEMBERSHIP`]; [`Membership::read`] reads it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    name: Name,
    cluster: Pinned,
}

impl Membership {
    /// Returns the membership of the cluster `name`, pinned as `cluster`.
    #[must_use]
    pub fn new(name: Name, cluster: Pinned) -> Self {
        Membership { name, cluster }
    }

    /// Returns the membership of the cluster declared at `manifest`, `clusters/<name>.toml`, under
    /// `root`. Reads the one file and walks nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], [`Error::Toml`] and [`Error::Declared`] as [`Declaration::open`](crate::Declaration::open)
    /// reads the file.
    pub fn open(manifest: impl AsRef<Path>, root: &Seed<Root>) -> Result<Self> {
        let (name, document) = Manifest::read(manifest.as_ref())?;
        let cluster = root.child(&name);
        let pinned = Pinned::derive(&cluster, document.roles.log(), document.cluster.relay);
        Ok(Membership::new(name, pinned))
    }

    /// Reads the membership at `path`, or `None` when the machine has none.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file fails to read, and [`Error::Toml`] when it breaks the grammar.
    pub fn read(path: impl AsRef<Path>) -> Result<Option<Self>> {
        let path = path.as_ref();
        match fs_err::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .map(Some)
                .map_err(|source| Error::Toml {
                    path: path.to_owned(),
                    source,
                }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Returns the cluster's name.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the cluster's pinned identity.
    #[must_use]
    pub fn cluster(&self) -> &Pinned {
        &self.cluster
    }
}

impl FromStr for Membership {
    type Err = Error;

    /// Parses the membership's TOML document.
    ///
    /// # Errors
    ///
    /// [`Error::Toml`] when the document breaks the grammar.
    fn from_str(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|source| Error::Toml {
            path: MEMBERSHIP.into(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = r#"name = "dev"

[cluster]
id = "208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b"
log = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716"
relay = "https://relay.example.org/"
"#;

    // The membership reads its name and the `[cluster]` table of its identity, and refuses
    // a key its grammar does not name.
    #[test]
    fn membership_reads_the_name_and_the_pinned_identity() {
        let membership: Membership = DOCUMENT.parse().expect("a membership");
        assert_eq!(membership.name().as_str(), "dev");
        let cluster = membership.cluster();
        assert_eq!(
            cluster.log().to_string(),
            "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716"
        );
        assert_eq!(
            cluster.relay().map(|relay| relay.as_str()),
            Some("https://relay.example.org/")
        );
        assert_eq!(toml::to_string(&membership).expect("a document"), DOCUMENT);
        for edited in [
            DOCUMENT.replacen("[cluster]", "[cluster]\nname = \"dev\"", 1),
            format!("version = 1\n{DOCUMENT}"),
        ] {
            let refusal = edited.parse::<Membership>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }

    // A machine with no membership file belongs to no cluster; a file holds its membership.
    #[test]
    fn missing_file_is_no_membership() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("cluster.toml");
        assert_eq!(Membership::read(&path).expect("no file"), None);
        fs_err::write(&path, DOCUMENT).expect("a membership file");
        assert_eq!(
            Membership::read(&path).expect("a file"),
            Some(DOCUMENT.parse().expect("a membership"))
        );
    }
}
