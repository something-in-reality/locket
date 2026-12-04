//! [`Content`], the value of an entry that names a blob, and [`Kept`], what the log names for a
//! store to keep.

use std::collections::BTreeMap;

use identity::{EndpointId, Format};
use iroh_blobs::api::Tag;
use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
use log::{Entry, Record, Topic};
use serde::{Deserialize, Serialize};
use tracing::debug;

/// The name of a topic's path that makes its entries name blobs: `<prefix>/blobs/<name>`.
pub const SEGMENT: &str = "blobs";

/// What separates a name's topic from its key in a store's tag. No topic holds it.
const SEPARATOR: char = ':';

/// A blob or a hash sequence, as an entry's value names it: a hash and its format.
///
/// # Examples
///
/// ```
/// use blob::Content;
/// use identity::Format;
/// use iroh_blobs::{Hash, HashAndFormat};
///
/// let content = Content::from(HashAndFormat::hash_seq(Hash::from_bytes([7; 32])));
/// assert_eq!(Content::decode(&content.encode())?, content);
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Content {
    /// The hash of the blob, or of the hash sequence.
    pub hash: Hash,
    /// Whether the hash is of a blob or of a hash sequence and every blob it lists.
    pub format: BlobFormat,
}

impl Format for Content {
    const NAME: &'static str = "a blob's content";
}

impl From<HashAndFormat> for Content {
    fn from(content: HashAndFormat) -> Self {
        Content {
            hash: content.hash,
            format: content.format,
        }
    }
}

impl From<Hash> for Content {
    /// Returns the content of the blob `hash`.
    fn from(hash: Hash) -> Self {
        HashAndFormat::raw(hash).into()
    }
}

impl From<Content> for HashAndFormat {
    fn from(content: Content) -> Self {
        HashAndFormat {
            hash: content.hash,
            format: content.format,
        }
    }
}

/// What the log names for a store host to keep: each name's [`Content`], and the principal that
/// provides it.
///
/// A name is a key of a topic. An entry names a blob where its topic has the segment
/// [`SEGMENT`] and its value is a [`Content`]: the key's newest entry names the key's content,
/// provided by its author ([`Kept::insert_record`]). The core's records name what the core keeps
/// under the core's topics ([`Kept::insert`]). A store keeps exactly what one `Kept` names
/// ([`Store::keep`](crate::Store::keep)).
///
/// # Examples
///
/// ```
/// use blob::{Content, Kept};
/// use identity::Format;
/// use iroh_blobs::Hash;
/// use log::{Entry, Offset, Record};
///
/// # let author: identity::EndpointId = iroh::SecretKey::from_bytes(&[1; 32]).public();
/// let photo = Content::from(Hash::new(b"a photo"));
/// let entry = Entry { key: "one".into(), value: Some(photo.encode().into()) };
/// let record = Record { offset: Offset::default(), time: Default::default(), author, payload: entry.encode() };
/// let mut kept = Kept::default();
/// kept.insert_record(&"site/blobs/photos".parse()?, &record);
/// assert_eq!(kept.contents().collect::<Vec<_>>(), [(photo, author)]);
/// kept.insert_record(&"site/notes".parse()?, &record);
/// assert_eq!(kept.len(), 1);
/// # Ok::<(), log::Error>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept(BTreeMap<(Topic, String), (Content, EndpointId)>);

impl Kept {
    /// Names `content`, provided by `provider`, by `key` of `topic`, in place of what the name
    /// named.
    pub fn insert(
        &mut self,
        topic: Topic,
        key: impl Into<String>,
        content: impl Into<Content>,
        provider: EndpointId,
    ) {
        self.0
            .insert((topic, key.into()), (content.into(), provider));
    }

    /// Removes the name `key` of `topic`.
    pub fn remove(&mut self, topic: &Topic, key: &str) {
        self.0.remove(&(topic.clone(), key.to_owned()));
    }

    /// Folds in `record`, a record of `topic`: an [`Entry`] of a topic with the segment
    /// [`SEGMENT`] names its value's [`Content`] by its key, provided by its author, and its
    /// removal, or a value that is no content, removes the name. A record of any other topic, or
    /// that is no entry, changes nothing.
    pub fn insert_record(&mut self, topic: &Topic, record: &Record<Vec<u8>>) {
        if !topic.names().any(|name| name == SEGMENT) {
            return;
        }
        let Ok(Entry { key, value }) = Entry::decode(&record.payload) else {
            debug!(%topic, offset = %record.offset, "record names no blob");
            return;
        };
        match value.as_deref().map(Content::decode) {
            Some(Ok(content)) => self.insert(topic.clone(), key, content, record.author),
            Some(Err(_)) | None => self.remove(topic, &key),
        }
    }

    /// Moves every name of `other` into this one, in place of what each named here.
    pub fn append(&mut self, other: &mut Kept) {
        self.0.append(&mut other.0);
    }

    /// Returns the content `key` of `topic` names.
    #[must_use]
    pub fn get(&self, topic: &Topic, key: &str) -> Option<Content> {
        let named = self.0.get(&(topic.clone(), key.to_owned()));
        named.map(|(content, _)| *content)
    }

    /// Returns each named content and its provider, in the order of the names.
    pub fn contents(&self) -> impl Iterator<Item = (Content, EndpointId)> + '_ {
        self.0.values().copied()
    }

    /// Returns the number of names.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns whether nothing is named.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the store's tag of each name and its content: `<topic>:<key>`.
    pub(crate) fn tags(&self) -> BTreeMap<Tag, HashAndFormat> {
        let tags = self.0.iter().map(|((topic, key), (content, _))| {
            let tag = Tag::from(format!("{topic}{SEPARATOR}{key}"));
            (tag, HashAndFormat::from(*content))
        });
        tags.collect()
    }
}
