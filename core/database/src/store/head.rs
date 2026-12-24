//! Which log of the storage is the locket's, and whose: the object `log/head`.
//!
//! SlateDB shuts out a process as soon as another opens the log, so two that both believe to have
//! it would do so to each other for ever. The head says which of them gives way.

use object_store::ObjectStoreExt as _;
use object_store::path::Path as Location;
use postcard_schema::Schema;
use schema::Name;
use schema::database::Hash;
use schema::identity::{Id, Locket};
use serde::{Deserialize, Serialize};

use super::Store;
use crate::error::Error;
use crate::storage::{LOG, Storage};

/// Who has the log: a process of the host that a declaration of a locket names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub(crate) struct Owner {
    pub(crate) locket: Id<Locket>,
    /// The serial of the declaration, and its hash, which orders two of one serial.
    pub(crate) declaration: (u64, Hash),
    pub(crate) host: Name,
    /// A number that the process drew.
    pub(crate) process: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub(crate) struct Head {
    pub(crate) owner: Owner,
    /// The number of the log, whose folder is `log/<number>/`: one more each time it is made from a
    /// copy.
    pub(crate) log: u64,
}

impl Head {
    fn location() -> Location {
        Location::from_iter([LOG, "head"])
    }

    /// Returns the head of `storage`, or `None` if it has none.
    pub(crate) async fn read(storage: &Storage) -> Result<Option<Head>, Error> {
        let head = storage.read(&Head::location()).await?;
        head.map(|head| super::decode(&head)).transpose()
    }

    pub(crate) async fn write(&self, storage: &Storage) -> Result<(), Error> {
        let head = schema::encode(self);
        storage.objects.put(&Head::location(), head.into()).await?;
        Ok(())
    }

    /// Makes the next log from `copy`, which is then the locket's, and deletes the one before.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Store::restored`] and of the storage, after which the log is the one
    /// before.
    pub(crate) async fn renew(&mut self, storage: &Storage, copy: &[u8]) -> Result<(), Error> {
        super::clean(storage, self.log).await?;
        let next = Head {
            log: self.log + 1,
            ..self.clone()
        };
        Store::restored(storage, next.log, copy).await?;
        next.write(storage).await?;
        *self = next;
        super::clean(storage, self.log).await
    }

    /// Checks that `owner` may take the log, which last had it as `before`: it gives way to the host
    /// of a newer declaration, and to whoever took the log since `owner` itself did by no older one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Foreigner`] if the log is another locket's, and [`Error::Owned`] if `owner`
    /// gives way.
    pub(crate) fn admit(&self, owner: &Owner, before: Option<&Owner>) -> Result<(), Error> {
        if self.owner.locket != owner.locket {
            return Err(Error::Foreigner {
                locket: self.owner.locket,
                host: self.owner.host.clone(),
            });
        }
        let is_newer = self.owner.host != owner.host && self.owner.declaration > owner.declaration;
        let is_taken = self.owner != *owner
            && self.owner.declaration >= owner.declaration
            && before == Some(owner);
        if is_newer || is_taken {
            return Err(Error::Owned {
                host: self.owner.host.clone(),
                serial: self.owner.declaration.0,
            });
        }
        Ok(())
    }
}
