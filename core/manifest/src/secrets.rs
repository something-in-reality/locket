//! The sealed files of a locket, each with who opens it.

use std::collections::{BTreeMap, BTreeSet};

use schema::declaration::Storage;
use schema::{Name, Path, native};

use crate::{Error, Manifest, SecretFile, declare};

/// A sealed file that a component opens on a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Use<'a> {
    pub(crate) host: &'a Name,
    pub(crate) component: Name,
    /// The component's name for it.
    pub(crate) name: &'a str,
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

    /// Returns each use of a sealed file, by a component of a host: those that the hosts' systems have, and
    /// the database's of the key of its bucket.
    pub(crate) fn uses(&self) -> Result<Vec<Use<'_>>, Error> {
        let evaluations = declare::evaluations(&self.files.locket, self.printed).into_iter();
        let uses = evaluations.flat_map(|(host, evaluation)| {
            evaluation.secrets.iter().flat_map(move |(component, own)| {
                own.iter().map(move |(name, file)| Use {
                    host,
                    component: component.clone(),
                    name,
                    file,
                })
            })
        });
        let locket = &self.files.locket;
        let bucket = locket.storage.as_ref().and_then(|it| it.bucket.as_ref());
        let database = bucket.zip(locket.database.as_ref());
        let database = database.map(|(bucket, host)| Use {
            host,
            component: native::DATABASE,
            name: Storage::KEY,
            file: &bucket.key,
        });
        let uses: Vec<Use<'_>> = uses.chain(database).collect();
        let sealed = &self.files.sealed;
        match uses.iter().find(|it| !sealed.contains_key(it.file)) {
            Some(Use { file, .. }) => Err(Error::Unsealed((*file).clone())),
            None => Ok(uses),
        }
    }

    /// Returns each sealed file that no locket of the directory reads.
    pub(crate) fn unread(&self) -> Vec<SecretFile> {
        let own = self
            .printed
            .hosts
            .values()
            .flat_map(|host| host.secrets.values());
        let own: BTreeSet<&SecretFile> = own.flat_map(BTreeMap::values).collect();
        let files = self.files.sealed.keys();
        let unread =
            files.filter(|file| !self.printed.sealed.contains(file) && !own.contains(file));
        unread.cloned().collect()
    }
}
