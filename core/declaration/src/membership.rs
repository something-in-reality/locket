//! [`Membership`], the locket a machine belongs to, and its [`Pinned`] identity.

use std::path::Path;
use std::str::FromStr;

use identity::{Host, Id, Locket, Name, RelayUrl, Root, Seed, file};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::manifest::Manifest;

/// The path each host's system installs its membership at, on both classes.
pub const MEMBERSHIP: &str = "/etc/locket/membership.toml";

/// A locket's public identity: its id, its store hosts' ids, and its relay if it declares one.
///
/// It is the `[locket]` table of a host's [`Membership`]. With it a verb reaches a host by name:
/// the host's id derives from the locket's seed, which [`Pinned::verify`] holds to the id, and its
/// endpoint binds on [`Pinned::relay`]. A host's running system names the store hosts it was
/// built for, which serve the log ([`Pinned::stores`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pinned {
    pub(crate) id: Id<Locket>,
    pub(crate) stores: Vec<Id<Host>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) relay: Option<RelayUrl>,
}

impl Pinned {
    /// Returns the identity of the locket whose seed is `locket`, whose store hosts are `stores`
    /// and whose relay is `relay`.
    pub(crate) fn derive(locket: &Seed<Locket>, stores: &[Name], relay: Option<RelayUrl>) -> Self {
        Pinned {
            id: locket.id(),
            stores: stores
                .iter()
                .map(|store| locket.child(store).id())
                .collect(),
            relay,
        }
    }

    /// Verifies that `locket` is the seed of the locket this identity names.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] if `locket` derives another id, as when the root seed is not the one the
    /// locket was created under.
    pub fn verify(&self, locket: &Seed<Locket>) -> Result<()> {
        let derived = locket.id();
        if derived == self.id {
            Ok(())
        } else {
            Err(Error::Root {
                pinned: self.id,
                derived,
            })
        }
    }

    /// Returns the store hosts' ids, in `[roles] store`'s order, the first leading the log.
    #[must_use]
    pub fn stores(&self) -> &[Id<Host>] {
        &self.stores
    }

    /// Returns the relay the locket's endpoints use, or `None` for n0's.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.relay.as_ref()
    }
}

/// The locket a machine belongs to: its name and [`Pinned`] identity, all public.
///
/// Each host's system installs it at [`MEMBERSHIP`] as TOML: `name`, and the `[locket]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    name: Name,
    locket: Pinned,
}

impl Membership {
    /// Returns the membership of the locket `name`, pinned as `locket`.
    #[must_use]
    pub fn new(name: Name, locket: Pinned) -> Self {
        Membership { name, locket }
    }

    /// Returns the membership of the locket declared at `manifest`, `locket.toml` or
    /// `chain/<name>.toml`, under `root`, reading that file alone.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], [`Error::Toml`] and [`Error::Declared`] as
    /// [`Locket::open`](crate::Locket::open) reads the file.
    pub fn open(manifest: impl AsRef<Path>, root: &Seed<Root>) -> Result<Self> {
        let (name, document) = Manifest::read(manifest.as_ref())?;
        let locket = root.child(&name);
        let pinned = Pinned::derive(&locket, &document.roles.store, document.locket.relay);
        Ok(Membership::new(name, pinned))
    }

    /// Reads the membership at `path`, or `None` if the machine has none.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, and [`Error::Toml`] if it is not a membership.
    pub fn read(path: impl AsRef<Path>) -> Result<Option<Self>> {
        let path = path.as_ref();
        let Some(text) = file::optional(fs_err::read_to_string(path))? else {
            return Ok(None);
        };
        toml::from_str(&text)
            .map(Some)
            .map_err(|source| Error::Toml {
                path: path.to_owned(),
                source,
            })
    }

    /// Returns the locket's name.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the locket's pinned identity.
    #[must_use]
    pub fn locket(&self) -> &Pinned {
        &self.locket
    }
}

impl FromStr for Membership {
    type Err = Error;

    /// Parses the membership's TOML document.
    ///
    /// # Errors
    ///
    /// [`Error::Toml`] if the document is not a membership.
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

[locket]
id = "208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b"
stores = ["493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716"]
relay = "https://relay.example.org/"
"#;

    // The membership reads its name and the `[locket]` table of its identity, and refuses
    // a key its grammar does not name.
    #[test]
    fn membership_reads_the_name_and_the_pinned_identity() {
        let membership: Membership = DOCUMENT.parse().expect("a membership");
        assert_eq!(membership.name().as_str(), "dev");
        let locket = membership.locket();
        let stores: Vec<String> = locket.stores().iter().map(ToString::to_string).collect();
        assert_eq!(
            stores,
            ["493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716"]
        );
        assert_eq!(
            locket.relay().map(|relay| relay.as_str()),
            Some("https://relay.example.org/")
        );
        assert_eq!(toml::to_string(&membership).expect("a document"), DOCUMENT);
        for edited in [
            DOCUMENT.replacen("[locket]", "[locket]\nname = \"dev\"", 1),
            format!("version = 1\n{DOCUMENT}"),
        ] {
            let refusal = edited.parse::<Membership>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }

    // A machine with no membership file belongs to no locket; a file holds its membership.
    #[test]
    fn missing_file_is_no_membership() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("membership.toml");
        assert_eq!(Membership::read(&path).expect("no file"), None);
        fs_err::write(&path, DOCUMENT).expect("a membership file");
        assert_eq!(
            Membership::read(&path).expect("a file"),
            Some(DOCUMENT.parse().expect("a membership"))
        );
    }
}
