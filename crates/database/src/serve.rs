//! The requests an instance answers. Those of `locket:database/peer`, and who may send each:
//! Raft's messages, `hello`, `read-index`, `submit`, `fetch` and `store` come only from a member's
//! `database`; `append`, `subscribe` and `read` from any host's `database`, for an author on its
//! own host, or from the operator, for the operator. Those of `locket:database/database`
//! ([`operation`]), each the operation of the principal that sent it.

use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::StreamExt as _;
use openraft::raft::{AppendEntriesRequest, StreamAppendResult, VoteRequest};
use schema::Request as _;
use schema::database::{Append, Database as _, Read, Subscribe};
use schema::{Error as Refused, Name, Principal, TopicName, native};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::client::{Client, Items};
use crate::error::Result;
use crate::member::Member;
use crate::network::Answered;
use crate::peer::{self, Answer, Delivery, Hello, Refusal, ToNode, function};
use crate::raft::{Config, Snapshot, SnapshotFile, SnapshotMeta, Vote};
use crate::{Message, Shared};

/// The number of the next snapshot received, which names its file.
static RECEIVED: AtomicU64 = AtomicU64::new(0);

/// Handles `message`, the values of the request `function`, which `from` sent.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if `from` may not send it or it does not decode.
pub(crate) async fn handle(
    shared: &Arc<Shared>,
    from: &Principal,
    function: &str,
    message: Message,
) -> schema::Result<Message> {
    let speaker = speaker(from)?;
    let serial = shared
        .declaration()
        .map_or(0, |declaration| declaration.serial);
    let member = shared.member();
    let members = || -> schema::Result<Arc<Member>> {
        let declaration = shared.declaration();
        let host = speaker
            .as_ref()
            .ok_or_else(|| refused("the operator is not a member"))?;
        let listed = declaration.is_some_and(|declaration| {
            declaration.databases.contains(host) || declaration.replicas.contains(host)
        });
        if !listed {
            return Err(refused(&format!("`{host}` is not a member")));
        }
        member
            .clone()
            .ok_or_else(|| schema::Error::Retry("not a member".into()))
    };
    match function {
        function::VOTE => {
            let member = members()?;
            let (request, _) = to_node::<VoteRequest<Config>>(&member, message)?;
            Ok(answer(
                member
                    .raft
                    .vote(request)
                    .await
                    .map_err(|error| error.to_string()),
            ))
        }
        function::PRE_VOTE => {
            let member = members()?;
            let (request, _) = to_node::<VoteRequest<Config>>(&member, message)?;
            Ok(answer(
                member
                    .raft
                    .pre_vote(request)
                    .await
                    .map_err(|error| error.to_string()),
            ))
        }
        function::APPEND_ENTRIES => {
            let member = members()?;
            let (request, _) = to_node::<AppendEntriesRequest<Config>>(&member, message)?;
            let appended = member.raft.append_entries(request).await;
            let appended: Answered<StreamAppendResult<Config>> = appended
                .map(|appended| appended.map_err(Into::into))
                .map_err(|error| error.to_string());
            Ok(answer(appended))
        }
        function::SNAPSHOT => {
            let member = members()?;
            let ((vote, meta), streams) = to_node::<(Vote, SnapshotMeta)>(&member, message)?;
            Ok(answer(install(shared, &member, vote, meta, streams).await))
        }
        function::HELLO => {
            members()?;
            let hello = match &member {
                Some(member) => member.hello().await,
                None => Hello {
                    node: None,
                    initialized: false,
                },
            };
            Ok(answered(Ok(hello), serial))
        }
        function::READ_INDEX => {
            let member = members()?;
            Ok(answered(member.index().await, serial))
        }
        function::SUBMIT => {
            let member = members()?;
            let (submission, _) = peer::value(message)?;
            Ok(answered(member.lead(submission).await, serial))
        }
        function::FETCH => {
            let member = members()?;
            let (hash, _) = peer::value(message)?;
            Ok(streamed(member.give(hash).await, serial))
        }
        function::STORE => {
            let member = members()?;
            let (keep, mut streams) = peer::value::<peer::Keep>(message)?;
            let contents = (!streams.is_empty()).then(|| streams.remove(0));
            let contents = contents.ok_or_else(|| refused("a body to store has no bytes"))?;
            Ok(answered(
                member.keep(keep.hash, keep.generation, contents).await,
                serial,
            ))
        }
        function::APPEND => {
            let (append, streams) = peer::value::<peer::Append>(message)?;
            spoken(&speaker, &append.author)?;
            let member = member.ok_or_else(|| schema::Error::Retry("not a member".into()))?;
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
            let member = member.ok_or_else(|| schema::Error::Retry("not a member".into()))?;
            let peer::Subscribe {
                author,
                topic,
                key,
                start,
                after,
            } = subscribe;
            let items = member.subscribe(author, topic, key, start, after).await;
            Ok(delivered(items, serial))
        }
        function::READ => {
            let (read, _) = peer::value::<peer::Read>(message)?;
            spoken(&speaker, &read.author)?;
            let member = member.ok_or_else(|| schema::Error::Retry("not a member".into()))?;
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

/// Returns the message of a Raft message to `member`'s node, and its streams.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] if it does not decode, and [`schema::Error::Retry`] if it
/// names another node, which a store replaced on this host had.
fn to_node<T: DeserializeOwned>(
    member: &Member,
    message: Message,
) -> schema::Result<(T, Vec<crate::client::Contents>)> {
    let (to, streams) = peer::value::<ToNode<T>>(message)?;
    if to.target != member.node {
        let other = format!(
            "node {} is not on this host, node {} is",
            to.target, member.node
        );
        return Err(Refused::Retry(other));
    }
    Ok((to.message, streams))
}

/// Returns the response of a Raft message's answer.
fn answer<T: Serialize>(answered: Answered<T>) -> Message {
    peer::message(&answered, Vec::new())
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

/// Installs the snapshot of `meta`, whose file is the first of `streams`, on `member`'s node, as
/// the leader of `vote` sent it.
async fn install(
    shared: &Shared,
    member: &Member,
    vote: Vote,
    meta: SnapshotMeta,
    mut streams: Vec<crate::client::Contents>,
) -> Answered<openraft::raft::SnapshotResponse<Config>> {
    let mut bytes = (!streams.is_empty())
        .then(|| streams.remove(0))
        .ok_or("a snapshot has no file")?;
    let number = RECEIVED.fetch_add(1, Ordering::Relaxed);
    let path = shared.directory.join(format!("snapshot.received.{number}"));
    let mut file =
        crate::blocking(|| std::fs::File::create(&path)).map_err(|error| error.to_string())?;
    while let Some(chunk) = bytes.next().await {
        let chunk = chunk.map_err(|error| error.to_string())?;
        crate::blocking(|| file.write_all(&chunk)).map_err(|error| error.to_string())?;
    }
    crate::blocking(|| file.sync_all()).map_err(|error| error.to_string())?;
    let snapshot = Snapshot {
        meta,
        snapshot: SnapshotFile { path },
    };
    let installed = member.raft.install_full_snapshot(vote, snapshot).await;
    installed.map_err(|error| error.to_string())
}
