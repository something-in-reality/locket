//! Which log of the storage is the locket's, and whose: the object `log/head`.
//!
//! SlateDB shuts out a process as soon as another opens the log, so two that both believe to have
//! it would do so to each other for ever. The head names the one that opened it last, and the other
//! gives way until its next declaration.

use object_store::ObjectStoreExt as _;
use object_store::path::Path as Location;
use postcard_schema::Schema;
use schema::identity::{Id, Locket};
use serde::{Deserialize, Serialize};

use super::Store;
use crate::error::Error;
use crate::storage::{LOG, Storage};

/// Who has the log: a process of a locket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub(crate) struct Owner {
    pub(crate) locket: Id<Locket>,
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
    /// After an error the log is the one before.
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

    /// Checks that `owner` may take the log. It gives way to a process that took the log since `owner`
    /// itself `had` it.
    pub(crate) fn admit(&self, owner: &Owner, had: bool) -> Result<(), Error> {
        if self.owner.locket != owner.locket {
            return Err(Error::Foreigner {
                locket: self.owner.locket,
            });
        }
        if had && self.owner.process != owner.process {
            return Err(Error::Owned);
        }
        Ok(())
    }
}
