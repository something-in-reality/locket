//! [`Network`], endpoints connected in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use identity::{EndpointId, RelayUrl};
use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::endpoint::{Admission, Inbox, Incoming, Members, Responder};
use crate::frame::pieces;
use crate::iroh::framed;
use crate::{Endpoint, Error, Message, Pipe, Result};

/// Endpoints connected in memory, within one process. Clones refer to the same network.
///
/// A message arrives after a delay, unless it is dropped. What an endpoint refuses, cuts and limits
/// is as on iroh. It does not model congestion, reordering within a stream, connections, or their
/// bound per member.
#[derive(Clone)]
pub struct Network(Arc<Mutex<Links>>);

struct Links {
    random: StdRng,
    /// For each endpoint: its number, the sender that delivers arrivals to it, and the members it
    /// accepts.
    inboxes: BTreeMap<EndpointId, (u64, mpsc::Sender<Incoming>, Admission)>,
    next: u64,
    relays: BTreeMap<EndpointId, RelayUrl>,
    /// In both orders.
    partitions: BTreeSet<(EndpointId, EndpointId)>,
    /// For each pair of endpoints, lower first, the token that a partition cancels. Everything in
    /// flight between them holds a clone of it.
    cuts: BTreeMap<(EndpointId, EndpointId), CancellationToken>,
    /// The probability that a message is dropped.
    loss: f64,
    delay: Range<Duration>,
    /// The bytes of each stream that arrive in a second, or `None` for all at once.
    rate: Option<u32>,
}

impl fmt::Debug for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let links = self.0.lock();
        f.debug_struct("Network")
            .field("partitions", &links.partitions)
            .field("loss", &links.loss)
            .field("delay", &links.delay)
            .finish_non_exhaustive()
    }
}

fn pair(a: EndpointId, b: EndpointId) -> (EndpointId, EndpointId) {
    if a <= b { (a, b) } else { (b, a) }
}

fn unreachable(peer: EndpointId) -> Error {
    Error::Unreachable { peer }
}

/// Returns the error for a call whose response was not sent, as iroh resets the call's stream.
fn reset() -> Error {
    Error::cut(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
}

/// Returns `message` if a connection on iroh reads its head.
fn fits(message: Message) -> Result<Message> {
    framed(message.value.clone(), &message.streams)?;
    Ok(message)
}

fn partitioned() -> schema::Error {
    Error::cut(io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "partitioned",
    ))
    .into()
}

impl Network {
    /// Returns a network that delivers everything immediately, with randomness derived from `seed`.
    #[must_use]
    pub fn new(seed: u64) -> Network {
        let links = Links {
            random: StdRng::seed_from_u64(seed),
            inboxes: BTreeMap::new(),
            next: 0,
            relays: BTreeMap::new(),
            partitions: BTreeSet::new(),
            cuts: BTreeMap::new(),
            loss: 0.0,
            delay: Duration::ZERO..Duration::ZERO,
            rate: None,
        };
        Network(Arc::new(Mutex::new(links)))
    }

    /// Returns the endpoint `id` on the network, with the IP addresses `addresses`. It replaces any
    /// previous one with that id, which then receives nothing more.
    #[must_use]
    pub fn endpoint(&self, id: EndpointId, addresses: BTreeSet<IpAddr>) -> Endpoint {
        let (arrived, inbox) = Inbox::new();
        let admission = Admission::default();
        let mut links = self.0.lock();
        let number = links.next;
        links.next += 1;
        links.relays.remove(&id);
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

    /// Partitions `a` from `b`: each message between them is dropped, and everything in flight
    /// ends, as on iroh once the connection's idle timeout passes.
    pub fn partition(&self, a: EndpointId, b: EndpointId) {
        let mut links = self.0.lock();
        links.partitions.insert((a, b));
        links.partitions.insert((b, a));
        if let Some(cut) = links.cuts.remove(&pair(a, b)) {
            cut.cancel();
        }
    }

    /// Heals the partition between `a` and `b`.
    pub fn heal(&self, a: EndpointId, b: EndpointId) {
        let mut links = self.0.lock();
        links.partitions.remove(&(a, b));
        links.partitions.remove(&(b, a));
    }

    /// Drops each message with probability `loss`, but never a stream of one that is delivered.
    pub fn loss(&self, loss: f64) {
        self.0.lock().loss = loss;
    }

    /// Delays each message, but not its streams, by a duration drawn from `delay`.
    pub fn delay(&self, delay: Range<Duration>) {
        self.0.lock().delay = delay;
    }

    /// Delivers `rate` bytes of each stream in a second from now on, or all at once.
    pub fn rate(&self, rate: Option<u32>) {
        self.0.lock().rate = rate;
    }

    /// Returns the relay that the endpoint `id` was last told to use beside iroh's.
    #[must_use]
    pub fn relay(&self, id: EndpointId) -> Option<RelayUrl> {
        self.0.lock().relays.get(&id).cloned()
    }

    fn partitioned(&self, a: EndpointId, b: EndpointId) -> bool {
        self.0.lock().partitions.contains(&(a, b))
    }

    /// Waits for the delay of a delivery from `from` to `to`, then returns the sender that delivers
    /// arrivals to `to` and the token that a partition between them cancels.
    async fn reach(
        &self,
        from: EndpointId,
        to: EndpointId,
    ) -> Result<(mpsc::Sender<Incoming>, CancellationToken)> {
        let (arrived, cut, delay) = {
            let mut links = self.0.lock();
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

    /// Returns the response that `answered` receives. Once a partition ends the wait, `answered` is
    /// kept until the response is sent, so the receiving endpoint keeps producing it. Dropping the
    /// returned future drops `answered`, as a caller that stops waiting on iroh does.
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
}

/// Returns `message` with each of its streams changed to end once `cut` is cancelled, to yield its
/// chunks as the frames they cross iroh as, `rate` bytes in a second, and to end at its first error.
fn carry(message: Message, cut: &CancellationToken, rate: Option<u32>) -> Message {
    let streams = message.streams.into_iter().map(|pipe| {
        let framed = pipe.flat_map(|chunk| match chunk {
            Ok(chunk) => futures::stream::iter(pieces(chunk).map(Ok)).left_stream(),
            Err(error) => futures::stream::iter([Err(error)]).right_stream(),
        });
        let pipe: Pipe = Box::pin(futures::stream::unfold(
            Some((framed, cut.clone())),
            move |state| async move {
                let (mut pipe, cut) = state?;
                if cut.is_cancelled() {
                    return Some((Err(partitioned()), None));
                }
                let next = async {
                    let chunk = pipe.next().await;
                    if let (Some(rate), Some(Ok(bytes))) = (rate, &chunk) {
                        let seconds = bytes.len() as f64 / f64::from(rate);
                        tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
                    }
                    chunk
                };
                tokio::select! {
                    biased;
                    chunk = next => chunk.map(|chunk| {
                        let rest = chunk.is_ok().then_some((pipe, cut));
                        (chunk, rest)
                    }),
                    () = cut.cancelled() => Some((Err(partitioned()), None)),
                }
            },
        ));
        pipe
    });
    Message {
        value: message.value,
        streams: streams.collect(),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Port {
    id: EndpointId,
    addresses: BTreeSet<IpAddr>,
    network: Network,
    /// Distinguishes the endpoint from others with the same id.
    number: u64,
    inbox: Inbox,
    admission: Admission,
    /// Cancelled once the endpoint leaves the network. Another endpoint of its id replaces only its
    /// inbox, as two endpoints on iroh with one key can each still connect.
    closed: CancellationToken,
}

impl Port {
    pub(crate) fn id(&self) -> EndpointId {
        self.id
    }

    pub(crate) fn addresses(&self) -> &BTreeSet<IpAddr> {
        &self.addresses
    }

    pub(crate) fn admit(&self, members: impl Members) {
        self.admission.set(members);
    }

    pub(crate) fn relay(&self, relay: Option<RelayUrl>) {
        let relays = &mut self.network.0.lock().relays;
        match relay {
            Some(relay) => drop(relays.insert(self.id, relay)),
            None => drop(relays.remove(&self.id)),
        }
    }

    pub(crate) fn close(&self) {
        self.closed.cancel();
        let mut links = self.network.0.lock();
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

    /// Returns `None` once the endpoint is closed or replaced by another with the same id.
    pub(crate) async fn accept(&self) -> Option<Incoming> {
        self.inbox.next().await
    }

    pub(crate) async fn answers(&self, peer: EndpointId) -> bool {
        self.reach(peer).await.is_ok()
    }

    /// Waits for the delay of a delivery to `peer`, as [`Network::reach`] does.
    async fn reach(&self, peer: EndpointId) -> Result<(mpsc::Sender<Incoming>, CancellationToken)> {
        if self.closed.is_cancelled() {
            return Err(unreachable(peer));
        }
        self.network.reach(self.id, peer).await
    }

    pub(crate) async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        let (network, from) = (&self.network, self.id);
        let (arrived, cut) = self.reach(peer).await?;
        let rate = network.0.lock().rate;
        let message = carry(fits(message)?, &cut, rate);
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
        Ok(carry(answer, &cut, rate))
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use identity::SecretKey;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_partition_ends_what_is_in_flight_with_an_error() {
        let network = Network::new(0);
        let [a, b] = [1, 2].map(|byte| {
            let id = SecretKey::from_bytes(&[byte; 32]).public();
            network.endpoint(id, BTreeSet::new())
        });
        b.admit(|_| true);
        let message = Message {
            value: Vec::new(),
            streams: vec![futures::stream::pending().boxed()],
        };
        let partitioned = async {
            let mut incoming = b.accept().await.expect("a message arrives");
            network.partition(a.id(), b.id());
            (incoming.message.streams.remove(0).next().await, incoming)
        };
        let (called, (ended, _incoming)) = tokio::join!(a.call(b.id(), message), partitioned);
        assert_matches!(ended, Some(Err(schema::Error::Retry(_))));
        assert_matches!(called, Err(Error::Unreachable { peer }) if peer == b.id());
    }
}
