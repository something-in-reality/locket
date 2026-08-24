//! The fold: a set of topics reduced into a state, replayed from offset zero
//! and optionally carried on live. Every reader of the log is one of these;
//! `publish` is the other verb.
//!
//! A live fold is a task that only reads. What acts on the state it writes runs
//! beside it on a pace of its own, and asks it one thing: whether it has read
//! ([`Position`]). A reader acts on the state its fold built and never on a
//! record of its own invention, so a record it published and has not folded
//! yet is a record it publishes again.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use crate::error::{Error, Result};
use futures_util::StreamExt;
use futures_util::future::poll_immediate;
use futures_util::stream::select_all;
use protocol::{Payload, Topic};
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::warn;

use crate::client::Encoded;
use crate::{Log, Published, Record};

/// How often [`Fold::follow`] reads its tail set while no record arrives.
///
/// A tail that ends leaves the set during a poll and yields nothing, so the
/// fold reads the set on this pace and learns of one whatever the surviving
/// tails are carrying.
const CHECK: Duration = Duration::from_secs(1);

type Handler<S> = Box<dyn FnMut(&mut S, Record<Encoded>) + Send>;

/// Where the fold beside a task has got to.
///
/// A fold runs as a task of its own and every reader of its state runs beside
/// it on a pace of its own; this is the one thing those tasks ask of the fold.
/// [`Fold::position`] hands it out before [`Fold::follow`] takes the fold over,
/// and the fold ending is what every wait here refuses with.
#[derive(Clone, Debug)]
pub struct Position {
    /// False until the replay reaches the head it began on, and rewritten at
    /// every batch folded whole since.
    read: watch::Receiver<bool>,
}

impl Position {
    /// Waits for the replay to reach the head it began on.
    ///
    /// The first pass beside a fold reads the state the log holds rather than
    /// an empty one.
    ///
    /// # Errors
    ///
    /// [`Error::Record`] when the fold ended.
    pub async fn replayed(&self) -> Result<()> {
        self.read
            .clone()
            .wait_for(|replayed| *replayed)
            .await
            .map_err(|_| ended_fold())?;
        Ok(())
    }

    /// Waits for the fold to read something it had not.
    ///
    /// The wake a task beside the fold takes besides its own pace, so an
    /// instruction another host published is acted on as it lands, and a
    /// record this task published is acted on once its own fold holds it.
    ///
    /// # Errors
    ///
    /// [`Error::Record`] when the fold ended.
    pub async fn changed(&mut self) -> Result<()> {
        self.read.changed().await.map_err(|_| ended_fold())
    }
}

/// Returns the error a fold that ended is to the tasks beside it.
fn ended_fold() -> Error {
    Error::record("expected the fold beside this reader to be running, found it ended")
}

struct Registration<S> {
    topic: Topic,
    handler: Handler<S>,
}

/// A reduction of the log into `S`.
///
/// One handler per topic, run either as the bounded [`replay`](Fold::replay) or
/// as [`follow`](Fold::follow), which replays and then keeps folding.
///
/// Handlers are a fold, never a transition: they see every record the topic
/// holds, in any order a redelivery can produce, so the state they build is a
/// function of the log and not of the reading. Everything derived from it is
/// a query over that state.
///
/// A record this reader cannot read whole — bytes that are not the message its
/// topic carries, a field carrying what this belmont does not read, or a
/// message a later belmont wrote — is warned about by topic and offset and
/// skipped, so one such record is skipped and logged rather than stalling
/// every reader of the log. The topics are `NeverExpire` and hosts are denied
/// purge, so a fold that failed on it would be a fold only the seed owner
/// could ever restart.
pub struct Fold<S> {
    state: S,
    registrations: Vec<Registration<S>>,
    /// What [`Fold::position`] hands the tasks beside this fold.
    read: watch::Sender<bool>,
}

/// Prints the registered topics: a handler is a closure, which carries no
/// `Debug`, and the state is not bound to one.
impl<S> fmt::Debug for Fold<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fold")
            .field("topics", &self.topics())
            .finish_non_exhaustive()
    }
}

impl<S> Fold<S> {
    /// Returns a fold over `state` with no topics registered.
    pub fn new(state: S) -> Self {
        Self {
            state,
            registrations: Vec::new(),
            read: watch::channel(false).0,
        }
    }

    /// Returns where this fold has got to, for the tasks that run beside it.
    ///
    /// Taken from the built fold, because [`Fold::follow`] takes the fold over.
    #[must_use]
    pub fn position(&self) -> Position {
        Position {
            read: self.read.subscribe(),
        }
    }

    /// Folds `M`'s topic into the state.
    #[must_use]
    pub fn on<M: Payload>(
        mut self,
        mut fold: impl FnMut(&mut S, Record<M>) + Send + 'static,
    ) -> Self {
        self.registrations.push(Registration {
            topic: M::TOPIC,
            handler: Box::new(move |state, record| {
                let offset = record.offset;
                match record.parse::<M>() {
                    Ok(record) => fold(state, record),
                    Err(e) => warn!(
                        topic = %M::TOPIC,
                        offset,
                        error = &e as &dyn std::error::Error,
                        "a record this belmont cannot read whole; skipped and logged, not folded"
                    ),
                }
            }),
        });
        self
    }

    /// Folds in every registered topic from offset zero to the head this
    /// call began on.
    ///
    /// The bounded read: the state derived from what the log holds now, and
    /// from nothing that lands while it is being read.
    ///
    /// Topics drain in registration order, one after the next, so a record
    /// published while an earlier topic folds is still read by a later one.
    /// A fold whose topics reference each other registers the referencing
    /// topic first, and every reference it observed then resolves against the
    /// drain that follows.
    ///
    /// # Errors
    ///
    /// [`Error::Fold`] when the fold takes no read, and whatever the drain
    /// of a topic refuses with.
    pub async fn replay(mut self, log: &Log) -> Result<S> {
        self.ready()?;
        for (registration, topic) in self.topics().into_iter().enumerate() {
            let (records, _) = log.drain(topic).await?;
            self.fold(registration, records);
        }
        Ok(self.state)
    }

    /// Replays, then keeps folding as records land, forever.
    ///
    /// The whole of the loop: nothing acts inside it, so it never stops
    /// advancing. What acts is a task beside it, reading the state this folds
    /// into and waiting on [`Fold::position`] for the places it needs.
    ///
    /// `consumer` names this reader at the broker; the fold commits no
    /// position, because its recovery is the replay.
    ///
    /// A batch folds whole before the position moves, so a record superseded
    /// inside one is never a state anything beside the fold reads.
    ///
    /// # Errors
    ///
    /// [`Error::Fold`] when the fold takes no read, and [`Error::Record`] when
    /// a tail stops arriving.
    pub async fn follow(mut self, log: &Log, consumer: &str) -> Result<()> {
        self.ready()?;
        let mut live = Vec::new();
        for (registration, topic) in self.topics().into_iter().enumerate() {
            // The replay's head is where the live read starts, so the
            // boundary holds whatever lands between the two: an absolute offset can
            // neither skip a record nor repeat one.
            let (records, next) = log.drain(topic).await?;
            self.fold(registration, records);
            // The registration rides with the tail it was opened for, so an
            // interleaved batch routes by construction.
            live.push(Box::pin(
                log.tail(consumer, topic, next)?
                    .map(move |record| (registration, record)),
            ));
        }
        let mut live = select_all(live);
        let tails = live.len();
        self.note();
        loop {
            // Every tail this fold reads must still be there on every pass:
            // `select_all` drops an exhausted stream and carries on with the
            // rest, so a tail that ended because the log stopped answering it
            // would leave the fold running on a log that stopped arriving.
            // Tearing the follow down is what makes the caller's retry replay
            // the whole of it afresh.
            //
            // The set is read on a pace of its own because the drop happens
            // inside a poll: a tail that ends while the surviving tails carry
            // nothing is observable between awaits and at no other moment.
            if live.len() < tails {
                return Err(ended(tails, live.len()));
            }
            let Ok(next) = tokio::time::timeout(CHECK, live.next()).await else {
                continue;
            };
            let Some((registration, record)) = next else {
                return Err(ended(tails, 0));
            };
            self.apply(registration, record);
            while let Some(Some((registration, record))) = poll_immediate(live.next()).await {
                self.apply(registration, record);
            }
            self.note();
        }
    }

    /// Publishes that the fold has read to the tasks beside it.
    ///
    /// Run once the replay reaches the head and once per batch folded whole,
    /// so every batch wakes a task waiting on
    /// [`Position::changed`](crate::Position::changed).
    fn note(&self) {
        self.read.send_replace(true);
    }

    /// Refuses a fold no read can run: it takes at least one topic, and one
    /// handler per topic.
    ///
    /// Two handlers claiming one topic is a construction error, refused here
    /// rather than resolved by table order. The mesh's ALPN table refuses
    /// the same way.
    fn ready(&self) -> Result<()> {
        if self.registrations.is_empty() {
            return Err(Error::fold(
                "expected at least one topic, found a fold with no handlers",
            ));
        }
        let mut seen = BTreeSet::new();
        for registration in &self.registrations {
            if !seen.insert(registration.topic) {
                return Err(Error::fold(format!(
                    "expected one handler per topic, found two on `{}`",
                    registration.topic
                )));
            }
        }
        Ok(())
    }

    /// Returns the registered topics, in the order [`Fold::replay`] and
    /// [`Fold::follow`] drain them.
    pub fn topics(&self) -> Vec<Topic> {
        self.registrations.iter().map(|r| r.topic).collect()
    }

    /// Folds every record of one registration's topic in.
    fn fold(&mut self, registration: usize, records: Vec<Record<Encoded>>) {
        for record in records {
            self.apply(registration, record);
        }
    }

    /// Hands one record to the registration whose topic it was read from: a
    /// topic carries one message type, so the read it arrived on is the whole
    /// of the routing.
    fn apply(&mut self, registration: usize, record: Record<Encoded>) {
        let Self {
            state,
            registrations,
            ..
        } = self;
        if let Some(registration) = registrations.get_mut(registration) {
            (registration.handler)(state, record);
        }
    }
}

/// A value the log's newest record for it decides: the fold every latest-wins
/// state is, and the one place supersession is decided.
///
/// What main is at, a host's newest `Deploy`, the newest `PathInfo` for a
/// store path. One partition totally orders a topic, so the offset decides and any
/// delivery order folds to one value.
///
/// The record is kept whole, so a state that compares publication time reads
/// [`Record::published`] rather than a copy of it carried in the payload, and
/// beside it the moment this reader first observed the record, which is what
/// every wait is measured from.
///
/// Every record it holds is one the log handed over, at the offset the broker
/// assigned it, so there is one kind of record here and one rule over it.
#[derive(Clone, Debug)]
pub struct Latest<T>(Option<Newest<T>>);

/// The newest record for a value, and when this reader first read it.
#[derive(Clone, Debug)]
struct Newest<T> {
    /// The record the log handed over.
    record: Record<T>,
    /// The runtime's monotonic clock at the moment this reader first read the
    /// record: the origin every wait over this value runs from, and the same
    /// clock every pace in the workspace is measured on.
    observed: Instant,
}

impl<T> Newest<T> {
    /// Returns `record` as the newest, observed now.
    fn read(record: Record<T>) -> Self {
        Newest {
            record,
            observed: Instant::now(),
        }
    }
}

/// Equal when the log decided them equal: the observation origin is this
/// reader's own and is no part of what the log says.
impl<T: PartialEq> PartialEq for Latest<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_ref().map(|newest| &newest.record)
            == other.0.as_ref().map(|newest| &newest.record)
    }
}

impl<T: Eq> Eq for Latest<T> {}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Latest(None)
    }
}

impl<T> Latest<T> {
    /// Folds one record in.
    ///
    /// The record at the highest offset wins, and one redelivered at the
    /// offset it already stands at folds to itself, origin included: a
    /// redelivery is the record already held, so it cannot restart a wait.
    pub fn observe(&mut self, record: Record<T>) {
        match &mut self.0 {
            Some(newest) if record.offset > newest.record.offset => {
                *newest = Newest::read(record);
            }
            Some(_) => {}
            None => self.0 = Some(Newest::read(record)),
        }
    }

    /// Returns the newest value, absent while the log holds no record for
    /// it.
    pub fn get(&self) -> Option<&T> {
        Some(&self.0.as_ref()?.record.payload)
    }

    /// Returns the newest record's publication time, which a state compares
    /// against another record's.
    pub fn published(&self) -> Option<Published> {
        Some(self.0.as_ref()?.record.published)
    }

    /// Returns how long since this reader first observed the newest record.
    ///
    /// The one quantity a wait is measured against: a monotonic duration this
    /// reader owns, never a broker instant subtracted from a host one. A
    /// reader that restarts observes afresh, which lengthens every wait it
    /// holds.
    pub fn elapsed(&self) -> Option<Duration> {
        Some(self.0.as_ref()?.observed.elapsed())
    }
}

/// Returns the error a shrunken tail set is, naming how many tails stopped
/// arriving.
fn ended(tails: usize, alive: usize) -> Error {
    Error::record(format!(
        "expected {tails} log tails, found {alive}; {} stopped arriving",
        tails - alive
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use identity::EndpointId;
    use prost::Message;
    use protocol::{Deploy, Event, Hash, PathInfo, Rev, StorePath, content_type};

    use super::*;
    use crate::fixture;

    // Returns the endpoint id derived from the one-byte key `n`.
    fn endpoint(n: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    // Returns the revision `n` names.
    fn rev(n: u8) -> Rev {
        format!("{n:02x}").repeat(20).parse().expect("a revision")
    }

    // Returns the store path `name` names, under the digest `n`.
    fn path(n: u8, name: &str) -> StorePath {
        format!("/nix/store/{}-{name}", digest(n))
            .parse()
            .expect("a store path")
    }

    // Returns the 32 nixbase32 characters `n` names.
    fn digest(n: u8) -> String {
        format!("{}{n:x}", "c".repeat(31))
    }

    // Returns a Deploy event placing `host` on `rev`.
    fn deploy(host: u8, rev: u8) -> Event {
        Deploy {
            endpoint: endpoint(host),
            rev: self::rev(rev),
            digest: Hash::from([host; 32]),
            store_path: path(rev, "toplevel"),
            apps: vec![],
            topology: None,
            closure: Hash::from([rev; 32]),
        }
        .into()
    }

    // Returns a PathInfo for the store path the digest `n` names.
    fn path_info(n: u8) -> PathInfo {
        PathInfo {
            store_path: path(n, "hi"),
            nar_hash: "sha256-x".into(),
            nar_size: 1,
            references: vec![],
            signatures: vec![],
            ca: None,
            blob: Hash::from([0x0b; 32]),
        }
    }

    // Returns the bytes an `M` is published as.
    fn encoded<M: Payload>(message: &M) -> Vec<u8> {
        M::Wire::from(message).encode_to_vec()
    }

    // Returns a record at `offset`, carrying `payload` under `content_type`.
    fn record(offset: u64, payload: Vec<u8>, content_type: &str) -> Record<Encoded> {
        Record {
            offset,
            published: Published::micros(100 + offset),
            payload: Encoded {
                content_type: Some(content_type.into()),
                bytes: payload,
            },
        }
    }

    // The newest system per host, by offset: the state every reader of the
    // event topic folds a Deploy to.
    type Newest = BTreeMap<EndpointId, Latest<StorePath>>;

    // Returns the fold that keeps the newest system per host.
    fn newest() -> Fold<Newest> {
        Fold::new(Newest::new()).on::<Event>(|seen: &mut Newest, record| {
            let (envelope, event) = record.into_parts();
            match event {
                Event::Deploy(deploy) => {
                    seen.entry(deploy.endpoint)
                        .or_default()
                        .observe(Record::from_parts(envelope, deploy.store_path));
                }
                Event::Head(_) | Event::Build(_) | Event::Status(_) | Event::Refusal(_) => {}
            }
        })
    }

    #[test]
    fn handler_folds_the_message_its_type_binds() {
        let mut fold = newest();
        fold.apply(
            0,
            record(0, encoded(&deploy(1, 1)), &content_type::<Event>()),
        );
        // A message this fold ignores folds to nothing.
        fold.apply(
            0,
            record(
                2,
                encoded(&Event::from(protocol::Head { rev: rev(1) })),
                &content_type::<Event>(),
            ),
        );
        // A trailing media-type parameter still names the message the topic
        // carries.
        fold.apply(
            0,
            record(
                3,
                encoded(&deploy(3, 1)),
                &format!("{}; charset=utf-8", content_type::<Event>()),
            ),
        );

        assert_eq!(
            fold.state.keys().copied().collect::<Vec<_>>(),
            [endpoint(1), endpoint(3)]
        );
    }

    // The topics never expire and no host may purge them, so a fold that failed
    // on one corrupt payload would stop every reader of the log until the seed
    // owner intervened. The records behind it still fold, including the topics
    // registered after the one carrying it.
    #[test]
    fn record_that_does_not_parse_is_skipped_not_folded() {
        let mut fold = Fold::new((Newest::new(), Vec::new()))
            .on::<Event>(|(seen, _): &mut (Newest, Vec<String>), record| {
                let (envelope, event) = record.into_parts();
                match event {
                    Event::Deploy(deploy) => {
                        seen.entry(deploy.endpoint)
                            .or_default()
                            .observe(Record::from_parts(envelope, deploy.store_path));
                    }
                    Event::Head(_) | Event::Build(_) | Event::Status(_) | Event::Refusal(_) => {}
                }
            })
            .on::<PathInfo>(|(_, paths): &mut (Newest, Vec<String>), record| {
                paths.push(record.payload.store_hash().to_string());
            });
        fold.fold(
            0,
            vec![
                // A payload that is not the message the topic carries.
                record(7, encoded(&path_info(1)), &content_type::<PathInfo>()),
                record(8, encoded(&deploy(1, 1)), &content_type::<Event>()),
            ],
        );
        fold.fold(
            1,
            vec![record(
                0,
                encoded(&path_info(2)),
                &content_type::<PathInfo>(),
            )],
        );
        assert_eq!(
            fold.state.0.keys().copied().collect::<Vec<_>>(),
            [endpoint(1)]
        );
        assert_eq!(fold.state.1, [digest(2)]);
    }

    #[test]
    fn ended_tail_names_how_many_tails_it_took() {
        let err = ended(2, 1).to_string();
        assert_eq!(err, "expected 2 log tails, found 1; 1 stopped arriving");
        assert!(ended(2, 0).to_string().contains("2 stopped arriving"));
    }

    // A replay is a fold over a whole topic, so redelivery and any order
    // converge. The handler is a fold and not a transition.
    #[test]
    fn redelivery_and_disorder_fold_to_the_same_state() {
        let records: Vec<Record<Encoded>> = [(1, 1), (2, 1), (1, 2)]
            .iter()
            .enumerate()
            .map(|(n, (host, rev))| {
                record(
                    n as u64,
                    encoded(&deploy(*host, *rev)),
                    &content_type::<Event>(),
                )
            })
            .collect();

        let mut ordered = newest();
        ordered.fold(0, records.clone());

        let mut shuffled = newest();
        let mut disordered: Vec<Record<Encoded>> = records.iter().rev().cloned().collect();
        disordered.extend(records);
        shuffled.fold(0, disordered);

        assert_eq!(ordered.state, shuffled.state);
        assert_eq!(
            ordered.state[&endpoint(1)].get(),
            Some(&path(2, "toplevel"))
        );
    }

    // Returns a handle on `broker`.
    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(broker.at()).await.unwrap()
    }

    #[tokio::test]
    async fn replay_folds_every_registered_topic() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish_all([&path_info(1)]).await.unwrap();
        log.publish_all(&[deploy(1, 1), deploy(2, 1)])
            .await
            .unwrap();
        let (paths, deployed) = Fold::new((Vec::new(), Vec::new()))
            .on::<PathInfo>(|(paths, _): &mut (Vec<String>, Vec<EndpointId>), record| {
                paths.push(record.payload.store_hash().to_string());
            })
            .on::<Event>(
                |(_, deployed): &mut (Vec<String>, Vec<EndpointId>), record| {
                    deployed_endpoints(deployed, record);
                },
            )
            .replay(&log)
            .await
            .unwrap();

        assert_eq!(paths, [digest(1)]);
        assert_eq!(deployed, [endpoint(1), endpoint(2)]);
    }

    // Topics drain in registration order, one whole topic at a time, so a
    // record published while an earlier topic folds is read by a later topic's
    // drain. A fold whose topics reference each other rests on it: registering
    // the referencing topic first makes every reference it observed resolve
    // against the drain that follows.
    #[tokio::test(flavor = "multi_thread")]
    async fn replay_drains_topics_in_registration_order() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish_all([&deploy(1, 1)]).await.unwrap();

        // Published from inside the first topic's handler, which is to say
        // between the two drains.
        let publisher = scratch(&broker).await;
        let (paths, deployed) = Fold::new((Vec::new(), Vec::new()))
            .on::<Event>(
                move |(_, deployed): &mut (Vec<String>, Vec<EndpointId>), record| {
                    deployed_endpoints(deployed, record);
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current()
                            .block_on(publisher.publish_all([&path_info(1)]))
                    })
                    .unwrap();
                },
            )
            .on::<PathInfo>(|(paths, _): &mut (Vec<String>, Vec<EndpointId>), record| {
                paths.push(record.payload.store_hash().to_string());
            })
            .replay(&log)
            .await
            .unwrap();

        assert_eq!(deployed, [endpoint(1)]);
        assert_eq!(
            paths,
            [digest(1)],
            "the second drain reads what the first topic's fold published"
        );
    }

    // The state a fold writes, read by the task beside it. Every reader of a
    // live fold holds this shape.
    type Shared<S> = std::sync::Arc<std::sync::Mutex<S>>;

    // Returns what the shared state holds right now.
    fn read<S: Clone>(state: &Shared<S>) -> S {
        state.lock().expect("the shared state").clone()
    }

    // The live half neither repeats what the replay folded nor skips what
    // landed between the two, and the position says which of the two a reader
    // is looking at.
    #[tokio::test]
    async fn follow_folds_the_replays_head_and_then_every_batch() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish_all([&deploy(1, 1)]).await.unwrap();

        let publisher = scratch(&broker).await;
        let feed = tokio::spawn(async move {
            for host in [2, 3] {
                tokio::time::sleep(Duration::from_millis(150)).await;
                publisher.publish_all([&deploy(host, 1)]).await?;
            }
            Ok::<(), Error>(())
        });

        let seen: Shared<Vec<EndpointId>> = Shared::default();
        let fold =
            Fold::new(seen.clone()).on::<Event>(|seen: &mut Shared<Vec<EndpointId>>, record| {
                deployed_endpoints(&mut seen.lock().expect("the shared state"), record);
            });
        let mut at = fold.position();
        tokio::select! {
            result = fold.follow(&log, "follower") => result.unwrap(),
            () = async {
                // The replay's head: exactly the record that existed before the
                // follow began.
                at.replayed().await.unwrap();
                assert_eq!(read(&seen), [endpoint(1)]);
                while read(&seen).len() < 3 {
                    at.changed().await.unwrap();
                }
                assert_eq!(read(&seen), [endpoint(1), endpoint(2), endpoint(3)]);
            } => {}
        }
        feed.await.unwrap().unwrap();
    }

    // A publisher's guard is its own fold: a record it published and has not
    // read back is a record it may publish again, and one it has read back is
    // one it acts on rather than writes again. The fold's read is the wake
    // that carries a publisher from the first state to the second.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_publisher_acts_on_the_record_its_own_fold_read_back() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let publisher = scratch(&broker).await;

        let seen: Shared<Vec<EndpointId>> = Shared::default();
        let fold =
            Fold::new(seen.clone()).on::<Event>(|seen: &mut Shared<Vec<EndpointId>>, record| {
                deployed_endpoints(&mut seen.lock().expect("the shared state"), record);
            });
        let mut at = fold.position();
        tokio::select! {
            result = fold.follow(&log, "waiter") => result.unwrap(),
            () = async {
                at.replayed().await.unwrap();
                assert!(read(&seen).is_empty());
                publisher.publish(&deploy(4, 1)).await.unwrap();
                while read(&seen).is_empty() {
                    at.changed().await.unwrap();
                }
                assert_eq!(read(&seen), [endpoint(4)]);
            } => {}
            () = tokio::time::sleep(Duration::from_secs(30)) => {
                panic!("the fold never read the record the publisher wrote")
            }
        }
    }

    // `select_all` drops an exhausted stream inside a poll and keeps polling
    // the rest, so a fold whose busy tail ended learns of it between awaits
    // and at no other moment: with the surviving topic carrying nothing, a
    // fold that only looked when a record arrived would never look again.
    // Tearing down is what makes the round replay against the log that is
    // there.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ended_tail_tears_the_fold_down_while_its_other_topic_is_silent() {
        let mut broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish_all(&[deploy(1, 1), deploy(2, 1)])
            .await
            .unwrap();

        // Two topics, and nothing produces to `path-info`: only the event
        // tail ends.
        let seen: Shared<Vec<EndpointId>> = Shared::default();
        let fold = Fold::new(seen.clone())
            .on::<Event>(|seen: &mut Shared<Vec<EndpointId>>, record| {
                deployed_endpoints(&mut seen.lock().expect("the shared state"), record);
            })
            .on::<PathInfo>(|_: &mut Shared<Vec<EndpointId>>, _| {});
        let at = fold.position();
        tokio::select! {
            result = fold.follow(&log, "two topics") => {
                let err = result.expect_err("the fold ran on with a tail that ended").to_string();
                assert_eq!(err, "expected 2 log tails, found 1; 1 stopped arriving");
            }
            () = async {
                at.replayed().await.unwrap();
                assert_eq!(read(&seen), [endpoint(1), endpoint(2)]);
                broker.wipe();
                scratch(&broker).await.publish_all([&deploy(3, 1)]).await.unwrap();
                tokio::time::sleep(Duration::from_mins(1)).await;
            } => panic!("the fold never observed its ended tail"),
        }
    }

    // A fold that ended is what every task beside it is waiting on, so the
    // wait refuses rather than hanging on a state nothing writes.
    #[tokio::test]
    async fn a_wait_on_a_fold_that_ended_is_refused() {
        let fold = Fold::new(Vec::new()).on::<Event>(deployed_endpoints);
        let mut at = fold.position();
        drop(fold);
        for err in [
            at.replayed().await.unwrap_err(),
            at.changed().await.unwrap_err(),
        ] {
            assert_eq!(
                err.to_string(),
                "expected the fold beside this reader to be running, found it ended"
            );
        }
    }

    // Folds every Deploy's endpoint in, in log order: the handler the
    // replay and follow tests share.
    fn deployed_endpoints(seen: &mut Vec<EndpointId>, record: Record<Event>) {
        match record.payload {
            Event::Deploy(deploy) => seen.push(deploy.endpoint),
            Event::Head(_) | Event::Build(_) | Event::Status(_) | Event::Refusal(_) => {}
        }
    }

    // The live half routes a record by the tail it arrived on. The replay above
    // reads its topics in loop order, so it would pass with the live seam wired
    // to the wrong registration; this one interleaves live publishes on two
    // topics from publishers of their own and asserts both handlers.
    // Both topics, as the interleaved follow below folds them.
    type Seen = (Vec<EndpointId>, Vec<String>);

    #[tokio::test(flavor = "multi_thread")]
    async fn live_record_reaches_the_handler_of_the_topic_it_arrived_on() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let events = scratch(&broker).await;
        let path_infos = scratch(&broker).await;

        let feed = tokio::spawn(async move {
            for n in [1u8, 2] {
                tokio::time::sleep(Duration::from_millis(100)).await;
                events.publish_all([&deploy(n, 1)]).await?;
                path_infos.publish_all([&path_info(n)]).await?;
            }
            Ok::<(), Error>(())
        });

        let seen: Shared<Seen> = Shared::default();
        let fold = Fold::new(seen.clone())
            .on::<Event>(|seen: &mut Shared<Seen>, record| {
                deployed_endpoints(&mut seen.lock().expect("the shared state").0, record);
            })
            .on::<PathInfo>(|seen: &mut Shared<Seen>, record| {
                seen.lock()
                    .expect("the shared state")
                    .1
                    .push(record.payload.store_hash().to_string());
            });
        let mut at = fold.position();
        let both = async {
            at.replayed().await.unwrap();
            loop {
                let (deployed, paths) = read(&seen);
                if deployed.len() == 2 && paths.len() == 2 {
                    assert_eq!(deployed, [endpoint(1), endpoint(2)]);
                    assert_eq!(paths, [digest(1), digest(2)]);
                    return;
                }
                at.changed().await.unwrap();
            }
        };
        tokio::select! {
            result = fold.follow(&log, "interleaved") => result.unwrap(),
            () = both => {}
            () = tokio::time::sleep(Duration::from_secs(30)) => {
                panic!("a live record never reached its own handler")
            }
        }
        feed.await.unwrap().unwrap();
    }

    #[test]
    fn latest_value_is_the_one_at_the_highest_offset() {
        let mut latest = Latest::default();
        assert_eq!(latest.get(), None);
        assert_eq!(latest.published(), None);

        for (offset, value) in [(2, "two"), (0, "zero"), (2, "two"), (1, "one")] {
            latest.observe(Record {
                offset,
                published: Published::micros(100 + offset),
                payload: value,
            });
        }
        assert_eq!(latest.get(), Some(&"two"));
        // The envelope is kept whole: the publication time a state compares
        // is the winning record's own.
        assert_eq!(latest.published(), Some(Published::micros(102)));
    }

    // Two registrations claiming one topic is a construction error, refused
    // rather than resolved by table order. A second registration added to a
    // fold would otherwise never run and never report it.
    #[tokio::test]
    async fn two_handlers_claiming_one_topic_are_refused() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let twice = || {
            Fold::new(0usize)
                .on::<Event>(|n: &mut usize, _| *n += 1)
                .on::<Event>(|n: &mut usize, _| *n += 10)
        };
        for err in [
            twice().replay(&log).await.unwrap_err(),
            twice().follow(&log, "doubled").await.unwrap_err(),
        ] {
            assert_eq!(
                err.to_string(),
                "expected one handler per topic, found two on `event`"
            );
        }
    }

    // A fold with no handlers reads nothing, so both reads refuse it rather
    // than one refusing and the other answering the initial state.
    #[tokio::test]
    async fn fold_with_no_handlers_is_refused() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        for err in [
            Fold::new(()).replay(&log).await.unwrap_err(),
            Fold::new(()).follow(&log, "nobody").await.unwrap_err(),
        ] {
            assert_eq!(
                err.to_string(),
                "expected at least one topic, found a fold with no handlers"
            );
        }
    }
}
