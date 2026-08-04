//! The fold: a set of topics reduced into a state, replayed from offset zero
//! and optionally carried on live. Every reader of the log is one of these;
//! `publish` is the other verb.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Result, bail};
use futures_util::StreamExt;
use futures_util::future::poll_immediate;
use futures_util::stream::select_all;
use protocol::{Payload, message_name};
use tracing::warn;

use crate::{Cursor, Event, Log};

/// Why a derivation ran: the replay reaching the head, a live batch folded
/// in, or [`Fold::follow`]'s pace firing with nothing new — the trigger a
/// deriver keys retry work on, so a busy log never drives retries without
/// delay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    ReplayComplete,
    Batch,
    Tick,
}

/// A folded message and where it sat on the log: `offset` is the order the
/// log assigned it — one partition, so it totally orders a topic — and
/// `timestamp` is its publication time in μs.
pub struct Fact<M> {
    pub message: M,
    pub offset: u64,
    pub timestamp: u64,
}

type Handler<S> = Box<dyn FnMut(&mut S, &Event) + Send>;

struct Registration<S> {
    topic: &'static str,
    /// The protobuf full name the content type must carry.
    message: String,
    handler: Handler<S>,
}

/// A reduction of the log into `S`: one handler per (topic, message), run
/// either as the bounded [`replay`](Fold::replay) or as
/// [`follow`](Fold::follow), which replays and then keeps folding.
///
/// Handlers are a fold, never a transition: they see every fact the topic
/// holds, in any order a redelivery can produce, so the state they build is a
/// function of the log and not of the reading. Everything derived from it is
/// a query over that state.
///
/// An event whose content type no handler claims is not this fold's business
/// and is skipped — a topic outlives the messages any one reader knows. An
/// event whose content type names a claimed message and does not decode as it
/// is corruption: it is warned about by topic and offset and skipped, so one
/// malformed payload is skipped and logged rather than stalling every reader
/// of the log. The topics are `NeverExpire` and hosts are denied purge, so a
/// fold that failed on it would be a fold only the seed owner could ever
/// restart.
pub struct Fold<S> {
    state: S,
    registrations: Vec<Registration<S>>,
}

impl<S> Fold<S> {
    pub fn new(state: S) -> Self {
        Self {
            state,
            registrations: Vec::new(),
        }
    }

    /// Fold every `M` published to `topic` into the state.
    pub fn on<M: Payload>(
        mut self,
        topic: &'static str,
        mut fold: impl FnMut(&mut S, Fact<M>) + Send + 'static,
    ) -> Self {
        self.registrations.push(Registration {
            topic,
            message: M::full_name(),
            handler: Box::new(move |state, event| {
                let message = match M::decode(event.payload.as_slice()) {
                    Ok(message) => message,
                    Err(e) => {
                        warn!(
                            topic,
                            offset = event.offset,
                            message = M::full_name(),
                            error = %e,
                            "a fact is not the message it names — skipped and logged, not folded"
                        );
                        return;
                    }
                };
                fold(
                    state,
                    Fact {
                        message,
                        offset: event.offset,
                        timestamp: event.timestamp,
                    },
                );
            }),
        });
        self
    }

    /// Every registered topic from offset zero to the head this call began
    /// on, folded in. The bounded read: the state derived from what the log
    /// holds now, and from nothing that lands while it is being read.
    pub async fn replay(mut self, log: &Log) -> Result<S> {
        self.claimed_once()?;
        for topic in self.topics() {
            let (events, _) = log.drain(topic).await?;
            self.fold(&events);
        }
        Ok(self.state)
    }

    /// [`replay`](Fold::replay), then keep folding as facts land, forever.
    ///
    /// `derive` runs once when the replay reaches the head, once after every
    /// batch — a batch folds whole, so a fact superseded inside one never
    /// derives — and, when `pace` is given, once per tick while nothing
    /// lands. Each run is told its [`Trigger`]: retry work keys on
    /// [`Trigger::Tick`] (and [`Trigger::ReplayComplete`], the fresh start),
    /// never on the batches other hosts' facts drive, so a busy log cannot
    /// retry without delay. `consumer` names this reader at the broker; the fold commits
    /// no position, because its recovery is the replay.
    pub async fn follow(
        mut self,
        log: &Log,
        consumer: &str,
        pace: Option<Duration>,
        mut derive: impl AsyncFnMut(&mut S, Trigger) -> Result<()>,
    ) -> Result<()> {
        if self.registrations.is_empty() {
            bail!(
                "this fold registered no handlers; a fold claims at least one \
                 (topic, message) pair — register one with Fold::on"
            );
        }
        self.claimed_once()?;
        let mut live = Vec::new();
        for topic in self.topics() {
            // The replay's head is where the live read starts, so the
            // boundary holds whatever lands between the two: an absolute offset can
            // neither skip a fact nor repeat one.
            let (events, next) = log.drain(topic).await?;
            self.fold(&events);
            live.push(Box::pin(log.consume(consumer, topic, Cursor::At(next))?));
        }
        let mut live = select_all(live);
        // Every tail this fold reads must still be there on every pass:
        // `select_all` drops an exhausted stream and carries on with the
        // rest, so a tail that ended — the log stopped answering it — would
        // leave the deriver ticking forever on a log that stopped arriving.
        // Tearing the follow down is what makes the caller's retry replay
        // the whole of it afresh.
        let tails = live.len();
        let mut pace = pace.map(|tick| {
            let mut pace = tokio::time::interval_at(tokio::time::Instant::now() + tick, tick);
            // A long derive must not be followed by a burst of catch-up ticks.
            pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            pace
        });
        let mut trigger = Trigger::ReplayComplete;
        loop {
            derive(&mut self.state, trigger).await?;
            let event = match pace.as_mut() {
                Some(pace) => tokio::select! {
                    event = live.next() => event,
                    _ = pace.tick() => {
                        trigger = Trigger::Tick;
                        continue;
                    }
                },
                None => live.next().await,
            };
            let Some(event) = event else {
                return Err(ended(tails, 0));
            };
            self.apply(&event);
            while let Some(Some(event)) = poll_immediate(live.next()).await {
                self.apply(&event);
            }
            if live.len() < tails {
                return Err(ended(tails, live.len()));
            }
            trigger = Trigger::Batch;
        }
    }

    /// One handler per (topic, message): two claiming the same pair is a
    /// construction error, refused here rather than resolved by table order —
    /// the mesh's ALPN table refuses the same way.
    fn claimed_once(&self) -> Result<()> {
        let mut seen = BTreeSet::new();
        for registration in &self.registrations {
            if !seen.insert((registration.topic, registration.message.as_str())) {
                bail!(
                    "two handlers claim `{}` on `{}`; a fold takes one handler per \
                     (topic, message) — drop the duplicate Fold::on",
                    registration.message,
                    registration.topic
                );
            }
        }
        Ok(())
    }

    /// The registered topics, each once, in registration order.
    fn topics(&self) -> Vec<&'static str> {
        let mut seen = BTreeSet::new();
        self.registrations
            .iter()
            .map(|r| r.topic)
            .filter(|topic| seen.insert(*topic))
            .collect()
    }

    fn fold(&mut self, events: &[Event]) {
        events.iter().for_each(|event| self.apply(event));
    }

    fn apply(&mut self, event: &Event) {
        let Some(name) = event.content_type.as_deref().and_then(message_name) else {
            return;
        };
        let Self {
            state,
            registrations,
        } = self;
        if let Some(registration) = registrations
            .iter_mut()
            .find(|r| r.topic == event.topic && r.message == name)
        {
            (registration.handler)(state, event);
        }
    }
}

/// The error a shrunken tail set is, naming how many tails stopped arriving.
fn ended(tails: usize, alive: usize) -> anyhow::Error {
    anyhow::anyhow!(
        "{} of {tails} log tails ended; a fold reads every tail it registered — \
         the retry replays from offset zero",
        tails - alive
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use prost::Message;
    use protocol::{BUILD, Build, DEPLOY, Deploy, Outcome, STATUS, Status, content_type};

    use super::*;
    use crate::{At, ROOT_USER, fixture};

    fn event(topic: &str, offset: u64, payload: Vec<u8>, content_type: &str) -> Event {
        Event {
            topic: topic.into(),
            offset,
            timestamp: 100 + offset,
            payload,
            content_type: Some(content_type.into()),
        }
    }

    fn deploy(host: &str, revision: &str) -> Deploy {
        Deploy {
            host: host.into(),
            closure: format!("/nix/store/{revision}-toplevel"),
            revision: revision.into(),
            topology: None,
        }
    }

    /// The newest closure per host, by offset — the state every reader of the
    /// deploy topic folds to.
    type Newest = BTreeMap<String, (u64, String)>;

    fn newest() -> Fold<Newest> {
        Fold::new(Newest::new()).on::<Deploy>(DEPLOY, |seen: &mut Newest, fact| {
            let slot = seen.entry(fact.message.host).or_default();
            if fact.offset >= slot.0 {
                *slot = (fact.offset, fact.message.closure);
            }
        })
    }

    /// The dispatch: a handler sees exactly the messages it registered for,
    /// on exactly the topic it registered them on.
    #[test]
    fn a_handler_reads_its_own_topic_and_message() {
        let mut fold = newest();
        fold.apply(&event(
            DEPLOY,
            0,
            deploy("a", "rev-1").encode_to_vec(),
            &content_type::<Deploy>(),
        ));
        // Right message, wrong topic.
        fold.apply(&event(
            BUILD,
            1,
            deploy("b", "rev-1").encode_to_vec(),
            &content_type::<Deploy>(),
        ));
        // Right topic, a message this fold does not claim.
        fold.apply(&event(
            DEPLOY,
            2,
            Build::default().encode_to_vec(),
            &content_type::<Build>(),
        ));
        // A payload from outside the platform entirely.
        fold.apply(&event(DEPLOY, 3, b"{}".to_vec(), "application/json"));
        // The runtime relays foreign content types verbatim: a trailing
        // media-type parameter still names the message this fold claims.
        fold.apply(&event(
            DEPLOY,
            4,
            deploy("c", "rev-1").encode_to_vec(),
            &format!("{}; charset=utf-8", content_type::<Deploy>()),
        ));

        assert_eq!(fold.state.keys().collect::<Vec<_>>(), ["a", "c"]);
    }

    /// One corrupt payload is skipped and logged, never a stall: the topics
    /// never expire and no host may purge them, so a fold that failed on it
    /// would stop every reader of the log until the seed owner intervened.
    /// The facts behind it still fold — including the topics registered
    /// after the one carrying it.
    #[test]
    fn a_claimed_message_that_does_not_decode_is_skipped_not_folded() {
        let mut fold = Fold::new((Newest::new(), Vec::new()))
            .on::<Deploy>(DEPLOY, |(seen, _): &mut (Newest, Vec<String>), fact| {
                let slot = seen.entry(fact.message.host).or_default();
                if fact.offset >= slot.0 {
                    *slot = (fact.offset, fact.message.closure);
                }
            })
            .on::<Build>(BUILD, |(_, built): &mut (Newest, Vec<String>), fact| {
                built.push(fact.message.revision)
            });
        fold.fold(&[
            event(DEPLOY, 7, vec![0xff; 8], &content_type::<Deploy>()),
            event(
                DEPLOY,
                8,
                deploy("a", "rev-1").encode_to_vec(),
                &content_type::<Deploy>(),
            ),
            event(
                BUILD,
                0,
                Build {
                    revision: "rev-1".into(),
                    topology: None,
                }
                .encode_to_vec(),
                &content_type::<Build>(),
            ),
        ]);
        assert_eq!(fold.state.0.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(fold.state.1, ["rev-1"]);
    }

    /// How a shrunken tail set is reported: how many tails stopped
    /// arriving, out of how many were registered.
    #[test]
    fn an_ended_tail_names_how_many_tails_it_took() {
        let err = format!("{:#}", ended(2, 1));
        assert!(err.contains("1 of 2 log tails ended"), "{err}");
        assert!(format!("{:#}", ended(2, 0)).contains("2 of 2"));
    }

    /// A replay is a fold over a whole topic: redelivery and any order
    /// converge, because the handler is a fold and not a transition.
    #[test]
    fn redelivery_and_disorder_fold_to_the_same_state() {
        let events: Vec<Event> = [("a", "rev-1"), ("b", "rev-1"), ("a", "rev-2")]
            .iter()
            .enumerate()
            .map(|(n, (host, revision))| {
                event(
                    DEPLOY,
                    n as u64,
                    deploy(host, revision).encode_to_vec(),
                    &content_type::<Deploy>(),
                )
            })
            .collect();

        let mut ordered = newest();
        ordered.fold(&events);

        let mut shuffled = newest();
        let mut disordered: Vec<Event> = events.iter().rev().cloned().collect();
        disordered.extend(events);
        shuffled.fold(&disordered);

        assert_eq!(ordered.state, shuffled.state);
        assert_eq!(ordered.state["a"].1, "/nix/store/rev-2-toplevel");
    }

    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(
            At::Local(broker.addr.to_string()),
            ROOT_USER,
            fixture::Broker::CREDENTIAL,
        )
        .await
        .unwrap()
    }

    /// Two topics, one state: what the builder's fold and the store's fold
    /// both do, against a real broker.
    #[tokio::test]
    async fn a_replay_folds_every_registered_topic() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish(
            BUILD,
            &Build {
                revision: "rev-1".into(),
                topology: None,
            },
        )
        .await
        .unwrap();
        for host in ["a", "b"] {
            log.publish(DEPLOY, &deploy(host, "rev-1")).await.unwrap();
        }
        // A topic the fold does not read, so replaying it would be a bug.
        log.publish(
            STATUS,
            &Status::of("a", "/nix/store/rev-1-toplevel", Outcome::Switched, ""),
        )
        .await
        .unwrap();

        let (target, deployed) = Fold::new((None, Vec::new()))
            .on::<Build>(BUILD, |(target, _), fact| {
                *target = Some(fact.message.revision)
            })
            .on::<Deploy>(DEPLOY, |(_, deployed), fact| {
                deployed.push(fact.message.host)
            })
            .replay(&log)
            .await
            .unwrap();

        assert_eq!(target.as_deref(), Some("rev-1"));
        assert_eq!(deployed, ["a", "b"]);
    }

    /// The boundary: `follow` derives once at the head, then once per batch, and
    /// the live half neither repeats what the replay folded nor skips what
    /// landed between the two.
    #[tokio::test]
    async fn follow_derives_at_the_head_and_after_every_batch() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let topic = "follow-test";
        log.publish(topic, &deploy("a", "rev-1")).await.unwrap();

        let publisher = scratch(&broker).await;
        let feed = tokio::spawn(async move {
            for host in ["b", "c"] {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                publisher.publish(topic, &deploy(host, "rev-1")).await?;
            }
            anyhow::Ok(())
        });

        // Every derivation records the state it saw; the fold stops once the
        // state is whole, which only happens if nothing was skipped.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let follow = Fold::new(Vec::new())
            .on::<Deploy>(topic, |seen: &mut Vec<String>, fact| {
                seen.push(fact.message.host)
            })
            .follow(&log, "follower", None, async |seen: &mut Vec<String>, _| {
                tx.send(seen.clone())?;
                Ok(())
            });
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
                // The first derivation is the replay's head: exactly the fact
                // that existed before the follow began.
                assert_eq!(derivations.first().unwrap(), &["a"]);
                assert_eq!(derivations.last().unwrap(), &["a", "b", "c"]);
            } => {}
        }
        feed.await.unwrap().unwrap();
    }

    /// The pace: a follower with nothing landing still derives, told so —
    /// and a fact landing derives as a batch. The interface every follow retry
    /// loop hangs off.
    #[tokio::test]
    async fn the_tick_derives_while_nothing_arrives() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let topic = "tick-test";
        log.publish(topic, &deploy("a", "rev-1")).await.unwrap();

        let publisher = scratch(&broker).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let follow = Fold::new(Vec::new())
            .on::<Deploy>(topic, |seen: &mut Vec<String>, fact| {
                seen.push(fact.message.host)
            })
            .follow(
                &log,
                "ticker",
                Some(Duration::from_millis(100)),
                async |seen: &mut Vec<String>, trigger| {
                    tx.send((trigger, seen.len()))?;
                    Ok(())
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
                // A fact lands; the next derive is its batch.
                publisher.publish(topic, &deploy("a", "rev-2")).await.unwrap();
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

    /// Two registrations claiming one (topic, message) is a construction
    /// error, refused rather than resolved by table order — a second
    /// registration added to a fold would otherwise never run and never
    /// report it.
    #[tokio::test]
    async fn two_handlers_claiming_one_topic_and_message_are_refused() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let twice = || {
            Fold::new(0usize)
                .on::<Deploy>(DEPLOY, |n: &mut usize, _| *n += 1)
                .on::<Deploy>(DEPLOY, |n: &mut usize, _| *n += 10)
        };
        for err in [
            twice().replay(&log).await.unwrap_err(),
            twice()
                .follow(&log, "doubled", None, async |_: &mut usize, _| Ok(()))
                .await
                .unwrap_err(),
        ] {
            let err = format!("{err:#}");
            assert!(err.contains("two handlers claim"), "{err}");
            assert!(err.contains("belmont.v1.Deploy"), "{err}");
            assert!(err.contains("`deploy`"), "{err}");
        }
    }

    #[tokio::test]
    async fn a_fold_with_no_handlers_is_refused() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let err = Fold::new(())
            .follow(&log, "nobody", None, async |(), _| Ok(()))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("no handlers"), "{err:#}");
    }
}
