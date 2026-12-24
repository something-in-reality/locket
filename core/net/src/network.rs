//! The hosts joined in memory, on tokio's clock: what a network does to a call, by a seed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use bytes::BytesMut;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use identity::{EndpointId, RelayUrl};
use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::call::{Duplex, HELD, Incoming};
use crate::endpoint::{Service, Transport};
use crate::{Endpoint, Error, Result};

/// The chunks of a way of a call that have been sent and have not arrived.
const FLYING: usize = 16;

/// The time in which a host is reached.
const CONNECT: Duration = Duration::from_secs(30);

/// A network in memory that joins the endpoints made from it. Clones share it.
#[derive(Clone)]
pub struct Network {
    joined: Arc<watch::Sender<Joined>>,
    random: Arc<Mutex<StdRng>>,
}

#[derive(Default)]
struct Joined {
    hosts: BTreeMap<EndpointId, Host>,
    /// The pairs of hosts that do not reach each other, the lesser first.
    partitions: BTreeSet<(EndpointId, EndpointId)>,
    weather: Weather,
}

#[derive(Default)]
struct Host {
    /// What answers at the host while it is on.
    service: Option<Arc<dyn Service>>,
    relay: Option<RelayUrl>,
}

/// What the network does to each call.
#[derive(Clone, Default)]
struct Weather {
    /// The part of the calls whose request is lost, and of those whose answer is.
    loss: f64,
    /// What each way of a call is delayed by.
    delay: Range<Duration>,
    /// The bytes that each way of a call carries in a second.
    rate: Option<u32>,
}

/// One way of a call.
struct Way {
    lost: bool,
    delay: Duration,
    rate: Option<u32>,
}

impl fmt::Debug for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Network")
    }
}

impl Network {
    /// Returns a network with no endpoints that loses and delays nothing.
    pub fn new(seed: u64) -> Network {
        Network {
            joined: Arc::new(watch::Sender::new(Joined::default())),
            random: Arc::new(Mutex::new(StdRng::seed_from_u64(seed))),
        }
    }

    /// Returns the endpoint of the host `id`, which is reached at `addresses`.
    pub fn endpoint(&self, id: EndpointId, addresses: BTreeSet<IpAddr>) -> Endpoint {
        Endpoint(Arc::new(Member {
            id,
            network: self.clone(),
            addresses: watch::Sender::new(addresses),
        }))
    }

    /// Cuts every call between `a` and `b`, and lets neither reach the other.
    pub fn partition(&self, a: EndpointId, b: EndpointId) {
        self.joined.send_modify(|joined| {
            joined.partitions.insert(pair(a, b));
        });
    }

    /// Ends the partition between `a` and `b`.
    pub fn heal(&self, a: EndpointId, b: EndpointId) {
        self.joined.send_modify(|joined| {
            joined.partitions.remove(&pair(a, b));
        });
    }

    /// Loses that part of the requests from now on, and that part of the answers.
    pub fn loss(&self, part: f64) {
        (self.joined).send_modify(|joined| joined.weather.loss = part);
    }

    /// Delays each request and each answer from now on.
    pub fn delay(&self, delay: Range<Duration>) {
        (self.joined).send_modify(|joined| joined.weather.delay = delay);
    }

    /// Carries so many bytes in a second of each request and each answer from now on, or all at
    /// once.
    pub fn rate(&self, rate: Option<u32>) {
        (self.joined).send_modify(|joined| joined.weather.rate = rate);
    }

    /// Returns the relay that the endpoint of `id` uses.
    pub fn relay(&self, id: EndpointId) -> Option<RelayUrl> {
        self.joined.borrow().hosts.get(&id)?.relay.clone()
    }

    fn way(&self, weather: &Weather) -> Way {
        let mut random = self.random.lock();
        Way {
            lost: weather.loss > 0.0 && random.random_bool(weather.loss),
            delay: match weather.delay.is_empty() {
                true => weather.delay.start,
                false => random.random_range(weather.delay.clone()),
            },
            rate: weather.rate,
        }
    }
}

fn pair(a: EndpointId, b: EndpointId) -> (EndpointId, EndpointId) {
    (a.min(b), a.max(b))
}

impl Joined {
    /// Returns what answers at `to`, if `from` reaches it.
    fn reached(&self, from: EndpointId, to: EndpointId) -> Option<&Arc<dyn Service>> {
        let host = self.hosts.get(&to)?;
        let service = host.service.as_ref()?;
        (!self.partitions.contains(&pair(from, to))).then_some(service)
    }
}

/// The call is cut.
struct Lost;

impl Way {
    /// Carries the bytes of `from` to `to`, until `from` ends or nobody reads `to`.
    async fn carry(
        self,
        mut from: impl AsyncRead + Unpin,
        mut to: impl AsyncWrite + Unpin,
    ) -> Result<(), Lost> {
        let (sent, mut arriving) = mpsc::channel(FLYING);
        let send = async move {
            loop {
                let mut bytes = BytesMut::with_capacity(HELD);
                let Ok(1..) = from.read_buf(&mut bytes).await else {
                    return Ok(());
                };
                if let Some(rate) = self.rate {
                    let seconds = bytes.len() as f64 / f64::from(rate);
                    tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
                }
                if self.lost {
                    tokio::time::sleep(self.delay).await;
                    return Err(Lost);
                }
                if sent
                    .send((Instant::now() + self.delay, bytes))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
        };
        let receive = async move {
            while let Some((due, bytes)) = arriving.recv().await {
                if due > Instant::now() {
                    tokio::time::sleep_until(due).await;
                }
                if to.write_all(&bytes).await.is_err() {
                    return Ok(());
                }
            }
            drop(to.shutdown().await);
            Ok(())
        };
        tokio::try_join!(send, receive).map(drop)
    }
}

/// An endpoint of the network.
struct Member {
    id: EndpointId,
    network: Network,
    addresses: watch::Sender<BTreeSet<IpAddr>>,
}

impl Member {
    fn host(&self, change: impl FnOnce(&mut Host)) {
        let joined = &self.network.joined;
        joined.send_modify(|joined| change(joined.hosts.entry(self.id).or_default()));
    }
}

impl Transport for Member {
    fn open(&self, to: EndpointId) -> BoxFuture<'_, Result<Box<dyn Duplex>>> {
        async move {
            let mut joined = self.network.joined.subscribe();
            let reached = joined.wait_for(|joined| joined.reached(self.id, to).is_some());
            let reached = tokio::time::timeout(CONNECT, reached).await;
            let (service, weather) = {
                let joined = reached.map_err(|elapsed| Error::Unreached(elapsed.into()))?;
                let joined = joined.expect("this endpoint's network lasts as long as it");
                let service = joined.reached(self.id, to).expect("it is reached");
                (Arc::clone(service), joined.weather.clone())
            };
            if !service.admits(self.id) {
                return Err(Error::Refused);
            }
            let [request, answer] = [(); 2].map(|()| self.network.way(&weather));
            let (near, from_caller) = Incoming::in_memory();
            let (request_to, stream) = tokio::io::duplex(HELD);
            let arrived = Incoming {
                stream: Box::new(stream),
                gone: from_caller.gone,
            };
            let answered = service.answer_on(self.id, arrived);
            let from = self.id;
            tokio::spawn(async move {
                let (request_from, answer_to) = tokio::io::split(from_caller.stream);
                let (answer_from, request_to) = tokio::io::split(request_to);
                let carried = async {
                    tokio::try_join!(
                        request.carry(request_from, request_to),
                        answer.carry(answer_from, answer_to),
                        answered.map(Ok)
                    )
                };
                let same = |joined: &Joined| {
                    let reached = joined.reached(from, to);
                    reached.is_some_and(|reached| Arc::ptr_eq(reached, &service))
                };
                tokio::select! {
                    biased;
                    _ = joined.wait_for(|joined| !same(joined)) => {}
                    _ = carried => {}
                }
            });
            Ok(Box::new(near) as Box<dyn Duplex>)
        }
        .boxed()
    }

    fn serve(&self, service: Arc<dyn Service>) {
        self.host(|host| host.service = Some(service));
    }

    fn relay(&self, relay: Option<RelayUrl>) -> BoxFuture<'_, ()> {
        self.host(|host| host.relay = relay);
        std::future::ready(()).boxed()
    }

    fn addresses(&self) -> watch::Receiver<BTreeSet<IpAddr>> {
        self.addresses.subscribe()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        self.host(|host| host.service = None);
        std::future::ready(()).boxed()
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use futures::StreamExt as _;
    use schema::Interface;
    use schema::test::{LAPTOP, LOCKET, SITE, VM, root};
    use schema::wire::{Head, Request, Sender};

    use super::*;
    use crate::{Handler, Message};

    /// Answers each call with its own body.
    struct Echo;

    impl Handler for Echo {
        fn admits(&self, _: EndpointId) -> bool {
            true
        }

        async fn answer(
            &self,
            _: EndpointId,
            request: Message<Request>,
        ) -> schema::Result<Message> {
            Ok(request.map(|request| request.values))
        }
    }

    fn request() -> Message<Request> {
        Message::from(Request {
            head: Head {
                serial: None,
                sender: Sender::Component(SITE),
                target: SITE,
                interface: Interface::from_static("test:x/x@1.0.0"),
                function: "f".to_owned(),
            },
            values: Vec::new(),
        })
    }

    fn joined(seed: u64) -> (Network, Endpoint, [EndpointId; 2]) {
        let network = Network::new(seed);
        let ids = [LAPTOP, VM].map(|host| root(0).child(&LOCKET).child(&host).id().into());
        let [laptop, vm] = ids.map(|id| network.endpoint(id, BTreeSet::new()));
        vm.serve(Echo);
        (network, laptop, ids)
    }

    #[tokio::test(start_paused = true)]
    async fn a_partition_cuts_open_calls_and_a_call_made_meanwhile_waits_for_its_end() {
        let (network, laptop, [a, b]) = joined(0);
        let mut open = laptop
            .call(
                b,
                Message {
                    body: futures::stream::pending().boxed(),
                    ..request()
                },
            )
            .await
            .expect("an answer");
        network.partition(a, b);
        assert_matches!(open.body.next().await, Some(Err(schema::Error::Retry(_))));
        assert_matches!(laptop.call(b, request()).await, Err(Error::Unreached(_)));
        let healed = async {
            tokio::time::sleep(CONNECT / 2).await;
            network.heal(a, b);
        };
        let (answered, ()) = tokio::join!(laptop.call(b, request()), healed);
        assert_matches!(answered, Ok(_));
    }

    #[tokio::test(start_paused = true)]
    async fn a_seed_loses_the_same_calls_again_and_a_delay_and_a_rate_take_their_time() {
        let lost = async |seed| {
            let (network, laptop, [_, b]) = joined(seed);
            network.loss(0.3);
            let mut lost = Vec::new();
            for _ in 0..50 {
                match laptop.call(b, request()).await {
                    Ok(_) => lost.push(false),
                    Err(Error::Lost(_)) => lost.push(true),
                    Err(error) => panic!("a lost call, not {error}"),
                }
            }
            lost
        };
        let first = lost(7).await;
        assert_eq!(first, lost(7).await);
        assert_ne!(first, lost(8).await);
        assert!(first.contains(&true) && first.contains(&false));

        let (network, laptop, [_, b]) = joined(0);
        let second = Duration::from_secs(1);
        network.delay(second..second);
        network.rate(Some(1000));
        let began = Instant::now();
        let bytes = Message {
            body: futures::stream::iter([Ok(vec![0; 1000].into())]).boxed(),
            ..request()
        };
        let answer = laptop.call(b, bytes).await.expect("an answer");
        assert_eq!(answer.body.count().await, 1);
        let took = began.elapsed();
        assert!(took >= 3 * second && took < 6 * second, "{took:?}");
    }
}
