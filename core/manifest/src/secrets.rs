//! The sealed files that each host reads, and where each is opened on the host.

use schema::Name;

use crate::{Error, Manifest, SecretFile, accounts, declare};

/// A sealed file that a host reads.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Secret {
    pub host: Name,
    pub file: SecretFile,
    /// The path below the host's secrets directory.
    pub path: String,
}

impl Manifest<'_> {
    /// Returns each sealed file that each host reads.
    pub fn secrets(&self) -> Result<Vec<Secret>, Error> {
        let evaluations = declare::evaluations(&self.files.locket, self.printed);
        let secrets = evaluations.into_iter().flat_map(|(host, evaluation)| {
            let secrets = evaluation.secrets.iter();
            secrets.map(|(path, file)| Secret {
                host: host.clone(),
                file: file.clone(),
                path: path.clone(),
            })
        });
        let secrets: Vec<Secret> = secrets.collect();
        match secrets.iter().find(|secret| !self.has(&secret.file)) {
            Some(Secret { file, .. }) => Err(Error::Unsealed(file.clone())),
            None => Ok(secrets),
        }
    }

    /// Returns the file of the token of each vendor that has an account.
    pub(crate) fn tokens(&self) -> Result<Vec<(Name, SecretFile)>, Error> {
        let mut tokens = Vec::new();
        for account in accounts(&self.files.locket) {
            let vendor = account.vendor;
            let file = self.printed.tokens.get(&vendor);
            let file = file.ok_or_else(|| Error::Folderless(vendor.clone()))?;
            if !self.has(file) {
                return Err(Error::Unsealed(file.clone()));
            }
            tokens.push((vendor, file.clone()));
        }
        tokens.dedup();
        Ok(tokens)
    }

    fn has(&self, file: &SecretFile) -> bool {
        self.files.sealed.contains_key(file)
    }

    /// Returns each sealed file that no locket of the directory reads.
    pub(crate) fn unread(&self) -> Vec<SecretFile> {
        let files = self.files.sealed.keys();
        let unread = files.filter(|file| !self.printed.sealed.contains(file));
        unread.cloned().collect()
    }
}
