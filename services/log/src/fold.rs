//! The fold — the one read: a set of topics reduced into a state, replayed
//! from offset zero and optionally carried on live. Every reader of the log
//! is one of these; `publish` is the only other verb.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use futures_util::future::poll_immediate;
use futures_util::stream::select_all;
use protocol::{Payload, message_name};

use crate::{Cursor, Event, Log};

/// Why a derivation ran: the replay reaching the head, a live batch folded
/// in, or [`Fold::follow`]'s pace firing with nothing new — the wake a
/// deriver keys retry work on, so facts landing hot never hot-loop the
/// retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Head,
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

type Handler<S> = Box<dyn FnMut(&mut S, &Event) -> Result<()> + Send>;

struct Reduction<S> {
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
/// is corruption, and fails the fold: a fold that silently drops what it was
/// built to read hands its caller a state that is quietly not the log's.
pub struct Fold<S> {
    state: S,
    reductions: Vec<Reduction<S>>,
}

impl<S> Fold<S> {
    pub fn new(state: S) -> Self {
        Self {
            state,
            reductions: Vec::new(),
        }
    }

    /// Fold every `M` published to `topic` into the state.
    pub fn on<M: Payload>(
        mut self,
        topic: &'static str,
        mut fold: impl FnMut(&mut S, Fact<M>) + Send + 'static,
    ) -> Self {
        self.reductions.push(Reduction {
            topic,
            message: M::full_name(),
            handler: Box::new(move |state, event| {
                let message = M::decode(event.payload.as_slice()).with_context(|| {
                    format!(
                        "`{topic}` at offset {} is not the {} it says it is",
                        event.offset,
                        M::full_name()
                    )
                })?;
                fold(
                    state,
                    Fact {
                        message,
                        offset: event.offset,
                        timestamp: event.timestamp,
                    },
                );
                Ok(())
            }),
        });
        self
    }

    /// Every registered topic from offset zero to the head this call began
    /// on, folded in. The bounded read: the state derived from what the log
    /// holds now, and from nothing that lands while it is being read.
    pub async fn replay(mut self, log: &Log) -> Result<S> {
        for topic in self.topics() {
            let (events, _) = log.drain(topic).await?;
            self.fold(&events)?;
        }
        Ok(self.state)
    }

    /// [`replay`](Fold::replay), then keep folding as facts land, forever.
    ///
    /// `derive` runs once when the replay reaches the head, once after every
    /// batch — a batch folds whole, so a fact superseded inside one never
    /// derives — and, when `pace` is given, once per tick while nothing
    /// lands. Each run is told its [`Wake`]: retry work keys on
    /// [`Wake::Tick`] (and [`Wake::Head`], the fresh start), never on the
    /// batches other hosts' facts drive, so a busy log cannot hot-loop a
    /// retry. `consumer` names this reader at the broker; the fold commits
    /// no position, because its recovery is the replay.
    pub async fn follow(
        mut self,
        log: &Log,
        consumer: &str,
        pace: Option<Duration>,
        mut derive: impl AsyncFnMut(&mut S, Wake) -> Result<()>,
    ) -> Result<()> {
        if self.reductions.is_empty() {
            bail!("a fold with no handlers reads nothing");
        }
        let mut live = Vec::new();
        for topic in self.topics() {
            // The replay's head is where the live read starts, so the seam
            // holds whatever lands between the two: an absolute offset can
            // neither skip a fact nor repeat one.
            let (events, next) = log.drain(topic).await?;
            self.fold(&events)?;
            live.push(Box::pin(log.consume(consumer, topic, Cursor::At(next))?));
        }
        let mut live = select_all(live);
        let mut pace = pace.map(|tick| {
            let mut pace = tokio::time::interval_at(tokio::time::Instant::now() + tick, tick);
            // A long derive owes no burst of catch-up ticks.
            pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            pace
        });
        let mut wake = Wake::Head;
        loop {
            derive(&mut self.state, wake).await?;
            let event = match pace.as_mut() {
                Some(pace) => tokio::select! {
                    event = live.next() => event,
                    _ = pace.tick() => {
                        wake = Wake::Tick;
                        continue;
                    }
                },
                None => live.next().await,
            };
            let Some(event) = event else {
                return Ok(());
            };
            self.apply(&event)?;
            while let Some(Some(event)) = poll_immediate(live.next()).await {
                self.apply(&event)?;
            }
            wake = Wake::Batch;
        }
    }

    /// The registered topics, each once, in registration order.
    fn topics(&self) -> Vec<&'static str> {
        let mut seen = BTreeSet::new();
        self.reductions
            .iter()
            .map(|r| r.topic)
            .filter(|topic| seen.insert(*topic))
            .collect()
    }

    fn fold(&mut self, events: &[Event]) -> Result<()> {
        events.iter().try_for_each(|event| self.apply(event))
    }

    fn apply(&mut self, event: &Event) -> Result<()> {
        let Some(name) = event.content_type.as_deref().and_then(message_name) else {
            return Ok(());
        };
        let Self { state, reductions } = self;
        match reductions
            .iter_mut()
            .find(|r| r.topic == event.topic && r.message == name)
        {
            Some(reduction) => (reduction.handler)(state, event),
            None => Ok(()),
        }
    }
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

    /// The newest closure per host, by offset — the shape every reader of the
    /// deploy plane folds to.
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
        ))
        .unwrap();
        // Right message, wrong topic.
        fold.apply(&event(
            BUILD,
            1,
            deploy("b", "rev-1").encode_to_vec(),
            &content_type::<Deploy>(),
        ))
        .unwrap();
        // Right topic, a message this fold does not claim.
        fold.apply(&event(
            DEPLOY,
            2,
            Build::default().encode_to_vec(),
            &content_type::<Build>(),
        ))
        .unwrap();
        // A payload from outside the plane entirely.
        fold.apply(&event(DEPLOY, 3, b"{}".to_vec(), "application/json"))
            .unwrap();

        assert_eq!(fold.state.keys().collect::<Vec<_>>(), ["a"]);
    }

    /// The bytes under a claimed content type are the fold's business, so
    /// their corruption is the fold's error — never a quietly shorter state.
    #[test]
    fn a_claimed_message_that_does_not_decode_fails_the_fold() {
        let err = newest()
            .apply(&event(DEPLOY, 7, vec![0xff; 8], &content_type::<Deploy>()))
            .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("`deploy` at offset 7"), "{err}");
        assert!(err.contains("belmont.v1.Deploy"), "{err}");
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
        ordered.fold(&events).unwrap();

        let mut shuffled = newest();
        let mut disordered: Vec<Event> = events.iter().rev().cloned().collect();
        disordered.extend(events);
        shuffled.fold(&disordered).unwrap();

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

    /// The seam: `follow` derives once at the head, then once per batch, and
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
    /// and a fact landing derives as a batch. The retry seam every duty
    /// hangs off.
    #[tokio::test]
    async fn the_tick_derives_while_nothing_lands() {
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
                async |seen: &mut Vec<String>, wake| {
                    tx.send((wake, seen.len()))?;
                    Ok(())
                },
            );
        tokio::select! {
            result = follow => result.unwrap(),
            () = async {
                let (wake, seen) = rx.recv().await.unwrap();
                assert_eq!((wake, seen), (Wake::Head, 1));
                // Nothing lands; the pace fires anyway.
                let (wake, seen) = rx.recv().await.unwrap();
                assert_eq!((wake, seen), (Wake::Tick, 1));
                // A fact lands; the next derive is its batch.
                publisher.publish(topic, &deploy("a", "rev-2")).await.unwrap();
                loop {
                    let (wake, seen) = rx.recv().await.unwrap();
                    if wake == Wake::Batch {
                        assert_eq!(seen, 2);
                        break;
                    }
                    assert_eq!((wake, seen), (Wake::Tick, 1));
                }
            } => {}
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
