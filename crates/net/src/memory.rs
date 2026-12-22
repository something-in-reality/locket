//! [`Network`], endpoints connected in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use identity::EndpointId;
use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use schema::wire::MessageHead;

use crate::endpoint::{Admission, Inbox, Incoming, Members, Responder};
use crate::frame::{count, pieces};
use crate::iroh::framed;
use crate::{Endpoint, Error, Message, Result};

/// Endpoints connected in memory, within one process.
///
/// It models only the behavior that tests of a locket depend on:
///
/// - Each message is delivered to its endpoint's inbox after a delay drawn from
///   [`Network::delay`], unless it is dropped, either with probability [`Network::loss`] or
///   because the two endpoints are partitioned. A message from an endpoint that is not one of the
///   receiver's members ([`Endpoint::admit`]) is rejected with [`Error::Refused`].
/// - A partition ([`Network::partition`]) ends everything in flight between the two endpoints, as
///   a real partition does once the connection's idle timeout passes. A message waiting for its
///   response gets [`Error::Unreachable`], while the receiving endpoint continues to produce its
///   response. The response is not delivered. A stream of a message or response ends with
///   [`Error::Cut`], converted to a [`schema::Error`].
/// - As on iroh, a caller that stops waiting for the response cancels the handler
///   ([`Responder::cancelled`]). A message whose head is longer than a frame ([`FRAME`]), or declares
///   more streams than a connection's window holds, is refused with [`Error::Limit`], as is a
///   call whose response is such a message; a call whose response is dropped unanswered ends with
///   [`Error::Cut`]. A stream's chunks arrive as iroh's do, as frames: an empty chunk is
///   dropped, and one longer than a frame is split. A stream ends at its first error, as iroh's
///   writer ends it, and an endpoint that closed reaches no peer.
/// - It counts the bytes of the streams that messages carry ([`Network::carried`]).
/// - The randomness of the drops and delays is derived from the network's seed.
///
/// It does not model bandwidth, reordering within a stream, connections, or their bound per
/// member. Clones refer to the same network.
///
/// [`FRAME`]: crate::FRAME
#[derive(Clone)]
pub struct Network(Arc<Shared>);

/// The state shared by the clones of a [`Network`].
struct Shared {
    links: Mutex<Links>,
    /// The number of bytes carried by the streams of messages and of responses.
    carried: [watch::Sender<u64>; 2],
}

/// The state of a [`Network`].
struct Links {
    random: StdRng,
    /// For each endpoint on the network: the endpoint's number, the sender that delivers
    /// arrivals to it, and the members it accepts.
    inboxes: BTreeMap<EndpointId, (u64, mpsc::Sender<Incoming>, Admission)>,
    /// The number of the next endpoint created.
    next: u64,
    /// The pairs of endpoints that cannot reach each other, in both orders.
    partitions: BTreeSet<(EndpointId, EndpointId)>,
    /// For each pair of endpoints, lower first, the token that a partition cancels. Everything in
    /// flight between them holds a clone of it.
    cuts: BTreeMap<(EndpointId, EndpointId), CancellationToken>,
    /// The probability that a message or a stream is dropped.
    loss: f64,
    /// The range a delay is drawn from.
    delay: Range<Duration>,
}

impl fmt::Debug for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let links = self.0.links.lock();
        f.debug_struct("Network")
            .field("partitions", &links.partitions)
            .field("loss", &links.loss)
            .field("delay", &links.delay)
            .finish_non_exhaustive()
    }
}

/// Returns the pair of `a` and `b`, lower first.
fn pair(a: EndpointId, b: EndpointId) -> (EndpointId, EndpointId) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Returns the error for a peer that the network cannot reach.
fn unreachable(peer: EndpointId) -> Error {
    Error::Unreachable { peer }
}

/// Returns the error for a call whose response the receiving endpoint did not send, as iroh
/// resets the call's stream.
fn reset() -> Error {
    Error::cut(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
}

/// Returns `message` if a connection on iroh reads its head.
///
/// # Errors
///
/// The errors of [`count`] and [`framed`]: [`Error::Limit`] if the message carries more than
/// `u32::MAX` streams, if its head is longer than a frame, or if its head and its streams exceed
/// a connection's window.
fn fits(message: Message) -> Result<Message> {
    let head = MessageHead {
        value: message.value,
        streams: count(&message.streams)?,
    };
    framed(&head)?;
    Ok(Message {
        value: head.value,
        streams: message.streams,
    })
}

/// Returns the error for a stream ended by a partition.
fn partitioned() -> schema::Error {
    Error::cut(io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "partitioned",
    ))
    .into()
}

impl Network {
    /// Returns a network that delivers everything immediately, with randomness derived from
    /// `seed`.
    #[must_use]
    pub fn new(seed: u64) -> Network {
        let links = Links {
            random: StdRng::seed_from_u64(seed),
            inboxes: BTreeMap::new(),
            next: 0,
            partitions: BTreeSet::new(),
            cuts: BTreeMap::new(),
            loss: 0.0,
            delay: Duration::ZERO..Duration::ZERO,
        };
        Network(Arc::new(Shared {
            links: Mutex::new(links),
            carried: [watch::Sender::new(0), watch::Sender::new(0)],
        }))
    }

    /// Returns the endpoint `id` on the network, with the IP addresses `addresses`. It replaces
    /// any previous endpoint with id `id`, which then receives nothing more.
    #[must_use]
    pub fn endpoint(&self, id: EndpointId, addresses: BTreeSet<IpAddr>) -> Endpoint {
        let (arrived, inbox) = Inbox::new();
        let admission = Admission::default();
        let mut links = self.0.links.lock();
        let number = links.next;
        links.next += 1;
        links
            .inboxes
            .insert(id, (number, arrived, admission.clone()));
        drop(links);
        Endpoint::memory(Port {
            id,
            addresses,
            network: self.clone(),
            number,
            inbox,
            admission,
            closed: CancellationToken::new(),
        })
    }

    /// Partitions `a` from `b`: each message and stream between them is dropped, and everything
    /// in flight between them ends.
    pub fn partition(&self, a: EndpointId, b: EndpointId) {
        let mut links = self.0.links.lock();
        links.partitions.insert((a, b));
        links.partitions.insert((b, a));
        if let Some(cut) = links.cuts.remove(&pair(a, b)) {
            cut.cancel();
        }
    }

    /// Heals the partition between `a` and `b`.
    pub fn heal(&self, a: EndpointId, b: EndpointId) {
        let mut links = self.0.links.lock();
        links.partitions.remove(&(a, b));
        links.partitions.remove(&(b, a));
    }

    /// Drops each message with probability `loss`. The streams a delivered message carries are
    /// never dropped.
    pub fn loss(&self, loss: f64) {
        self.0.links.lock().loss = loss;
    }

    /// Delays each message by a duration drawn from `delay`. The streams a message carries are
    /// not delayed.
    pub fn delay(&self, delay: Range<Duration>) {
        self.0.links.lock().delay = delay;
    }

    /// Waits until the streams of messages on the network have carried at least `messages`
    /// bytes, and the streams of responses at least `answers` bytes.
    ///
    /// # Panics
    ///
    /// Panics if the network is dropped first, which cannot happen while this borrows it.
    pub async fn carried(&self, messages: u64, answers: u64) {
        for (carried, bytes) in self.0.carried.iter().zip([messages, answers]) {
            let mut carried = carried.subscribe();
            let reached = carried.wait_for(|carried| *carried >= bytes).await;
            reached.expect("the network holds its counts");
        }
    }

    /// Returns whether `a` and `b` are partitioned.
    fn partitioned(&self, a: EndpointId, b: EndpointId) -> bool {
        self.0.links.lock().partitions.contains(&(a, b))
    }

    /// Waits for the delay of a delivery from `from` to `to`, then returns the sender that
    /// delivers arrivals to `to` and the token that a partition between them cancels.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unreachable`] if the network drops the delivery, and [`Error::Refused`]
    /// if `from` is not one of `to`'s members.
    async fn reach(
        &self,
        from: EndpointId,
        to: EndpointId,
    ) -> Result<(mpsc::Sender<Incoming>, CancellationToken)> {
        let (arrived, cut, delay) = {
            let mut links = self.0.links.lock();
            let loss = links.loss;
            if links.partitions.contains(&(from, to)) || links.random.random_bool(loss) {
                return Err(unreachable(to));
            }
            let delay = if links.delay.is_empty() {
                links.delay.start
            } else {
                let range = links.delay.clone();
                links.random.random_range(range)
            };
            let (_, arrived, admission) = links.inboxes.get(&to).ok_or_else(|| unreachable(to))?;
            if !admission.contains(from) {
                return Err(Error::Refused { peer: to });
            }
            let arrived = arrived.clone();
            let cut = links.cuts.entry(pair(from, to)).or_default().clone();
            (arrived, cut, delay)
        };
        tokio::select! {
            biased;
            () = tokio::time::sleep(delay) => Ok((arrived, cut)),
            () = cut.cancelled() => Err(unreachable(to)),
        }
    }

    /// Returns the response that `answered` receives, if `from` and `to` are not partitioned
    /// before it arrives or when it is delivered. Once a partition ends the wait, `answered` is
    /// kept until the response is sent, so the receiving endpoint keeps producing it. Dropping the
    /// returned future drops `answered`, as a caller that stops waiting on iroh does.
    ///
    /// # Errors
    ///
    /// [`Error::Unreachable`] if `from` and `to` are partitioned first, and the error of
    /// [`reset`] if the response is dropped instead of sent.
    async fn answer(
        &self,
        from: EndpointId,
        to: EndpointId,
        cut: CancellationToken,
        mut answered: oneshot::Receiver<Message>,
    ) -> Result<Message> {
        let answered = tokio::select! {
            biased;
            answered = &mut answered => answered.map_err(|_| reset())?,
            () = cut.cancelled() => {
                tokio::spawn(answered);
                return Err(unreachable(to));
            }
        };
        if self.partitioned(from, to) {
            return Err(unreachable(to));
        }
        Ok(answered)
    }

    /// Returns `message` with each of its streams changed to end with [`Error::Cut`] once `cut`
    /// is cancelled, to yield its chunks as the frames they cross iroh as ([`pieces`]), and to end
    /// at its first error, as iroh's writer ends it there; and counts the bytes they carry on side
    /// `side`: 0 for a message, 1 for a response.
    fn carry(&self, message: Message, cut: &CancellationToken, side: usize) -> Message {
        let streams = message.streams.into_iter().map(|pipe| {
            let (shared, cut) = (self.0.clone(), cut.clone());
            let framed = pipe.flat_map(|chunk| match chunk {
                Ok(chunk) => futures::stream::iter(pieces(chunk).map(Ok)).left_stream(),
                Err(error) => futures::stream::iter([Err(error)]).right_stream(),
            });
            let counted = framed.inspect(move |chunk| {
                if let Ok(chunk) = chunk {
                    shared.carried[side].send_modify(|carried| *carried += chunk.len() as u64);
                }
            });
            let pipe: BoxStream<'static, schema::Result<Bytes>> = Box::pin(
                futures::stream::unfold(Some((counted, cut)), |state| async move {
                    let (mut pipe, cut) = state?;
                    if cut.is_cancelled() {
                        return Some((Err(partitioned()), None));
                    }
                    tokio::select! {
                        biased;
                        chunk = pipe.next() => chunk.map(|chunk| {
                            let rest = chunk.is_ok().then_some((pipe, cut));
                            (chunk, rest)
                        }),
                        () = cut.cancelled() => Some((Err(partitioned()), None)),
                    }
                }),
            );
            pipe
        });
        Message {
            value: message.value,
            streams: streams.collect(),
        }
    }
}

/// An endpoint on a [`Network`].
#[derive(Debug, Clone)]
pub(crate) struct Port {
    id: EndpointId,
    /// The endpoint's IP addresses.
    addresses: BTreeSet<IpAddr>,
    network: Network,
    /// The endpoint's number, which distinguishes it from other endpoints with the same id.
    number: u64,
    inbox: Inbox,
    /// The members the endpoint accepts.
    admission: Admission,
    /// Cancelled once the endpoint leaves the network, after which nothing it sends reaches a
    /// peer. Another endpoint of its id replaces only its inbox, as two endpoints on iroh with one
    /// key can each still connect.
    closed: CancellationToken,
}

impl Port {
    /// Returns the endpoint's id.
    pub(crate) fn id(&self) -> EndpointId {
        self.id
    }

    /// Returns the endpoint's IP addresses.
    pub(crate) fn addresses(&self) -> &BTreeSet<IpAddr> {
        &self.addresses
    }

    /// Accepts messages and streams only from the peers in `members`.
    pub(crate) fn admit(&self, members: impl Members) {
        self.admission.set(members);
    }

    /// Leaves the network, as a machine that is powered off: anything sent to the endpoint is
    /// dropped, anything it sends reaches no one, and everything in flight to or from it ends, as
    /// a partition would end it.
    pub(crate) fn close(&self) {
        self.closed.cancel();
        let mut links = self.network.0.links.lock();
        if links.inboxes.get(&self.id).map(|(number, ..)| *number) == Some(self.number) {
            links.inboxes.remove(&self.id);
        }
        let id = self.id;
        links.cuts.retain(|&(a, b), cut| {
            let elsewhere = a != id && b != id;
            if !elsewhere {
                cut.cancel();
            }
            elsewhere
        });
    }

    /// Returns the next arrival, or `None` once the endpoint is closed or replaced by another
    /// endpoint with the same id.
    pub(crate) async fn accept(&self) -> Option<Incoming> {
        self.inbox.next().await
    }

    /// Sends `message` to `peer` and returns the response.
    pub(crate) async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        if self.closed.is_cancelled() {
            return Err(unreachable(peer));
        }
        let (network, from) = (&self.network, self.id);
        let (arrived, cut) = network.reach(from, peer).await?;
        let message = network.carry(fits(message)?, &cut, 0);
        let (answer, answered) = oneshot::channel();
        let incoming = Incoming {
            peer: from,
            message,
            responder: Responder::new(answer),
        };
        // The wait for the inbox holds a place in its queue, so a task waits, not the caller, whose
        // future may be kept without being polled.
        tokio::spawn(async move { drop(arrived.send(incoming).await) });
        let answer = network.answer(from, peer, cut.clone(), answered).await?;
        let answer = fits(answer)?;
        Ok(network.carry(answer, &cut, 1))
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use identity::SecretKey;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_call_that_is_no_longer_polled_holds_up_no_other() {
        let network = Network::new(0);
        let a = network.endpoint(SecretKey::from_bytes(&[1; 32]).public(), BTreeSet::new());
        let b = network.endpoint(SecretKey::from_bytes(&[2; 32]).public(), BTreeSet::new());
        b.admit(|_| true);
        let moment = Duration::from_millis(1);
        let mut kept = Vec::new();
        for _ in 0..3 {
            let mut call = Box::pin(a.call(b.id(), Message::from(vec![1])));
            let polled = tokio::time::timeout(moment, &mut call).await;
            assert!(polled.is_err(), "nothing answers yet");
            kept.push(call);
        }
        let echo = async {
            while let Some(Incoming {
                message, responder, ..
            }) = b.accept().await
            {
                responder.respond(Message::from(message.value));
            }
        };
        let called = tokio::select! {
            called = tokio::time::timeout(moment, a.call(b.id(), Message::from(vec![2]))) => called,
            () = echo => panic!("the endpoint is open"),
        };
        let called = called.expect("the call is answered in time");
        assert_matches!(called, Ok(Message { value, .. }) if value == [2]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_partition_ends_streams_in_flight_with_an_error() {
        let network = Network::new(0);
        let a = network.endpoint(SecretKey::from_bytes(&[1; 32]).public(), BTreeSet::new());
        let b = network.endpoint(SecretKey::from_bytes(&[2; 32]).public(), BTreeSet::new());
        b.admit(|_| true);
        let streams: Vec<BoxStream<'static, schema::Result<Bytes>>> =
            vec![Box::pin(futures::stream::pending())];
        let called = a.call(
            b.id(),
            Message {
                value: Vec::new(),
                streams,
            },
        );
        let partitioned = async {
            let Some(mut incoming) = b.accept().await else {
                panic!("a message arrives");
            };
            network.partition(a.id(), b.id());
            (incoming.message.streams.remove(0).next().await, incoming)
        };
        let (called, (ended, _incoming)) = tokio::join!(called, partitioned);
        assert_matches!(ended, Some(Err(schema::Error::Retry(_))));
        assert_matches!(called, Err(Error::Unreachable { peer }) if peer == b.id());
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_that_is_no_member_is_refused() {
        let network = Network::new(0);
        let a = network.endpoint(SecretKey::from_bytes(&[1; 32]).public(), BTreeSet::new());
        let b = network.endpoint(SecretKey::from_bytes(&[2; 32]).public(), BTreeSet::new());
        let refused = a.call(b.id(), Message::from(Vec::new())).await;
        assert_matches!(refused, Err(Error::Refused { peer }) if peer == b.id());
        let member = a.id();
        b.admit(move |peer| peer == member);
        let called = a.call(b.id(), Message::from(Vec::new()));
        let answered = async {
            let Some(incoming) = b.accept().await else {
                panic!("a message arrives");
            };
            incoming.responder.respond(Message::from(vec![1]));
        };
        let (called, ()) = tokio::join!(called, answered);
        assert_matches!(called, Ok(Message { value, .. }) if value == [1]);
    }
}
