//! Admission: whether a declaration lets an author append a batch, subscribe to a topic, or read
//! a body. Each decision is a pure function of the declaration and the request.

use std::collections::BTreeSet;

use schema::database::{BATCH, Hash, KEY, Put, VALUE};
use schema::declaration::{Declaration, Mode};
use schema::{Principal, TopicName};

use crate::error::{Error, Result};

/// The most bytes of keys and values a batch holds: 16 MiB, which the store writes at once.
const BATCH_BYTES: usize = 16 << 20;

/// Returns whether `declaration` lets `author` append `batch`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for an empty batch, a batch of more than [`BATCH`] puts, a key of
/// more than [`KEY`] bytes, a value of more than [`VALUE`] bytes, a batch of more than
/// [`BATCH_BYTES`] of keys and values, and a removal with a body; and
/// [`Error::Denied`] for a put to a topic the author may not write, or of a key or value the
/// topic's event type does not let it write.
pub(crate) fn append<B>(
    declaration: &Declaration,
    author: &Principal,
    batch: &[Put<B>],
) -> Result<()> {
    if batch.is_empty() || batch.len() > BATCH {
        return Err(Error::Invalid(format!("a batch holds 1 to {BATCH} puts")));
    }
    let bytes: usize = (batch.iter())
        .map(|put| put.key.as_ref().map_or(0, String::len) + put.value.as_ref().map_or(0, Vec::len))
        .sum();
    if bytes > BATCH_BYTES {
        return Err(Error::Invalid(format!(
            "a batch holds at most {BATCH_BYTES} bytes"
        )));
    }
    for put in batch {
        if put.key.as_ref().is_some_and(|key| key.len() > KEY) {
            return Err(Error::Invalid(format!("a key is at most {KEY} bytes")));
        }
        if put.value.as_ref().is_some_and(|value| value.len() > VALUE) {
            return Err(Error::Invalid(format!("a value is at most {VALUE} bytes")));
        }
        if put.value.is_none() && put.body.is_some() {
            return Err(Error::Invalid("a removal has no body".into()));
        }
        let denied = || Error::Denied {
            author: author.clone(),
            topic: put.topic.clone(),
            how: Mode::Write,
        };
        if !declaration.grants(author, &put.topic, Mode::Write) || !declaration.writes(author, put)
        {
            return Err(denied());
        }
    }
    Ok(())
}

/// Returns whether `declaration` lets `author` subscribe to `topic`.
///
/// # Errors
///
/// Returns [`Error::Denied`] if the author may not read the topic, and [`Error::Invalid`] for a
/// key of more than [`KEY`] bytes.
pub(crate) fn subscribe(
    declaration: &Declaration,
    author: &Principal,
    topic: &TopicName,
    key: Option<&str>,
) -> Result<()> {
    if key.is_some_and(|key| key.len() > KEY) {
        return Err(Error::Invalid(format!("a key is at most {KEY} bytes")));
    }
    if !declaration.grants(author, topic, Mode::Read) {
        return Err(Error::Denied {
            author: author.clone(),
            topic: topic.clone(),
            how: Mode::Read,
        });
    }
    Ok(())
}

/// Returns whether `declaration` lets `author` read the body `hash`, which retained events of
/// `naming` name.
///
/// # Errors
///
/// Returns [`Error::Unnamed`] if the author may read none of the topics.
pub(crate) fn read(
    declaration: &Declaration,
    author: &Principal,
    hash: &Hash,
    naming: &BTreeSet<TopicName>,
) -> Result<()> {
    let readable = naming
        .iter()
        .any(|topic| declaration.grants(author, topic, Mode::Read));
    if readable {
        Ok(())
    } else {
        Err(Error::Unnamed(*hash))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use schema::database::Body;
    use schema::kernel::Status;
    use schema::test::{CLOUD, GUEST, SITE, declaration, status};
    use schema::{Event as _, Placement};

    use super::*;

    const NOTES: TopicName = TopicName::from_static("test.notes.v1");

    /// Returns the canonical declaration in which `site` may read [`NOTES`].
    fn granted() -> Declaration {
        let mut declaration = declaration();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.grants.topics = BTreeMap::from([(NOTES, Mode::Read)]);
        declaration
    }

    fn site() -> Principal {
        Principal::Component(Placement {
            component: SITE,
            host: CLOUD,
        })
    }

    fn note(value: Option<Vec<u8>>, body: Option<()>) -> Put<()> {
        Put {
            topic: NOTES,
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
        for batch in [
            vec![],
            many,
            vec![valued(), long],
            vec![large],
            vec![removal],
        ] {
            let refused = append(&declaration, operator, &batch);
            assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
        }
        assert!(append(&declaration, operator, &[valued(), note(None, None)]).is_ok());
    }

    #[test]
    fn a_reader_may_not_write_and_a_host_writes_only_its_own_status() {
        let declaration = granted();
        let refused = append(&declaration, &site(), &[note(Some(vec![1]), None)]);
        assert!(matches!(
            refused,
            Err(Error::Denied {
                how: Mode::Write,
                ..
            })
        ));
        assert!(subscribe(&declaration, &site(), &NOTES, None).is_ok());
        let kernel = |host| {
            Principal::Component(Placement {
                component: schema::Name::from_static(schema::native::KERNEL),
                host,
            })
        };
        let guest = status(&declaration, &GUEST);
        let put = Put::<()>::set(&guest);
        assert!(append(&declaration, &kernel(GUEST), std::slice::from_ref(&put)).is_ok());
        let refused = append(&declaration, &kernel(CLOUD), &[put]);
        assert!(matches!(refused, Err(Error::Denied { topic, .. }) if topic == Status::TOPIC));
    }

    #[test]
    fn a_body_is_read_through_any_topic_that_names_it() {
        let declaration = granted();
        let body = Body {
            hash: Hash::of(b"body"),
            size: 4,
        };
        let other = TopicName::from_static("test.other.v1");
        let unread = BTreeSet::from([other.clone()]);
        let refused = read(&declaration, &site(), &body.hash, &unread);
        assert!(matches!(refused, Err(Error::Unnamed(hash)) if hash == body.hash));
        let named = BTreeSet::from([other, NOTES]);
        assert!(read(&declaration, &site(), &body.hash, &named).is_ok());
    }
}
