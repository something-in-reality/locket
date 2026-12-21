//! The requests between the instances of `database` on different hosts, on
//! `locket:database/peer`: each function's name, its values and its answer, and the way a
//! subscription's items travel as the bytes of a stream. They forward an author's operations to
//! the primary, and replicate the primary's events and bodies to its followers.
//!
//! A request's value is the postcard of its type here, and its answer's value the postcard of a
//! `Result` whose error is a [`Refusal`]. A body travels as a stream of the message, in the order
//! of the puts that carry one. A subscription's items travel as the frames of a stream
//! ([`net::framed`]), each a [`Delivery`], and a forwarded append's progress and answer as the
//! frames of another, each an [`Appending`]. A follower's stream of the primary's log is the
//! frames of a [`Delivery`] of [`Followed`].

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use kernel::Handle;
use net::Message;
use schema::database::{Hash, Item, Offset, Record};
use schema::declaration::Mode;
use schema::{Name, Principal, TopicName, Transient as _, interface};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::admit::Invalid;
use crate::error::{Error, Result, Unanswered};
use crate::store::{Appended, Epoch};

/// The requests of `locket:database/peer` an instance sends through its kernel.
pub(crate) trait Peers {
    /// Sends `message`, the values of the request `function`, to the instance on `host`, and
    /// returns the response.
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>>;
}

impl Peers for Handle {
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let (kernel, host) = (self.clone(), host.clone());
        Box::pin(async move {
            let peer = &interface::database::PEER;
            kernel.send(&host, peer, function, message).await
        })
    }
}

/// The functions of `locket:database/peer` between members. An author's operation is forwarded
/// to the primary as the function of `locket:database/database` it is ([`Forwarded`]).
pub(crate) mod function {
    /// The events after an offset, then each batch appended, to a follower from the primary.
    pub(crate) const FOLLOW: &str = "follow";
    /// A body by its hash, to a follower from the primary.
    pub(crate) const FETCH: &str = "fetch";
    /// The offset of the last event a follower holds, to the primary.
    pub(crate) const OFFSET: &str = "offset";
}

/// An author's operation, forwarded to the primary: the request `R` of `locket:database/database`
/// and its author. An append's bodies are the message's streams, in the order of the puts that
/// carry one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Forwarded<R> {
    pub(crate) author: Principal,
    pub(crate) request: R,
}

/// A follower's request for the events after `after`, its last offset, where `epoch` is the
/// epoch of `after`, or `None` before every event. The stream ends at once with
/// [`Error::Behind`] if the primary's last offset is before `after`, and with
/// [`Error::Diverged`] if the primary's epoch at `after` is another.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Follow {
    pub(crate) after: Offset,
    pub(crate) epoch: Option<Epoch>,
}

/// What the primary sends a follower: each event of its log after the follower's offset, and
/// after each page a bookmark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Followed {
    /// An event, at its offset.
    Event(Record),
    /// The end of a page: the offset the primary's log reaches, and each epoch that begins after
    /// the previous bookmark and at or before `upto`, at its first offset.
    Bookmark {
        upto: Offset,
        epochs: Vec<(Offset, Epoch)>,
    },
}

/// What a subscription's stream carries, or a follower's of [`Followed`]: each item, then how
/// it ended.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Delivery<T = Item> {
    Item(T),
    End(Refusal),
}

/// What a forwarded append's stream carries: a mark as each part of its bodies is stored, then
/// its answer.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Appending {
    Stored,
    Answer(Answer<Appended>),
}

/// Why an instance refused a request, as one instance tells another: the failure, judged by the
/// declaration of `serial`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Refusal {
    pub(crate) serial: u64,
    pub(crate) failure: Failure,
}

/// A failure, as one instance tells another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Failure {
    Denied {
        author: Principal,
        topic: TopicName,
        how: Mode,
    },
    Invalid(Invalid),
    Unnamed(Hash),
    Body(schema::Error),
    /// The follower's last offset is after the primary's.
    Behind {
        follower: Name,
        offset: Offset,
        primary: Offset,
    },
    /// The follower's epoch at this offset differs from the primary's.
    Diverged(Offset),
    /// Any other failure: its report, as `retry` where it is transient and `reject` otherwise.
    Other(schema::Error),
}

impl Refusal {
    /// Returns `error` as a refusal by the declaration of `serial`.
    pub(crate) fn of(error: &Error, serial: u64) -> Refusal {
        let failure = match error {
            Error::Denied { author, topic, how } => Failure::Denied {
                author: author.clone(),
                topic: topic.clone(),
                how: *how,
            },
            Error::Invalid(invalid) => Failure::Invalid(*invalid),
            Error::Unnamed(hash) => Failure::Unnamed(*hash),
            Error::Body(error) => Failure::Body(error.clone()),
            Error::Behind {
                follower,
                offset,
                primary,
            } => Failure::Behind {
                follower: follower.clone(),
                offset: *offset,
                primary: *primary,
            },
            Error::Diverged { offset } => Failure::Diverged(*offset),
            Error::Rejected(error) => Failure::Other(error.clone()),
            error => {
                let report = schema::Report::new(error).to_string();
                Failure::Other(if error.is_transient() {
                    schema::Error::Retry(report)
                } else {
                    schema::Error::Reject(report)
                })
            }
        };
        Refusal { serial, failure }
    }

    /// Returns the refusal as the instance holding the declaration of `serial` returns it: a
    /// refusal for good by an older declaration may not hold by its own, so the operation may be
    /// asked again.
    pub(crate) fn error(self, serial: Option<u64>) -> Error {
        let error = match self.failure {
            Failure::Denied { author, topic, how } => Error::Denied { author, topic, how },
            Failure::Invalid(invalid) => Error::Invalid(invalid),
            Failure::Unnamed(hash) => Error::Unnamed(hash),
            Failure::Body(error) => Error::Body(error),
            Failure::Behind {
                follower,
                offset,
                primary,
            } => Error::Behind {
                follower,
                offset,
                primary,
            },
            Failure::Diverged(offset) => Error::Diverged { offset },
            Failure::Other(error) => Error::sent(error),
        };
        if serial.is_some_and(|serial| serial > self.serial) && !error.is_transient() {
            Error::unavailable(Unanswered::Older(self.serial))
        } else {
            error
        }
    }
}

/// The answer to a request, as its message's value carries it.
pub(crate) type Answer<T> = std::result::Result<T, Refusal>;

/// Returns the message of `value` and `streams`.
pub(crate) fn message<T: Serialize>(
    value: &T,
    streams: Vec<BoxStream<'static, schema::Result<Bytes>>>,
) -> Message {
    Message {
        value: schema::encode(value),
        streams,
    }
}

/// Returns the value of `message` as a `T`, and its streams.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if the value is not the postcard of a `T`.
pub(crate) fn value<T: DeserializeOwned>(
    message: Message,
) -> schema::Result<(T, Vec<BoxStream<'static, schema::Result<Bytes>>>)> {
    let value = schema::decode(&message.value)?;
    Ok((value, message.streams))
}

/// Returns the answer a response carries, as the instance holding the declaration of `serial`
/// returns it, and the response's streams.
///
/// # Errors
///
/// Returns the refusal; [`Error::Unavailable`] where the kernel did not deliver the request, or
/// the instance did not answer; and [`Error::Rejected`] for a request refused for good, before
/// it was handled, or an answer that does not decode.
pub(crate) fn answer<T: DeserializeOwned>(
    response: schema::Result<Message>,
    serial: Option<u64>,
) -> Result<(T, Vec<BoxStream<'static, schema::Result<Bytes>>>)> {
    let (answer, streams) = response.and_then(value::<Answer<T>>).map_err(Error::sent)?;
    Ok((answer.map_err(|refusal| refusal.error(serial))?, streams))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_for_good_by_an_older_declaration_is_answered_again() {
        let denied = Refusal {
            serial: 3,
            failure: Failure::Unnamed(Hash::of(b"body")),
        };
        assert!(matches!(
            denied.clone().error(Some(4)),
            Error::Unavailable(_)
        ));
        assert!(matches!(denied.clone().error(Some(3)), Error::Unnamed(_)));
        assert!(matches!(denied.error(None), Error::Unnamed(_)));
    }

    #[test]
    fn a_forwarded_refusal_keeps_whether_it_is_transient() {
        let corrupt = Error::Bucket {
            url: "s3://bucket".to_owned(),
            source: None,
        };
        let refused = Refusal::of(&corrupt, 3).error(Some(3));
        assert!(matches!(refused, Error::Rejected(_)));
        let unanswered = Refusal::of(&Error::unavailable(Unanswered::Older(2)), 3);
        assert!(matches!(unanswered.error(Some(3)), Error::Unavailable(_)));
    }

    #[test]
    fn a_request_refused_before_it_is_handled_keeps_whether_it_is_transient() {
        let rejected = answer::<()>(Err(schema::Error::Reject("denied".to_owned())), Some(3));
        assert!(matches!(rejected, Err(Error::Rejected(_))));
        let retried = answer::<()>(Err(schema::Error::Retry("busy".to_owned())), Some(3));
        assert!(matches!(retried, Err(Error::Unavailable(_))));
    }

    /// Returns the postcard of `value` in hexadecimal.
    fn bytes<T: Serialize>(value: &T) -> String {
        let encoded = schema::encode(value);
        encoded.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn each_request_and_answer_between_instances_keeps_its_bytes() {
        use schema::database::{Append, Body, Conflict, Expected, Put, Read, Start, Subscribe};
        use schema::{Placement, Site};

        let topic = TopicName::from_static("locket.status.v5");
        let hash = Hash::of(b"body");
        let author = Principal::Component(Placement {
            component: Name::from_static("nixos"),
            site: Site::Host(Name::from_static("cloud")),
        });
        let offset = Offset::ZERO.next().next();
        let record = Record {
            topic: topic.clone(),
            offset,
            key: Some("cloud".to_owned()),
            value: Some(vec![1, 2]),
            body: Some(Body { hash, size: 4 }),
            author: author.clone(),
            time: 1_767_225_600_000,
        };
        let put = Put {
            topic: topic.clone(),
            key: Some("cloud".to_owned()),
            value: Some(vec![1, 2]),
            body: Some(()),
            expected: Some(Expected::Newest(offset)),
        };
        let refused = |failure| Answer::<()>::Err(Refusal { serial: 3, failure });
        let failures = [
            Failure::Denied {
                author: Principal::Operator,
                topic: topic.clone(),
                how: Mode::Write,
            },
            Failure::Invalid(Invalid::Key),
            Failure::Unnamed(hash),
            Failure::Body(schema::Error::Retry("stalled".to_owned())),
            Failure::Behind {
                follower: Name::from_static("guest"),
                offset: offset.next(),
                primary: offset,
            },
            Failure::Diverged(offset),
            Failure::Other(schema::Error::Reject("denied".to_owned())),
        ];
        let mut pinned = vec![
            (
                "follow",
                bytes(&Follow {
                    after: offset,
                    epoch: Some(Epoch(3)),
                }),
            ),
            ("fetch", bytes(&hash)),
            ("offset", bytes(&())),
            (
                "append",
                bytes(&Forwarded {
                    author: author.clone(),
                    request: Append { batch: vec![put] },
                }),
            ),
            (
                "subscribe",
                bytes(&Forwarded {
                    author: Principal::Operator,
                    request: Subscribe {
                        topic: topic.to_string(),
                        key: Some("cloud".to_owned()),
                        start: Start::After(offset),
                    },
                }),
            ),
            (
                "read",
                bytes(&Forwarded {
                    author,
                    request: Read { hash },
                }),
            ),
            ("answer", bytes(&Answer::Ok(()))),
            ("answer offset", bytes(&Answer::Ok(offset))),
            (
                "delivery item",
                bytes(&Delivery::<Item>::Item(Item::Event(record.clone()))),
            ),
            (
                "delivery bookmark",
                bytes(&Delivery::<Item>::Item(Item::Bookmark(offset))),
            ),
            (
                "followed event",
                bytes(&Delivery::Item(Followed::Event(record))),
            ),
            (
                "followed bookmark",
                bytes(&Delivery::Item(Followed::Bookmark {
                    upto: offset,
                    epochs: vec![(offset, Epoch(3))],
                })),
            ),
            (
                "delivery end",
                bytes(&Delivery::<Item>::End(Refusal {
                    serial: 3,
                    failure: Failure::Diverged(offset),
                })),
            ),
            ("appending stored", bytes(&Appending::Stored)),
            (
                "appending appended",
                bytes(&Appending::Answer(Ok(Ok(offset)))),
            ),
            (
                "appending conflict",
                bytes(&Appending::Answer(Ok(Err(Conflict {
                    index: 1,
                    newest: Some(offset),
                })))),
            ),
        ];
        pinned.extend(failures.map(|failure| ("refusal", bytes(&refused(failure)))));
        let pinned: String = pinned
            .iter()
            .map(|(what, bytes)| format!("{what} [{bytes}]\n"))
            .collect();
        expect_test::expect![[r#"
            follow [020103]
            fetch [0be9c598ae63835518e7fb422dc3027f452d75f3dbdb94c90d843298b1180ad9]
            offset []
            append [00056e69786f730005636c6f756401106c6f636b65742e7374617475732e76350105636c6f75640102010201010102]
            subscribe [01106c6f636b65742e7374617475732e76350105636c6f75640202]
            read [00056e69786f730005636c6f75640be9c598ae63835518e7fb422dc3027f452d75f3dbdb94c90d843298b1180ad9]
            answer [00]
            answer offset [0002]
            delivery item [0000106c6f636b65742e7374617475732e7635020105636c6f756401020102010be9c598ae63835518e7fb422dc3027f452d75f3dbdb94c90d843298b1180ad90400056e69786f730005636c6f756480d0eab6b733]
            delivery bookmark [000102]
            followed event [0000106c6f636b65742e7374617475732e7635020105636c6f756401020102010be9c598ae63835518e7fb422dc3027f452d75f3dbdb94c90d843298b1180ad90400056e69786f730005636c6f756480d0eab6b733]
            followed bookmark [000102010203]
            delivery end [01030502]
            appending stored [00]
            appending appended [01000002]
            appending conflict [010001010102]
            refusal [01030001106c6f636b65742e7374617475732e763501]
            refusal [01030102]
            refusal [0103020be9c598ae63835518e7fb422dc3027f452d75f3dbdb94c90d843298b1180ad9]
            refusal [01030300077374616c6c6564]
            refusal [0103040567756573740302]
            refusal [01030502]
            refusal [010306010664656e696564]
        "#]].assert_eq(&pinned);
    }
}
