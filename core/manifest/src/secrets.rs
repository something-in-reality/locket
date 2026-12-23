//! The sealed files that each host reads, and where each is opened on the host.

use schema::Name;

use crate::{Error, Manifest, SecretFile, declare};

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

    /// Returns the file of the token of each provider that has an account.
    pub(crate) fn tokens(&self) -> Result<Vec<(&Name, &SecretFile)>, Error> {
        let accounts = &self.files.locket.accounts;
        let has = |provider: &Name| accounts.get(provider).is_some_and(|it| !it.is_empty());
        let tokens = self.printed.tokens.iter();
        let tokens = tokens.filter(|(provider, _)| has(provider));
        let tokens = tokens.map(|(provider, file)| match self.has(file) {
            true => Ok((provider, file)),
            false => Err(Error::Unsealed(file.clone())),
        });
        tokens.collect()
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
