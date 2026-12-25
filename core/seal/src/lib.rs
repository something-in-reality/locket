//! Sealed files: age files whose header names their readers.
//!
//! An endpoint id says who somebody is, and a [`Recipient`] for whom a value is sealed: two public
//! halves of one [`Seed`]. Anybody seals to a host by its recipient, and only the host opens the
//! value, or who has the locket's key, to which every file is sealed.
//!
//! A recipient's stanza does not tell whose it is, so the header has one stanza more, `locket-reader`
//! with the [`Path`] of each reader. Other age tools ignore it, and open the file by an identity
//! ([`Seed::age_identity`]). Its MAC covers the names. It does not say who sealed the value.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use age_core::format::{FileKey, Stanza};
use identity::{Host, Level, Locket, Name, Path, Seed};
use zeroize::Zeroizing;

#[cfg(feature = "test-utils")]
mod once;

pub use age::pq::Recipient;

/// The type of the stanza that names the readers.
const READERS: &str = "locket-reader";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("`{0}` has no recipient")]
    Unknown(Name),
    #[error("invalid recipient `{text}`: {why}")]
    Recipient { text: String, why: &'static str },
    #[error("not an age file")]
    Invalid(#[source] age::DecryptError),
    #[error("a reader's name is invalid")]
    Reader(#[source] identity::Error),
    #[error("not sealed to `{0}`")]
    Unread(Path),
    #[error("failed to open")]
    Unopened(#[source] age::DecryptError),
}

/// Returns the recipient of `seed`: what is sealed to it, the seed opens.
#[must_use]
pub fn recipient<L: Level>(seed: &Seed<L>) -> Recipient {
    identity(seed).to_public()
}

fn identity<L: Level>(seed: &Seed<L>) -> age::pq::Identity {
    let identity = seed.age_identity().parse();
    identity.expect("a seed's age identity is one")
}

/// The recipients of a locket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipients {
    pub locket: Recipient,
    pub hosts: BTreeMap<Name, Recipient>,
}

impl Recipients {
    /// Returns the recipients that are written as `locket` and `hosts`.
    pub fn read<'a>(
        locket: &str,
        hosts: impl IntoIterator<Item = (&'a Name, &'a String)>,
    ) -> Result<Recipients, Error> {
        let read = |text: &str| {
            text.parse().map_err(|why| Error::Recipient {
                text: text.to_owned(),
                why,
            })
        };
        let hosts = hosts.into_iter();
        let hosts = hosts.map(|(name, text)| Ok((name.clone(), read(text)?)));
        Ok(Recipients {
            locket: read(locket)?,
            hosts: hosts.collect::<Result<_, Error>>()?,
        })
    }

    /// Returns `value` sealed to `readers` and to the locket's key.
    pub fn seal(&self, value: &[u8], readers: &BTreeSet<Path>) -> Result<Sealed, Error> {
        let hosts: BTreeSet<&Name> = readers.iter().map(|reader| &reader.host).collect();
        let recipient = |host: &Name| {
            let recipient = self.hosts.get(host);
            recipient.ok_or_else(|| Error::Unknown(host.clone()))
        };
        let hosts = hosts.into_iter().map(recipient);
        let recipients = std::iter::once(Ok(&self.locket)).chain(hosts);
        let named = Named {
            recipients: recipients.collect::<Result<_, _>>()?,
            readers,
        };
        let seal = || age::encrypt(&named, value).expect("recipients of one kind go together");
        #[cfg(not(feature = "test-utils"))]
        let bytes = seal();
        #[cfg(feature = "test-utils")]
        let bytes = once::sealed(&named, value, seal);
        Ok(Sealed {
            bytes,
            readers: readers.clone(),
        })
    }
}

/// Recipients and the stanza that names their readers.
struct Named<'a> {
    recipients: Vec<&'a Recipient>,
    readers: &'a BTreeSet<Path>,
}

impl age::Recipient for Named<'_> {
    fn wrap_file_key(
        &self,
        key: &FileKey,
    ) -> Result<(Vec<Stanza>, HashSet<String>), age::EncryptError> {
        let mut stanzas = vec![Stanza {
            tag: READERS.to_owned(),
            args: self.readers.iter().map(ToString::to_string).collect(),
            body: Vec::new(),
        }];
        let mut labels = HashSet::new();
        for recipient in &self.recipients {
            let (wrapped, of) = recipient.wrap_file_key(key)?;
            stanzas.extend(wrapped);
            labels.extend(of);
        }
        Ok((stanzas, labels))
    }
}

/// A sealed value: the bytes of an age file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    bytes: Vec<u8>,
    readers: BTreeSet<Path>,
}

impl Sealed {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the readers that the file names, which are none for a file of another tool. That the
    /// names are those it was sealed with is known once it opens.
    #[must_use]
    pub fn readers(&self) -> &BTreeSet<Path> {
        &self.readers
    }

    /// Returns the value.
    pub fn open(&self, locket: &Seed<Locket>) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.decrypt(locket)
    }

    /// Returns the value to `caller`, a place on the host with the seed `host`: that of a reader, or
    /// one above it.
    pub fn open_for(&self, host: &Seed<Host>, caller: &Path) -> Result<Zeroizing<Vec<u8>>, Error> {
        if !self.readers.iter().any(|reader| caller.contains(reader)) {
            return Err(Error::Unread(caller.clone()));
        }
        self.decrypt(host)
    }

    fn decrypt<L: Level>(&self, seed: &Seed<L>) -> Result<Zeroizing<Vec<u8>>, Error> {
        let opened = age::decrypt(&identity(seed), &self.bytes);
        opened.map(Zeroizing::new).map_err(Error::Unopened)
    }
}

impl TryFrom<Vec<u8>> for Sealed {
    type Error = Error;

    fn try_from(bytes: Vec<u8>) -> Result<Sealed, Error> {
        let names = Names::default();
        match age::decrypt(&names, &bytes) {
            Err(age::DecryptError::NoMatchingKeys) => {}
            Err(error) => return Err(Error::Invalid(error)),
            Ok(_) => unreachable!("the names open no file"),
        }
        let names = names.0.into_inner();
        let readers = names.iter().map(|name| name.parse());
        let readers = readers.collect::<Result<_, _>>().map_err(Error::Reader)?;
        Ok(Sealed { bytes, readers })
    }
}

/// The names in the header of a file that it is asked to open, which it never does.
#[derive(Default)]
struct Names(RefCell<Vec<String>>);

impl age::Identity for Names {
    fn unwrap_stanza(&self, stanza: &Stanza) -> Option<Result<FileKey, age::DecryptError>> {
        if stanza.tag == READERS {
            self.0.borrow_mut().extend(stanza.args.iter().cloned());
        }
        None
    }
}

#[cfg(test)]
mod tests;
