//! The sealed files of a locket, each with who opens it.

use std::collections::{BTreeMap, BTreeSet};

use schema::declaration::Storage;
use schema::{Name, Path, native, setting};

use crate::{Class, Error, Manifest, SecretFile, declare};

/// A sealed file that a component opens on a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Use<'a> {
    pub(crate) host: &'a Name,
    pub(crate) component: Name,
    /// The component's name for it.
    pub(crate) name: String,
    pub(crate) file: &'a SecretFile,
}

impl Manifest<'_> {
    /// Returns the readers that each sealed file of the locket is to have: each component that opens it,
    /// on its host, and each host with a user.
    pub fn readers(&self) -> Result<BTreeMap<SecretFile, BTreeSet<Path>>, Error> {
        let hosts = self.files.locket.hosts.iter();
        let users = hosts.filter(|(_, host)| !host.users.is_empty());
        let users: BTreeSet<Path> = users.map(|(name, _)| Path::from(name.clone())).collect();
        let mut readers = BTreeMap::new();
        for Use {
            host,
            component,
            file,
            ..
        } in self.uses()?
        {
            let readers = readers.entry(file.clone()).or_insert_with(|| users.clone());
            readers.insert(Path {
                host: host.clone(),
                component: Some(component),
            });
        }
        Ok(readers)
    }

    /// Returns each use of a sealed file: a host's by its system, the token of each provider that has an
    /// account, and the database's of the key of its bucket.
    pub(crate) fn uses(&self) -> Result<Vec<Use<'_>>, Error> {
        let locket = &self.files.locket;
        let evaluations = declare::evaluations(locket, self.printed).into_iter();
        let modules = evaluations.flat_map(|(host, evaluation)| {
            let switcher = Class::from(locket.hosts[host].platform).switcher();
            let secrets = evaluation.secrets.iter();
            secrets.map(move |(path, file)| Use {
                host,
                component: switcher.clone(),
                name: path.clone(),
                file,
            })
        });
        let has = |provider: &Name| {
            let accounts = locket.accounts.get(provider);
            accounts.is_some_and(|accounts| !accounts.is_empty())
        };
        let tokens = self.printed.tokens.iter();
        let tokens = tokens.filter(|(provider, _)| has(provider));
        let tokens = tokens.flat_map(|(provider, file)| {
            let component = self.printed.components.get(provider);
            let hosts = component.into_iter().flat_map(|component| &component.hosts);
            hosts.map(move |host| Use {
                host,
                component: provider.clone(),
                name: setting::TOKEN.to_owned(),
                file,
            })
        });
        let bucket = locket.storage.as_ref().and_then(|it| it.bucket.as_ref());
        let database = bucket
            .zip(locket.database.as_ref())
            .map(|(bucket, host)| Use {
                host,
                component: native::DATABASE,
                name: Storage::KEY.to_owned(),
                file: &bucket.key,
            });
        let uses: Vec<Use<'_>> = modules.chain(tokens).chain(database).collect();
        let sealed = &self.files.sealed;
        match uses.iter().find(|it| !sealed.contains_key(it.file)) {
            Some(Use { file, .. }) => Err(Error::Unsealed((*file).clone())),
            None => Ok(uses),
        }
    }

    /// Returns each sealed file that no locket of the directory reads.
    pub(crate) fn unread(&self) -> Vec<SecretFile> {
        let files = self.files.sealed.keys();
        let unread = files.filter(|file| !self.printed.sealed.contains(file));
        unread.cloned().collect()
    }
}
