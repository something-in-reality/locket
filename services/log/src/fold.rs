//! The fold: a set of topics reduced into a state, replayed from offset zero
//! and optionally carried on live. Every reader of the log is one of these;
//! `publish` is the other verb.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use crate::error::{Error, Result};
use futures_util::StreamExt;
use futures_util::future::poll_immediate;
use futures_util::stream::select_all;
use protocol::Payload;
use tracing::warn;

use crate::client::Encoded;
use crate::{Log, Published, Record};

/// Why a derivation ran: the replay reaching the head, a live batch folded in,
/// or [`Fold::follow`]'s pace firing with nothing new.
///
/// A handler keys retry work on the trigger, so a busy log never drives retries
/// without delay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The replay reached the head the read began on.
    ReplayComplete,
    /// A batch of live records folded in.
    Batch,
    /// [`Fold::follow`]'s pace fired with nothing new.
    Tick,
}

type Handler<S> = Box<dyn FnMut(&mut S, Record<Encoded>) + Send>;

struct Registration<S> {
    topic: &'static str,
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
/// A record that does not parse as the message its topic carries is
/// corruption: it is warned about by topic and offset and skipped, so one
/// malformed payload is skipped and logged rather than stalling every reader
/// of the log. The topics are `NeverExpire` and hosts are denied purge, so a
/// fold that failed on it would be a fold only the seed owner could ever
/// restart.
pub struct Fold<S> {
    state: S,
    registrations: Vec<Registration<S>>,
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
                        topic = M::TOPIC,
                        offset,
                        error = &e as &dyn std::error::Error,
                        "a record is not the message its topic carries; skipped and logged, not folded"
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
    /// `derive` runs once when the replay reaches the head, once after every
    /// batch, and, when `pace` is given, once per tick while nothing lands. A
    /// batch folds whole, so a record superseded inside one never derives. Each
    /// run is told its [`Trigger`]: retry work keys on [`Trigger::Tick`] (and
    /// [`Trigger::ReplayComplete`], the fresh start), never on the batches
    /// other hosts' records drive, so a busy log cannot retry without delay.
    /// `consumer` names this reader at the broker; the fold commits no
    /// position, because its recovery is the replay.
    ///
    /// The refusal is the caller's: a fold carries whatever `derive` refuses
    /// with, and the log's own refusals convert into it.
    ///
    /// # Errors
    ///
    /// [`Error::Fold`] when the fold takes no read, [`Error::Record`] when a
    /// tail stops arriving, and whatever `derive` refuses with.
    pub async fn follow<E: From<Error>>(
        mut self,
        log: &Log,
        consumer: &str,
        pace: Option<Duration>,
        mut derive: impl AsyncFnMut(&mut S, Trigger) -> Result<(), E>,
    ) -> Result<(), E> {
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
        let mut pace = pace.map(|tick| {
            let mut pace = tokio::time::interval_at(tokio::time::Instant::now() + tick, tick);
            // A long derive must not be followed by a burst of catch-up ticks.
            pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            pace
        });
        let mut trigger = Trigger::ReplayComplete;
        loop {
            // Every tail this fold reads must still be there on every pass:
            // `select_all` drops an exhausted stream and carries on with the
            // rest, so a tail that ended because the log stopped answering it
            // would leave the fold running on a log that stopped arriving.
            // The check stands above `derive` so every pass clears it,
            // whether a batch or a tick woke the loop. Tearing the follow down
            // is what makes the caller's retry replay the whole of it afresh.
            if live.len() < tails {
                return Err(ended(tails, live.len()).into());
            }
            derive(&mut self.state, trigger).await?;
            let landed = match pace.as_mut() {
                // Biased: a record that landed outranks the pace, so a record
                // waiting to be folded is never left for the next tick.
                Some(pace) => tokio::select! {
                    biased;
                    record = live.next() => record,
                    _ = pace.tick() => {
                        trigger = Trigger::Tick;
                        continue;
                    }
                },
                None => live.next().await,
            };
            let Some((registration, record)) = landed else {
                return Err(ended(tails, 0).into());
            };
            self.apply(registration, record);
            while let Some(Some((registration, record))) = poll_immediate(live.next()).await {
                self.apply(registration, record);
            }
            trigger = Trigger::Batch;
        }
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
    pub fn topics(&self) -> Vec<&'static str> {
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
/// The record is kept whole, so a state that reads publication time reads
/// [`Record::published`] rather than a copy of it carried in the payload.
///
/// Every record it holds is the broker's. A reader folding a record it just
/// published folds the position [`Log::publish`] answered with, so there is
/// one kind of record here and one rule over it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Latest<T>(Option<Record<T>>);

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Latest(None)
    }
}

impl<T> Latest<T> {
    /// Folds one record in.
    ///
    /// The record at the highest offset wins, and one redelivered at the
    /// offset it already stands at folds to itself.
    pub fn observe(&mut self, record: Record<T>) {
        if self
            .0
            .as_ref()
            .is_none_or(|have| record.offset >= have.offset)
        {
            self.0 = Some(record);
        }
    }

    /// Returns the newest value, absent while the log holds no record for
    /// it.
    pub fn get(&self) -> Option<&T> {
        Some(&self.0.as_ref()?.payload)
    }

    /// Returns the newest record's publication time, which a state measures a
    /// wait from.
    pub fn published(&self) -> Option<Published> {
        Some(self.0.as_ref()?.published)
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

    use identity::EndpointId;
    use prost::Message;
    use protocol::{Deploy, Event, PathInfo, content_type, event, output};

    use super::*;
    use crate::fixture;

    // Returns the endpoint id derived from the one-byte key `n`.
    fn endpoint(n: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    // Returns a Deploy event placing `host` on `rev`.
    fn deploy(host: u8, rev: &str) -> Event {
        Deploy {
            endpoint: endpoint(host).as_bytes().to_vec(),
            rev: rev.into(),
            digest: vec![host; 32],
            store_path: format!("/nix/store/{rev}-toplevel"),
            apps: vec![],
            secrets: vec![],
            topology: None,
        }
        .into()
    }

    // Returns a PathInfo for the store path `store_hash` names.
    fn path_info(store_hash: &str) -> PathInfo {
        PathInfo {
            store_path: format!("/nix/store/{store_hash}-hi"),
            store_hash: store_hash.into(),
            nar_hash: "sha256-x".into(),
            nar_size: 1,
            references: vec![],
            signatures: vec![],
            ca: None,
            blob: vec![0x0b; 32],
        }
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
    type Newest = BTreeMap<EndpointId, Latest<String>>;

    // Returns the fold that keeps the newest system per host.
    fn newest() -> Fold<Newest> {
        Fold::new(Newest::new()).on::<Event>(|seen: &mut Newest, record| {
            let (envelope, event) = record.into_parts();
            match event.kind {
                Some(event::Kind::Deploy(deploy)) => {
                    let Ok(endpoint) = deploy.endpoint() else {
                        return;
                    };
                    seen.entry(endpoint)
                        .or_default()
                        .observe(Record::from_parts(envelope, deploy.store_path));
                }
                Some(
                    event::Kind::Head(_)
                    | event::Kind::Build(_)
                    | event::Kind::Status(_)
                    | event::Kind::Refusal(_),
                ) => {}
                None => tracing::trace!(offset = envelope.offset, "an event this belmont predates"),
            }
        })
    }

    #[test]
    fn handler_folds_the_message_its_type_binds() {
        let mut fold = newest();
        fold.apply(
            0,
            record(
                0,
                deploy(1, "rev-1").encode_to_vec(),
                &content_type::<Event>(),
            ),
        );
        // A message this fold ignores folds to nothing.
        fold.apply(
            0,
            record(
                2,
                Event::from(protocol::Head {
                    rev: "rev-1".into(),
                })
                .encode_to_vec(),
                &content_type::<Event>(),
            ),
        );
        // A trailing media-type parameter still names the message the topic
        // carries.
        fold.apply(
            0,
            record(
                3,
                deploy(3, "rev-1").encode_to_vec(),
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
                match event.kind {
                    Some(event::Kind::Deploy(deploy)) => {
                        if let Ok(endpoint) = deploy.endpoint() {
                            seen.entry(endpoint)
                                .or_default()
                                .observe(Record::from_parts(envelope, deploy.store_path));
                        }
                    }
                    Some(
                        event::Kind::Head(_)
                        | event::Kind::Build(_)
                        | event::Kind::Status(_)
                        | event::Kind::Refusal(_),
                    )
                    | None => {}
                }
            })
            .on::<PathInfo>(|(_, paths): &mut (Newest, Vec<String>), record| {
                paths.push(record.payload.store_hash);
            });
        fold.fold(
            0,
            vec![
                // A payload that is not the message the topic carries.
                record(
                    7,
                    path_info("aa").encode_to_vec(),
                    &content_type::<PathInfo>(),
                ),
                record(
                    8,
                    deploy(1, "rev-1").encode_to_vec(),
                    &content_type::<Event>(),
                ),
            ],
        );
        fold.fold(
            1,
            vec![record(
                0,
                path_info("bb").encode_to_vec(),
                &content_type::<PathInfo>(),
            )],
        );
        assert_eq!(
            fold.state.0.keys().copied().collect::<Vec<_>>(),
            [endpoint(1)]
        );
        assert_eq!(fold.state.1, ["bb"]);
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
        let records: Vec<Record<Encoded>> = [(1, "rev-1"), (2, "rev-1"), (1, "rev-2")]
            .iter()
            .enumerate()
            .map(|(n, (host, rev))| {
                record(
                    n as u64,
                    deploy(*host, rev).encode_to_vec(),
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
            ordered.state[&endpoint(1)].get().map(String::as_str),
            Some("/nix/store/rev-2-toplevel")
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
        log.publish(&path_info("aa")).await.unwrap();
        for host in [1, 2] {
            log.publish(&deploy(host, "rev-1")).await.unwrap();
        }
        // A topic the fold does not read, so replaying it would be a bug.
        log.publish(&protocol::Output {
            digest: vec![1; 32],
            kind: Some(output::Kind::End(protocol::End {})),
        })
        .await
        .unwrap();

        let (paths, deployed) = Fold::new((Vec::new(), Vec::new()))
            .on::<PathInfo>(|(paths, _): &mut (Vec<String>, Vec<EndpointId>), record| {
                paths.push(record.payload.store_hash);
            })
            .on::<Event>(
                |(_, deployed): &mut (Vec<String>, Vec<EndpointId>), record| {
                    deployed_endpoints(deployed, record);
                },
            )
            .replay(&log)
            .await
            .unwrap();

        assert_eq!(paths, ["aa"]);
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
        log.publish(&deploy(1, "rev-1")).await.unwrap();

        // Published from inside the first topic's handler, which is to say
        // between the two drains.
        let publisher = scratch(&broker).await;
        let (paths, deployed) = Fold::new((Vec::new(), Vec::new()))
            .on::<Event>(
                move |(_, deployed): &mut (Vec<String>, Vec<EndpointId>), record| {
                    deployed_endpoints(deployed, record);
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current()
                            .block_on(publisher.publish(&path_info("aa")))
                    })
                    .unwrap();
                },
            )
            .on::<PathInfo>(|(paths, _): &mut (Vec<String>, Vec<EndpointId>), record| {
                paths.push(record.payload.store_hash);
            })
            .replay(&log)
            .await
            .unwrap();

        assert_eq!(deployed, [endpoint(1)]);
        assert_eq!(
            paths,
            ["aa"],
            "the second drain reads what the first topic's fold published"
        );
    }

    // The live half neither repeats what the replay folded nor skips what
    // landed between the two.
    #[tokio::test]
    async fn follow_derives_at_the_head_and_after_every_batch() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish(&deploy(1, "rev-1")).await.unwrap();

        let publisher = scratch(&broker).await;
        let feed = tokio::spawn(async move {
            for host in [2, 3] {
                tokio::time::sleep(Duration::from_millis(150)).await;
                publisher.publish(&deploy(host, "rev-1")).await?;
            }
            Ok::<(), Error>(())
        });

        // Every derivation records the state it saw; the fold stops once the
        // state is whole, which only happens if nothing was skipped.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let follow = Fold::new(Vec::new())
            .on::<Event>(deployed_endpoints)
            .follow(
                &log,
                "follower",
                None,
                async |seen: &mut Vec<EndpointId>, _| {
                    tx.send(seen.clone()).expect("the receiver");
                    Ok::<(), Error>(())
                },
            );
        tokio::select! {
            result = follow => result.unwrap(),
            () = async {
                let mut derivations = Vec::new();
                while let Some(seen) = rx.recv().await {
                    derivations.push(seen);
                    if derivations.last().is_some_and(|seen| seen.len() == 3) {
                        break;
                    }
                }
                // The first derivation is the replay's head: exactly the record
                // that existed before the follow began.
                assert_eq!(derivations.first().unwrap(), &[endpoint(1)]);
                assert_eq!(
                    derivations.last().unwrap(),
                    &[endpoint(1), endpoint(2), endpoint(3)]
                );
            } => {}
        }
        feed.await.unwrap().unwrap();
    }

    // Folds every Deploy's endpoint in, in log order: the handler the
    // replay and follow tests share.
    fn deployed_endpoints(seen: &mut Vec<EndpointId>, record: Record<Event>) {
        match record.payload.kind {
            Some(event::Kind::Deploy(deploy)) => {
                if let Ok(endpoint) = deploy.endpoint() {
                    seen.push(endpoint);
                }
            }
            Some(
                event::Kind::Head(_)
                | event::Kind::Build(_)
                | event::Kind::Status(_)
                | event::Kind::Refusal(_),
            )
            | None => {}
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
        let hash = |n: u8| format!("{}{n:x}", "c".repeat(31));

        let feed = tokio::spawn(async move {
            for n in [1u8, 2] {
                tokio::time::sleep(Duration::from_millis(100)).await;
                events.publish(&deploy(n, "rev-1")).await?;
                path_infos
                    .publish(&path_info(&format!("{}{n:x}", "c".repeat(31))))
                    .await?;
            }
            Ok::<(), Error>(())
        });

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let follow = Fold::new(Seen::default())
            .on::<Event>(|(deployed, _): &mut Seen, record| {
                deployed_endpoints(deployed, record);
            })
            .on::<PathInfo>(|(_, paths): &mut Seen, record| {
                paths.push(record.payload.store_hash);
            })
            .follow(&log, "interleaved", None, async |seen: &mut Seen, _| {
                tx.send(seen.clone()).expect("the receiver");
                Ok::<(), Error>(())
            });
        let read = async {
            while let Some((deployed, paths)) = rx.recv().await {
                if deployed.len() == 2 && paths.len() == 2 {
                    assert_eq!(deployed, [endpoint(1), endpoint(2)]);
                    assert_eq!(paths, [hash(1), hash(2)]);
                    return;
                }
            }
            panic!("the follow ended before both topics folded");
        };
        tokio::select! {
            result = follow => result.unwrap(),
            () = read => {}
            () = tokio::time::sleep(Duration::from_secs(30)) => {
                panic!("a live record never reached its own handler")
            }
        }
        feed.await.unwrap().unwrap();
    }

    // A follower with nothing landing still derives, and is told so. Every
    // follow retry loop hangs off this.
    #[tokio::test]
    async fn tick_derives_while_nothing_arrives() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish(&deploy(1, "rev-1")).await.unwrap();

        let publisher = scratch(&broker).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let follow = Fold::new(Vec::new())
            .on::<Event>(deployed_endpoints)
            .follow(
                &log,
                "ticker",
                Some(Duration::from_millis(100)),
                async |seen: &mut Vec<EndpointId>, trigger| {
                    tx.send((trigger, seen.len())).expect("the receiver");
                    Ok::<(), Error>(())
                },
            );
        tokio::select! {
            result = follow => result.unwrap(),
            () = async {
                let (trigger, seen) = rx.recv().await.unwrap();
                assert_eq!((trigger, seen), (Trigger::ReplayComplete, 1));
                // Nothing lands; the pace fires anyway.
                let (trigger, seen) = rx.recv().await.unwrap();
                assert_eq!((trigger, seen), (Trigger::Tick, 1));
                // A record lands; the next derive is its batch.
                publisher.publish(&deploy(1, "rev-2")).await.unwrap();
                loop {
                    let (trigger, seen) = rx.recv().await.unwrap();
                    if trigger == Trigger::Batch {
                        assert_eq!(seen, 2);
                        break;
                    }
                    assert_eq!((trigger, seen), (Trigger::Tick, 1));
                }
            } => {}
        }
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
            twice()
                .follow(&log, "doubled", None, async |_: &mut usize, _| Ok(()))
                .await
                .unwrap_err(),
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
            Fold::new(())
                .follow(&log, "nobody", None, async |(), _| Ok(()))
                .await
                .unwrap_err(),
        ] {
            assert_eq!(
                err.to_string(),
                "expected at least one topic, found a fold with no handlers"
            );
        }
    }
}
