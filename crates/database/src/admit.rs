//! What a batch must be: within the database's limits, and one its topic takes from its writer. The
//! kernel has admitted the call by the writer's connections before it arrives.

use schema::database::{BATCH, KEY, Put, VALUE};
use schema::declaration::takes;
use schema::{Principal, TopicName};

use crate::error::Error;

/// The most bytes of keys and values a batch holds: 16 MiB, which the store writes at once.
const BATCH_BYTES: usize = 16 << 20;

/// Why a batch is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Invalid {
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
    /// A removal has a file, which only an event with a value has.
    #[error("a removal has no file")]
    Removal,
}

/// Returns whether `by` may append `batch` to `topic`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a batch past a limit or a removal with a file, and
/// [`Error::Untaken`] for a key or value that the topic does not take from the writer ([`takes`]).
pub(crate) fn append<B>(by: &Principal, topic: &TopicName, batch: &[Put<B>]) -> Result<(), Error> {
    if batch.is_empty() || batch.len() > BATCH {
        return Err(Invalid::Puts.into());
    }
    let bytes: usize = (batch.iter())
        .map(|put| put.key.as_ref().map_or(0, String::len) + put.value.as_ref().map_or(0, Vec::len))
        .sum();
    if bytes > BATCH_BYTES {
        return Err(Invalid::Bytes.into());
    }
    for put in batch {
        if put.key.as_ref().is_some_and(|key| key.len() > KEY) {
            return Err(Invalid::Key.into());
        }
        if put.value.as_ref().is_some_and(|value| value.len() > VALUE) {
            return Err(Invalid::Value.into());
        }
        if put.value.is_none() && put.file.is_some() {
            return Err(Invalid::Removal.into());
        }
    }
    if !(batch.iter()).all(|put| takes(by, topic, put)) {
        let (topic, by) = (topic.clone(), by.clone());
        return Err(Error::Untaken { topic, by });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::kernel::Status;
    use schema::test::{CLOUD, GUEST, declaration, status};
    use schema::{Event as _, Name, Placement, Site, native};

    use super::*;

    const NOTES: TopicName = TopicName::from_static("test.notes.v1");

    /// Returns the put of `value` as the key `a`, with a file if `file` is not `None`.
    fn note(value: Option<Vec<u8>>, file: Option<()>) -> Put<()> {
        Put {
            key: Some("a".into()),
            value,
            file,
            expected: None,
        }
    }

    #[test]
    fn a_batch_is_refused_whole_past_its_limits_or_with_a_removals_file() {
        let valued = || note(Some(vec![1]), None);
        let long = Put {
            key: Some("k".repeat(KEY + 1)),
            ..valued()
        };
        let large = note(Some(vec![0; VALUE + 1]), None);
        let heavy = vec![note(Some(vec![0; VALUE]), None); BATCH_BYTES / VALUE + 1];
        for (batch, invalid) in [
            (vec![], Invalid::Puts),
            (vec![valued(); BATCH + 1], Invalid::Puts),
            (heavy, Invalid::Bytes),
            (vec![valued(), long], Invalid::Key),
            (vec![large], Invalid::Value),
            (vec![note(None, Some(()))], Invalid::Removal),
        ] {
            let refused = append(&Principal::Operator, &NOTES, &batch);
            assert_matches!(refused, Err(Error::Invalid(found)) if found == invalid);
        }
        let batch = [valued(), note(None, None)];
        assert_matches!(append(&Principal::Operator, &NOTES, &batch), Ok(()));
    }

    #[test]
    fn a_host_writes_only_its_own_status() {
        let kernel = |host: Name| {
            Principal::Component(Placement {
                component: native::KERNEL,
                site: Site::Host(host),
            })
        };
        let put = Put::<()>::set(&status(&declaration(), &GUEST));
        let batch = std::slice::from_ref(&put);
        assert_matches!(append(&kernel(GUEST), &Status::TOPIC, batch), Ok(()));
        assert_matches!(
            append(&kernel(CLOUD), &Status::TOPIC, batch),
            Err(Error::Untaken { topic, .. }) if topic == Status::TOPIC
        );
    }
}
