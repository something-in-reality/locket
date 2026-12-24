//! A copy of the log in locket's own words, which needs no SlateDB to be read: the format's number,
//! what [`Head`] says, each event with its topic, and the BLAKE3 hash of all that, in postcard.
//!
//! The database writes one to its directory every hour or day, where the host's backup takes it. A log is
//! made from it again where the storage's own is lost, older or damaged, is of a version of SlateDB that
//! this one no longer reads, was last written by a host whose clock was ahead, or goes on in another
//! storage.

use std::fs::File;
use std::io::{self, Read as _, Write};
use std::path::Path;
use std::sync::Arc;

use postcard_schema::Schema;
use schema::TopicName;
use schema::database::{Hash, Record};
use serde::{Deserialize, Serialize};
use slatedb::{DbReadOps, DbReader, DbReaderMode};

use super::{Batch, PAGE, PAGE_BYTES, Store, add, decode, folder, opening, scan};
use crate::error::Error;
use crate::storage::Storage;

/// The format of the copy that this version writes and reads.
const FORMAT: u32 = 1;

/// The most bytes that the format and the last position take.
const BEGINS: u64 = 15;

const ANOTHER: &str = "it is of a format that this version does not read";

/// The bytes of the hash at the end.
const HASH: usize = 32;

/// What the log knows besides its events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Head {
    /// The last position given: the first field, as [`copied`] reads it.
    last: u64,
    /// Each position that an opening went on from, and the last one before it.
    openings: Vec<(u64, u64)>,
}

type Entry = (TopicName, Record);

/// Writes the copy of `log` to `to`, and returns its bytes.
async fn write(log: &(impl DbReadOps + Sync), to: &mut impl Write) -> Result<u64, Error> {
    let last = super::last(log).await?;
    let mut openings = Vec::new();
    for (at, before) in scan(log, vec![b'o'], vec![b'o' + 1], usize::MAX, usize::MAX).await? {
        let begun = at[1..].try_into().expect("a position is 8 bytes");
        openings.push((u64::from_be_bytes(begun), decode(&before)?));
    }
    let head = Head { last, openings };
    let mut hash = blake3::Hasher::new();
    let mut part = schema::encode(&(FORMAT, head));
    let mut from = vec![b'e'];
    loop {
        hash.update(&part);
        to.write_all(&part)?;
        let page = scan(log, from, vec![b'e' + 1], PAGE, PAGE_BYTES).await?;
        let Some((end, _)) = page.last() else {
            break;
        };
        from = [&end[..], &[0]].concat();
        part.clear();
        for (at, value) in page {
            let topic = &at[1..at.len() - 9];
            let topic = std::str::from_utf8(topic).expect("a topic's name is text");
            let topic: TopicName = topic.parse().expect("a topic's name");
            let entry: Entry = (topic, decode(&value)?);
            part.extend(schema::encode(&entry));
        }
    }
    to.write_all(hash.finalize().as_bytes())?;
    Ok(hash.count() + HASH as u64)
}

/// Returns the copy of the log `number` of `storage`, which no process has open.
///
/// # Errors
///
/// Returns the errors of SlateDB.
pub(crate) async fn read(storage: &Storage, number: u64) -> Result<Vec<u8>, Error> {
    let log = DbReader::builder(folder(number), Arc::clone(&storage.objects))
        .with_reader_mode(DbReaderMode::FollowLatest)
        .build()
        .await?;
    let mut copy = Vec::new();
    write(&log, &mut copy).await?;
    log.close().await?;
    Ok(copy)
}

impl Store {
    /// Writes the copy of the log as it is now to `to`, and returns its bytes.
    ///
    /// # Errors
    ///
    /// Returns the errors of SlateDB and of `to`.
    pub(crate) async fn copy(&self, to: &mut impl Write) -> Result<u64, Error> {
        let between = self.last.read().await;
        let log = self.db.snapshot()?;
        drop(between);
        write(&*log, to).await
    }

    /// Makes the log `number` of `storage`, which has no such, from `copy`, and closes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Copy`] if `copy` is not whole or is of another format, before anything is
    /// written, and the errors of SlateDB, after which a part of it is.
    pub(super) async fn restored(storage: &Storage, number: u64, copy: &[u8]) -> Result<(), Error> {
        let (copy, hash) = (copy.split_at_checked(copy.len().saturating_sub(HASH)))
            .filter(|(copy, hash)| Hash::of(copy).0 == *hash)
            .ok_or(Error::Copy("it is not whole"))?;
        debug_assert_eq!(hash.len(), HASH);
        let (format, _): (u32, _) = postcard::take_from_bytes(copy)?;
        if format != FORMAT {
            return Err(Error::Copy(ANOTHER));
        }
        let ((_, head), mut rest): ((u32, Head), _) = postcard::take_from_bytes(copy)?;
        let store = Store::open(storage, number).await?;
        let mut last = store.last.write().await;
        let mut batch = Batch::new();
        for (begun, before) in &head.openings {
            batch.insert(opening(*begun), Some(schema::encode(before)));
        }
        let mut held = 0;
        while !rest.is_empty() {
            let left = rest.len();
            let (entry, after): (Entry, _) = postcard::take_from_bytes(rest)?;
            rest = after;
            held += left - rest.len();
            add(&mut batch, &entry.0, &entry.1);
            if held >= PAGE_BYTES {
                held = 0;
                let batch = std::mem::take(&mut batch);
                store.commit(&mut last, batch, head.last).await?;
            }
        }
        store.commit(&mut last, batch, head.last).await?;
        drop(last);
        store.close().await;
        Ok(())
    }
}

/// Returns the last position in the copy at `path`, or 0 if there is no copy.
///
/// # Errors
///
/// Returns [`Error::Copy`] if it is of another format, and the disk's error.
pub(crate) fn copied(path: &Path) -> Result<u64, Error> {
    let copy = match File::open(path) {
        Ok(copy) => copy,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let mut begins = Vec::new();
    copy.take(BEGINS).read_to_end(&mut begins)?;
    match postcard::take_from_bytes(&begins)? {
        ((FORMAT, last), _) => Ok(last),
        _ => Err(Error::Copy(ANOTHER)),
    }
}
