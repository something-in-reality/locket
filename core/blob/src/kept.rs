//! What a store keeps: each consumer's [`Record`], one blob under its [`Prefix`]'s tag.
//!
//! A consumer's record lists the contents it keeps. Its tag, `<prefix>/`, is Raw, so it holds the
//! record's blob alone on the disk, and the collector reads the records to know what to hold
//! ([`crate::cache`]). Any other tag keeps its own content: a tag set outside the store's
//! interface, and a tag `<prefix>/<hash>` of the per-content form, which the consumer's next
//! [`write`] deletes. A tag below `<prefix>/` holding another `/` is a longer prefix's, another
//! consumer's.

use std::collections::BTreeSet;

use futures_util::StreamExt as _;
use identity::Format;
use iroh_blobs::api::Tag;
use iroh_blobs::api::blobs::BlobStatus;
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::{Hash, HashAndFormat};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use log::Prefix;

/// The contents one consumer keeps.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record(pub(crate) BTreeSet<HashAndFormat>);

impl Format for Record {
    const NAME: &'static str = "a store's kept contents";
}

/// Returns what the consumer of `prefix` keeps: its record's contents, and the content of each
/// per-content tag under the prefix; and whether there is such a tag.
///
/// # Errors
///
/// [`Error::Store`] if the store fails, and [`Error::Record`] if the record is not one.
pub(crate) async fn read(
    blobs: &iroh_blobs::api::Store,
    prefix: &Prefix,
) -> Result<(Record, bool)> {
    let name = record(prefix);
    let (mut kept, mut stale) = (BTreeSet::new(), false);
    let mut tags = blobs.tags().list_prefix(name.clone()).await?;
    while let Some(tag) = tags.next().await {
        let tag = tag?;
        if !owned(&name, &tag.name) {
            continue;
        }
        if tag.name == name {
            kept.extend(decode(blobs, tag.hash).await?.0);
        } else {
            stale = true;
            kept.insert(HashAndFormat::from(tag));
        }
    }
    Ok((Record(kept), stale))
}

/// Makes `record` what the consumer of `prefix` keeps, and deletes the per-content tags under
/// the prefix.
///
/// The record's blob is held by a temporary tag until the prefix's tag names it, and the tag is
/// replaced in one write, so a pass of the collector reads the old record or the new one.
///
/// # Errors
///
/// [`Error::Store`] if the store fails.
pub(crate) async fn write(
    blobs: &iroh_blobs::api::Store,
    prefix: &Prefix,
    record: &Record,
) -> Result<()> {
    let name = self::record(prefix);
    let held = blobs.add_bytes(record.encode()).temp_tag().await?;
    blobs
        .tags()
        .set(&name, HashAndFormat::raw(held.hash()))
        .await?;
    let mut tags = blobs.tags().list_prefix(name.clone()).await?;
    let mut stale = Vec::new();
    while let Some(tag) = tags.next().await {
        let tag = tag?;
        if tag.name != name && owned(&name, &tag.name) {
            stale.push(tag.name);
        }
    }
    for tag in stale {
        blobs.tags().delete(tag).await?;
    }
    Ok(())
}

/// Returns every content the store keeps: each record's, and each other tag's own.
///
/// # Errors
///
/// [`Error::Store`] if the store fails, and [`Error::Record`] if a record is not one.
pub(crate) async fn contents(blobs: &iroh_blobs::api::Store) -> Result<BTreeSet<HashAndFormat>> {
    let mut kept = BTreeSet::new();
    let mut tags = blobs.tags().list().await?;
    while let Some(tag) = tags.next().await {
        let tag = tag?;
        if is_record(&tag.name) {
            kept.extend(decode(blobs, tag.hash).await?.0);
        } else {
            kept.insert(HashAndFormat::from(tag));
        }
    }
    Ok(kept)
}

/// Returns every blob `contents` reach: each content's hash, and each blob a hash sequence of
/// them that the store holds whole lists.
///
/// # Errors
///
/// [`Error::Store`] if the store fails.
pub(crate) async fn reach(
    blobs: &iroh_blobs::api::Store,
    contents: &BTreeSet<HashAndFormat>,
) -> Result<BTreeSet<Hash>> {
    let mut reached = BTreeSet::new();
    for content in contents {
        if content.format.is_hash_seq() && !complete(blobs, content.hash).await? {
            reached.insert(content.hash);
        } else {
            reached.extend(listed(blobs, *content).await?);
        }
    }
    Ok(reached)
}

/// Returns the blobs of `content`: its hash, and each blob its hash sequence lists.
///
/// # Errors
///
/// [`Error::Store`] if the store fails, or does not hold the hash sequence whole.
pub(crate) async fn listed(
    blobs: &iroh_blobs::api::Store,
    content: HashAndFormat,
) -> Result<BTreeSet<Hash>> {
    let mut listed = BTreeSet::from([content.hash]);
    if content.format.is_hash_seq() {
        listed.extend(sequence(blobs, content.hash).await?);
    }
    Ok(listed)
}

/// Returns whether the store holds the blob `hash` whole.
///
/// # Errors
///
/// [`Error::Store`] if the store fails.
pub(crate) async fn complete(blobs: &iroh_blobs::api::Store, hash: Hash) -> Result<bool> {
    let status = blobs.blobs().status(hash).await?;
    Ok(matches!(status, BlobStatus::Complete { .. }))
}

/// Returns the hash sequence the store holds at `hash`.
///
/// # Errors
///
/// [`Error::Store`] if the store fails or the blob is no hash sequence.
pub(crate) async fn sequence(blobs: &iroh_blobs::api::Store, hash: Hash) -> Result<HashSeq> {
    let sequence = HashSeq::try_from(blobs.get_bytes(hash).await?);
    Ok(sequence.map_err(iroh_blobs::api::Error::other)?)
}

/// What ends a prefix in a tag, before a hash.
const SEPARATOR: u8 = b'/';

/// Returns the tag of the record of `prefix`'s consumer: the prefix and its separator.
fn record(prefix: &Prefix) -> Tag {
    Tag::from(format!("{prefix}/"))
}

/// Returns whether `tag` is the consumer's whose record is `record`: the record, or a tag below it
/// without another separator.
fn owned(record: &Tag, tag: &Tag) -> bool {
    let rest = tag.0.strip_prefix(record.0.as_ref());
    rest.is_some_and(|rest| !rest.contains(&SEPARATOR))
}

/// Returns whether `tag` names a record: a [`Prefix`] and its separator alone.
fn is_record(tag: &Tag) -> bool {
    std::str::from_utf8(&tag.0)
        .ok()
        .and_then(|name| name.strip_suffix(char::from(SEPARATOR)))
        .is_some_and(|prefix| prefix.parse::<Prefix>().is_ok())
}

/// Returns the record the blob `hash` holds.
async fn decode(blobs: &iroh_blobs::api::Store, hash: Hash) -> Result<Record> {
    let bytes = blobs.get_bytes(hash).await?;
    Record::decode(&bytes).map_err(Error::Record)
}
