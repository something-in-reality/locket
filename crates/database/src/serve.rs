//! The requests an instance answers. Those of `locket:database/peer`, and who may send each:
//! `append`, `subscribe` and `read` from the instance of `database` at any site, for an author of
//! its own kernel, to the primary; `follow` and `fetch` from a follower's `database`, to the
//! primary; and `offset` from the primary's `database`, to a follower. Those of
//! `locket:database/database` ([`operation`]), each the operation of the caller that sent it.

use std::sync::Arc;

use futures::{FutureExt as _, StreamExt as _};
use net::Message;
use schema::Request as _;
use schema::database::{Append, Database as _, Put, Read, Subscribe};
use schema::{Caller, Error as Refused, Site, TopicName, native};
use serde::Serialize;
use tokio::sync::watch;

use crate::Shared;
use crate::client::{Client, Contents, Items};
use crate::error::Result;
use crate::member::{Member, Role};
use crate::peer::{self, Answer, Appending, Delivery, Forwarded, Refusal, function};

/// Handles `message`, the values of the request `function`, which `from` sent.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `from` may not send it or it does not decode, and
/// [`schema::Error::Retry`] if this instance is not the member it is meant for.
pub(crate) async fn handle(
    shared: &Arc<Shared>,
    from: &Caller,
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
        let declared = declaration.as_deref();
        if declared.and_then(|declaration| Role::of(declaration, speaker.host())) == Some(role) {
            Ok(())
        } else {
            let declared =
                format!("the declaration here does not make `{speaker}` the database's {role:?}");
            Err(Refused::Retry(declared))
        }
    };
    match function {
        function::FOLLOW => {
            declared(Role::Follower)?;
            let follower =
                (speaker.host()).expect("a site the declaration makes a follower is a host");
            let member = primary()?;
            let (follow, _) = peer::value::<peer::Follow>(message)?;
            Ok(delivered(
                Ok(member.follow(follower.clone(), follow)),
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
        Append::FUNCTION => {
            let (append, streams) = peer::value::<Forwarded<Append>>(message)?;
            spoken(&speaker, &append.author)?;
            let member = primary()?;
            let Append { topic, puts } = append.request;
            let topic = topic.parse()?;
            let batch = bodies(puts, streams)?;
            Ok(appending(member, append.author, topic, batch, serial))
        }
        Subscribe::FUNCTION => {
            let (subscribe, _) = peer::value::<Forwarded<Subscribe>>(message)?;
            spoken(&speaker, &subscribe.author)?;
            let member = primary()?;
            let Subscribe { topic, key, start } = subscribe.request;
            let items = member.subscribe(subscribe.author, topic.parse()?, key, start);
            Ok(delivered(items, serial))
        }
        Read::FUNCTION => {
            let (read, _) = peer::value::<Forwarded<Read>>(message)?;
            spoken(&speaker, &read.author)?;
            let member = primary()?;
            let Read { topic, hash } = read.request;
            let topic: TopicName = topic.parse()?;
            Ok(streamed(
                member.read(read.author, &topic, hash).await,
                serial,
            ))
        }
        function => Err(refused(&format!("`database` has no function `{function}`"))),
    }
}

/// Handles `message`, the values of the request `function` of `locket:database/read` or
/// `locket:database/write`, as an operation of `client`: an [`Append`], whose bodies are the
/// message's streams in order, a [`Subscribe`] or a [`Read`].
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
            let Append { topic, puts } = schema::decode(&value)?;
            let topic: TopicName = topic.parse()?;
            let appended = client.append(&topic, bodies(puts, streams)?).await?;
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
            let Read { topic, hash } = schema::decode(&value)?;
            let topic: TopicName = topic.parse()?;
            let contents = client.read(&topic, &hash).await?;
            Ok(Message {
                value: schema::encode(&()),
                streams: vec![contents],
            })
        }
        function => Err(refused(&format!("`database` has no function `{function}`"))),
    }
}

/// Returns `batch` with the body of each put that carries one: the next of `streams`, in order.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] where a put carries a body that has no stream.
fn bodies(batch: Vec<Put<()>>, streams: Vec<Contents>) -> schema::Result<Vec<Put<Contents>>> {
    if batch.iter().filter(|put| put.body.is_some()).count() > streams.len() {
        return Err(refused("a put's body has no bytes"));
    }
    let mut streams = streams.into_iter();
    let batch = batch
        .into_iter()
        .map(|put| put.map_body(|()| streams.next().expect("a stream for each body, as counted")));
    Ok(batch.collect())
}

/// Returns the site whose `database` sent a request.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] for any other sender.
fn speaker(from: &Caller) -> schema::Result<Site> {
    match from {
        Caller::Component(placement) if placement.component == native::DATABASE => {
            Ok(placement.site.clone())
        }
        Caller::Component(_) | Caller::User { .. } | Caller::Operator => {
            Err(refused(&format!("{from} is not an instance of `database`")))
        }
    }
}

/// Returns whether the instance at `speaker` may speak for `author`: an instance for the
/// callers of its own kernel, which are the components at its site, the users of its host and, at
/// the operator's site, the operator, whose client of the database the command's kernel runs.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] where it may not.
fn spoken(speaker: &Site, author: &Caller) -> schema::Result<()> {
    let own = match author {
        Caller::Component(placement) => placement.site == *speaker,
        Caller::User { host, .. } => Site::Host(host.clone()) == *speaker,
        Caller::Operator => *speaker == Site::Operator,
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
    let answer: Answer<T> = result.map_err(|error| Refusal::of(error, serial));
    peer::message(&answer, Vec::new())
}

/// Returns the response of a body's bytes, or why there are none.
fn streamed(contents: Result<Contents>, serial: u64) -> Message {
    match contents {
        Ok(contents) => peer::message(&Answer::Ok(()), vec![contents]),
        Err(error) => answered::<()>(Err(error), serial),
    }
}

/// Returns the response of the append of `batch` to `topic` by `author` that `member` performs: a
/// stream that carries [`Appending::Stored`] as each part of its bodies is stored, then its answer,
/// refused by the declaration of `serial`.
fn appending(
    member: Arc<Member>,
    author: Caller,
    topic: TopicName,
    batch: Vec<Put<Contents>>,
    serial: u64,
) -> Message {
    let (stored, storing) = watch::channel(());
    let appended = async move { member.append(author, &topic, batch, &stored).await }.boxed();
    let frames = futures::stream::unfold(Some((appended, storing)), move |appending| async move {
        let (mut appended, mut storing) = appending?;
        tokio::select! {
            biased;
            answer = &mut appended => {
                let answer = answer.map_err(|error| Refusal::of(error, serial));
                Some((Appending::Answer(answer), None))
            }
            Ok(()) = storing.changed() => Some((Appending::Stored, Some((appended, storing)))),
        }
    });
    peer::message(&Answer::Ok(()), vec![net::framed(frames)])
}

/// Returns the response of a subscription's items, or a follower's, or why there are none.
fn delivered<T: Serialize + Send + 'static>(items: Result<Items<T>>, serial: u64) -> Message {
    let items = match items {
        Ok(items) => items,
        Err(error) => return answered::<()>(Err(error), serial),
    };
    let deliveries = futures::stream::unfold(Some(items), move |items| async move {
        let mut items = items?;
        match items.next().await {
            Some(Ok(item)) => Some((Delivery::Item(item), Some(items))),
            Some(Err(error)) => Some((Delivery::End(Refusal::of(error, serial)), None)),
            None => None,
        }
    });
    peer::message(&Answer::Ok(()), vec![net::framed(deliveries)])
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::Placement;
    use schema::test::CLOUD;

    use super::*;

    #[test]
    fn only_an_instance_of_database_speaks_for_its_site() {
        let on_cloud = |component| {
            Caller::Component(Placement {
                component,
                site: Site::Host(CLOUD),
            })
        };
        assert_eq!(
            speaker(&on_cloud(native::DATABASE)).ok(),
            Some(Site::Host(CLOUD))
        );
        assert_matches!(speaker(&on_cloud(native::KERNEL)), Err(Refused::Reject(_)));
        assert_matches!(speaker(&Caller::Operator), Err(Refused::Reject(_)));
    }
}
