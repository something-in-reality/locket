//! A locket's directory.

use std::collections::BTreeMap;

use identity::Sealed;

use crate::{Error, Locket, SecretFile};

/// A locket's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    pub locket: Locket,
    pub sealed: BTreeMap<SecretFile, Sealed>,
}

impl Files {
    /// The file of a directory's one locket.
    pub const LOCKET: &'static str = "locket.nix";

    /// The directory of the files of several lockets, each `<name>.nix`.
    pub const CHAIN: &'static str = "chain";

    /// Returns the files of a locket's directory.
    pub fn new(locket: Locket, sealed: BTreeMap<String, Sealed>) -> Result<Files, Error> {
        let sealed = sealed
            .into_iter()
            .map(|(path, sealed)| Ok((path.parse()?, sealed)))
            .collect::<Result<_, Error>>()?;
        Ok(Files { locket, sealed })
    }
}
