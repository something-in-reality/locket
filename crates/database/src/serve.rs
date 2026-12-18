//! The requests an instance answers. Those of `locket:database/peer`, and who may send each:
//! `append`, `subscribe` and `read` from any host's `database`, for an author on its own host, or
//! from the operator, for the operator, to the primary; `follow` and `fetch` from a follower's
//! `database`, to the primary; and `offset` from the primary's `database`, to a follower. Those
//! of `locket:database/database` ([`operation`]), each the operation of the principal that sent it.

use std::sync::Arc;

use futures::StreamExt as _;
use schema::Request as _;
use schema::database::{Append, Database as _, Read, Subscribe};
use schema::{Error as Refused, Name, Principal, TopicName, native};
use serde::Serialize;

use crate::client::{Client, Items};
use crate::error::Result;
use crate::member::{Member, Role};
use crate::peer::{self, Answer, Delivery, Refusal, function};
use crate::{Message, Shared};

/// Handles `message`, the values of the request `function`, which `from` sent.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `from` may not send it or it does not decode, and
/// [`schema::Error::Retry`] if this instance is not the member it is meant for.
pub(crate) async fn handle(
    shared: &Arc<Shared>,
    from: &Principal,
    function: &str,
    message: Message,
) -> schema::Result<Message> {
    let speaker = speaker(from)?;
    let declaration = shared.declaration();
    let serial = declaration
        .as_ref()
        .map_or(0, |declaration| declaration.serial);
    let member = shared.member();
    let primary = || -> schema::Result<Arc<Member>> {
        let primary = member.clone().filter(|member| member.role == Role::Primary);
        primary.ok_or_else(|| Refused::Retry("`database` here is not the primary".into()))
    };
    let declared = |role: Role| -> schema::Result<()> {
        let host = speaker
            .as_ref()
            .ok_or_else(|| refused("the operator is not a member"))?;
        let declared = declaration.as_deref();
        if declared.and_then(|declaration| Role::of(declaration, Some(host))) == Some(role) {
            Ok(())
        } else {
            Err(refused(&format!("`{host}` is not the database's {role:?}")))
        }
    };
    match function {
        function::FOLLOW => {
            declared(Role::Follower)?;
            let member = primary()?;
            let (follow, _) = peer::value::<peer::Follow>(message)?;
            Ok(delivered(
                Ok(member.follow(follow.after, follow.at)),
                serial,
            ))
        }
        function::FETCH => {
            declared(Role::Follower)?;
            let member = primary()?;
            let (hash, _) = peer::value(message)?;
            Ok(streamed(member.give(hash).await, serial))
        }
        function::OFFSET => {
            declared(Role::Primary)?;
            let member = member.ok_or_else(|| Refused::Retry("no store here".into()))?;
            Ok(answered(Ok(member.store.offset()), serial))
        }
        function::APPEND => {
            let (append, streams) = peer::value::<peer::Append>(message)?;
            spoken(&speaker, &append.author)?;
            let member = primary()?;
            let mut streams = streams.into_iter();
            let mut missing = false;
            let batch = (append.batch.into_iter())
                .map(|put| {
                    put.map_body(|()| {
                        streams.next().unwrap_or_else(|| {
                            missing = true;
                            futures::stream::empty().boxed()
                        })
                    })
                })
                .collect();
            if missing {
                return Err(refused("a put's body has no bytes"));
            }
            Ok(answered(member.append(append.author, batch).await, serial))
        }
        function::SUBSCRIBE => {
            let (subscribe, _) = peer::value::<peer::Subscribe>(message)?;
            spoken(&speaker, &subscribe.author)?;
            let member = primary()?;
            let peer::Subscribe {
                author,
                topic,
                key,
                start,
            } = subscribe;
            let items = member.subscribe(author, topic, key, start);
            Ok(delivered(items, serial))
        }
        function::READ => {
            let (read, _) = peer::value::<peer::Read>(message)?;
            spoken(&speaker, &read.author)?;
            let member = primary()?;
            Ok(streamed(member.read(read.author, read.hash).await, serial))
        }
        function => Err(refused(&format!("`database` has no function `{function}`"))),
    }
}

/// Handles `message`, the values of the request `function` of `locket:database/database`, as an
/// operation of `client`: an [`Append`], whose bodies are the message's streams in order, a
/// [`Subscribe`] or a [`Read`].
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if the request does not decode, and the operation's error.
pub(crate) async fn operation(
    client: &Client,
    function: &str,
    message: Message,
) -> schema::Result<Message> {
    let Message { value, streams } = message;
    match function {
        Append::FUNCTION => {
            let Append { batch } = schema::decode(&value)?;
            let mut streams = streams.into_iter();
            let mut missing = false;
            let batch = (batch.into_iter())
                .map(|put| {
                    put.map_body(|()| {
                        streams.next().unwrap_or_else(|| {
                            missing = true;
                            futures::stream::empty().boxed()
                        })
                    })
                })
                .collect();
            if missing {
                return Err(refused("a put's body has no bytes"));
            }
            let appended = client.append(batch).await?;
            Ok(Message::from(schema::encode(&appended)))
        }
        Subscribe::FUNCTION => {
            let Subscribe { topic, key, start } = schema::decode(&value)?;
            let topic: TopicName = topic.parse()?;
            let items = client.subscribe(&topic, key.as_deref(), start).await?;
            let frames = items.flat_map(|item| match item {
                Ok(item) => net::framed(futures::stream::iter([item])),
                Err(error) => futures::stream::iter([Err(error.into())]).boxed(),
            });
            Ok(Message {
                value: schema::encode(&()),
                streams: vec![frames.boxed()],
            })
        }
        Read::FUNCTION => {
            let Read { hash } = schema::decode(&value)?;
            let contents = client.read(&hash).await?;
            Ok(Message {
                value: schema::encode(&()),
                streams: vec![contents],
            })
        }
        function => Err(refused(&format!("`database` has no function `{function}`"))),
    }
}

/// Returns the host whose `database` sent a request, or `None` for the operator.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] for any other sender.
fn speaker(from: &Principal) -> schema::Result<Option<Name>> {
    match from {
        Principal::Operator => Ok(None),
        Principal::Component(placement) if placement.component.as_str() == native::DATABASE => {
            Ok(Some(placement.host.clone()))
        }
        Principal::Component(_) => {
            Err(refused(&format!("{from} is not an instance of `database`")))
        }
    }
}

/// Returns whether the instance on `speaker`, or the operator, may speak for `author`: a host's
/// instance for its own components, and the operator for itself.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] where it may not.
fn spoken(speaker: &Option<Name>, author: &Principal) -> schema::Result<()> {
    let own = match (speaker, author) {
        (None, Principal::Operator) => true,
        (Some(host), Principal::Component(placement)) => placement.host == *host,
        _ => false,
    };
    if own {
        Ok(())
    } else {
        Err(refused(&format!("may not speak for {author}")))
    }
}

/// Returns the error of a request that is refused for good.
fn refused(reason: &str) -> Refused {
    Refused::Reject(format!("permission denied: {reason}"))
}

/// Returns the response of `result`, refused by the declaration of `serial`.
fn answered<T: Serialize>(result: Result<T>, serial: u64) -> Message {
    let answer: Answer<T> = result.map_err(|error| Refusal::of(&error, serial));
    peer::message(&answer, Vec::new())
}

/// Returns the response of a body's bytes, or why there are none.
fn streamed(contents: Result<crate::client::Contents>, serial: u64) -> Message {
    match contents {
        Ok(contents) => peer::message(&Answer::Ok(()), vec![contents]),
        Err(error) => answered::<()>(Err(error), serial),
    }
}

/// Returns the response of a subscription's items, or why there are none.
fn delivered(items: Result<Items>, serial: u64) -> Message {
    let items = match items {
        Ok(items) => items,
        Err(error) => return answered::<()>(Err(error), serial),
    };
    let deliveries = futures::stream::unfold(Some(items), move |items| async move {
        let mut items = items?;
        match items.next().await {
            Some(Ok(item)) => Some((Delivery::Item(item), Some(items))),
            Some(Err(error)) => Some((Delivery::End(Refusal::of(&error, serial)), None)),
            None => None,
        }
    });
    peer::message(&Answer::Ok(()), vec![net::framed(deliveries)])
}
