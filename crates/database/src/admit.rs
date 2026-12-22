//! Admission: whether a declaration lets an author append a batch, subscribe to a topic, or read
//! a body. Each decision is a pure function of the declaration and the request.

use std::collections::BTreeSet;

use schema::database::{BATCH, Hash, KEY, Put, VALUE};
use schema::declaration::{Declaration, Mode};
use schema::{Principal, TopicName};
use serde::{Deserialize, Serialize};

use crate::error::{Refused, Result};

/// The most bytes of keys and values a batch holds: 16 MiB, which the store writes at once.
const BATCH_BYTES: usize = 16 << 20;

/// Why a batch or a subscription is invalid: past one of the database's limits, or a removal
/// with a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub enum Invalid {
    /// The batch is empty, or holds more than [`BATCH`] puts.
    #[error("a batch holds 1 to {BATCH} puts")]
    Puts,
    /// The batch holds more than 16 MiB of keys and values.
    #[error("a batch holds at most {BATCH_BYTES} bytes of keys and values")]
    Bytes,
    /// A key is longer than [`KEY`] bytes.
    #[error("a key is at most {KEY} bytes")]
    Key,
    /// A value is longer than [`VALUE`] bytes.
    #[error("a value is at most {VALUE} bytes")]
    Value,
    /// A removal has a body, which only an event with a value has.
    #[error("a removal has no body")]
    Removal,
}

/// Returns whether `declaration` lets `author` append `batch` to `topic`.
///
/// # Errors
///
/// Returns [`Refused::Invalid`] for a batch past a limit or a removal with a body ([`Invalid`]); and
/// [`Refused::Denied`] for a topic the author may not write, or a put of a key or value the topic's
/// event type does not let it write.
pub(crate) fn append<B>(
    declaration: &Declaration,
    author: &Principal,
    topic: &TopicName,
    batch: &[Put<B>],
) -> Result<()> {
    if batch.is_empty() || batch.len() > BATCH {
        return Err(Refused::Invalid(Invalid::Puts).into());
    }
    let bytes: usize = (batch.iter())
        .map(|put| put.key.as_ref().map_or(0, String::len) + put.value.as_ref().map_or(0, Vec::len))
        .sum();
    if bytes > BATCH_BYTES {
        return Err(Refused::Invalid(Invalid::Bytes).into());
    }
    for put in batch {
        if put.key.as_ref().is_some_and(|key| key.len() > KEY) {
            return Err(Refused::Invalid(Invalid::Key).into());
        }
        if put.value.as_ref().is_some_and(|value| value.len() > VALUE) {
            return Err(Refused::Invalid(Invalid::Value).into());
        }
        if put.value.is_none() && put.body.is_some() {
            return Err(Refused::Invalid(Invalid::Removal).into());
        }
    }
    let written = (batch.iter()).all(|put| declaration.writes(author, topic, put));
    if !written || !declaration.grants(author, topic, Mode::Write) {
        return Err(Refused::Denied {
            author: author.clone(),
            topic: topic.clone(),
            how: Mode::Write,
        }
        .into());
    }
    Ok(())
}

/// Returns whether `declaration` lets `author` subscribe to `topic`.
///
/// # Errors
///
/// Returns [`Refused::Denied`] if the author may not read the topic, and [`Refused::Invalid`] for a
/// key of more than [`KEY`] bytes.
pub(crate) fn subscribe(
    declaration: &Declaration,
    author: &Principal,
    topic: &TopicName,
    key: Option<&str>,
) -> Result<()> {
    if key.is_some_and(|key| key.len() > KEY) {
        return Err(Refused::Invalid(Invalid::Key).into());
    }
    if !declaration.grants(author, topic, Mode::Read) {
        return Err(Refused::Denied {
            author: author.clone(),
            topic: topic.clone(),
            how: Mode::Read,
        }
        .into());
    }
    Ok(())
}

/// Returns whether `declaration` lets `author` read, as a body of `topic`, the body `hash`, which
/// retained events of `naming` name.
///
/// # Errors
///
/// Returns [`Refused::Unnamed`] if the author may not read the topic, or no event of it names the
/// body.
pub(crate) fn read(
    declaration: &Declaration,
    author: &Principal,
    topic: &TopicName,
    hash: &Hash,
    naming: &BTreeSet<TopicName>,
) -> Result<()> {
    if naming.contains(topic) && declaration.grants(author, topic, Mode::Read) {
        Ok(())
    } else {
        Err(Refused::Unnamed(*hash).into())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use schema::database::Body;
    use schema::kernel::Status;
    use schema::test::{CLOUD, GUEST, SITE, declaration, status};
    use schema::{Event as _, Placement, Site};

    use super::*;
    use crate::error::Error;

    const NOTES: TopicName = TopicName::from_static("test.notes.v1");

    /// Returns the canonical declaration in which `site` may read [`NOTES`].
    fn granted() -> Declaration {
        let mut declaration = declaration();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.instance.grants.topics = BTreeMap::from([(NOTES, Mode::Read)]);
        declaration
    }

    fn site() -> Principal {
        Principal::Component(Placement {
            component: SITE,
            site: Site::Host(CLOUD),
        })
    }

    fn note(value: Option<Vec<u8>>, body: Option<()>) -> Put<()> {
        Put {
            key: Some("a".into()),
            value,
            body,
            expected: None,
        }
    }

    #[test]
    fn a_batch_is_refused_whole_past_its_limits_or_with_a_removals_body() {
        let operator = &Principal::Operator;
        let declaration = declaration();
        let valued = || note(Some(vec![1]), None);
        let long = Put {
            key: Some("k".repeat(KEY + 1)),
            ..valued()
        };
        let large = note(Some(vec![0; VALUE + 1]), None);
        let removal = note(None, Some(()));
        let many = vec![valued(); BATCH + 1];
        let heavy = vec![note(Some(vec![0; VALUE]), None); BATCH_BYTES / VALUE + 1];
        for (batch, invalid) in [
            (vec![], Invalid::Puts),
            (many, Invalid::Puts),
            (heavy, Invalid::Bytes),
            (vec![valued(), long], Invalid::Key),
            (vec![large], Invalid::Value),
            (vec![removal], Invalid::Removal),
        ] {
            let refused = append(&declaration, operator, &NOTES, &batch);
            assert!(
                matches!(refused, Err(Error::Refused(Refused::Invalid(found))) if found == invalid),
                "{refused:?}"
            );
        }
        assert!(
            append(
                &declaration,
                operator,
                &NOTES,
                &[valued(), note(None, None)]
            )
            .is_ok()
        );
    }

    #[test]
    fn a_reader_may_not_write_and_a_host_writes_only_its_own_status() {
        let declaration = granted();
        let refused = append(&declaration, &site(), &NOTES, &[note(Some(vec![1]), None)]);
        assert!(matches!(
            refused,
            Err(Error::Refused(Refused::Denied {
                how: Mode::Write,
                ..
            }))
        ));
        assert!(subscribe(&declaration, &site(), &NOTES, None).is_ok());
        let kernel = |host| {
            Principal::Component(Placement {
                component: schema::native::KERNEL,
                site: Site::Host(host),
            })
        };
        let guest = status(&declaration, &GUEST);
        let put = Put::<()>::set(&guest);
        assert!(
            append(
                &declaration,
                &kernel(GUEST),
                &Status::TOPIC,
                std::slice::from_ref(&put)
            )
            .is_ok()
        );
        let refused = append(&declaration, &kernel(CLOUD), &Status::TOPIC, &[put]);
        assert!(
            matches!(refused, Err(Error::Refused(Refused::Denied { topic, .. })) if topic == Status::TOPIC)
        );
    }

    #[test]
    fn a_body_is_read_through_a_topic_that_names_it() {
        let declaration = granted();
        let body = Body {
            hash: Hash::of(b"body"),
            size: 4,
        };
        let other = TopicName::from_static("test.other.v1");
        let unread = BTreeSet::from([other.clone()]);
        let named = BTreeSet::from([other.clone(), NOTES]);
        for (topic, naming) in [(&NOTES, &unread), (&other, &named)] {
            let refused = read(&declaration, &site(), topic, &body.hash, naming);
            assert!(
                matches!(refused, Err(Error::Refused(Refused::Unnamed(hash))) if hash == body.hash)
            );
        }
        assert!(read(&declaration, &site(), &NOTES, &body.hash, &named).is_ok());
    }
}
