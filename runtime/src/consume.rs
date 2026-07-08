//! The consume loop, one per app: merge the app's topics, deliver each event, commit on Ok.
//! A failed attempt rebuilds the instance and retries the same event; `MAX_ATTEMPTS`
//! consecutive failures park the app, loudly, without touching its neighbours.

use std::num::NonZeroU64;

use anyhow::{Context, Result};
use event_log::{Cursor, Event, Log};
use futures_util::StreamExt;
use futures_util::stream::select_all;

use crate::host::{AppHost, Delivery};

/// Consecutive failures on one event before the app parks. Retry survives a transient trap;
/// parking stops a poison event from committing-past (silent corruption) or spinning forever.
pub const MAX_ATTEMPTS: u32 = 3;

/// What the loop does next after an attempt, given the running failure count for the event.
#[derive(Debug, PartialEq)]
pub enum Step {
    Commit,
    Retry,
    Park,
}

pub fn step(outcome: &Delivery, attempts: u32) -> Step {
    match outcome {
        Ok(()) => Step::Commit,
        Err(_) if attempts >= MAX_ATTEMPTS => Step::Park,
        Err(_) => Step::Retry,
    }
}

/// Why the loop stopped.
pub enum Outcome {
    /// Reached `take`, or every stream ended.
    Completed { handled: u64 },
    /// An event failed `MAX_ATTEMPTS` times; the loop stops but the unit stays up (parked,
    /// degraded).
    Parked { topic: String, offset: u64 },
}

/// Tick the shared engine's epoch forever so a stuck handle reaches its deadline. One ticker
/// per process, whichever seat drives it.
pub fn tick(engine: &wasmtime::Engine) -> tokio::task::JoinHandle<()> {
    let engine = engine.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(crate::host::EPOCH_TICK).await;
            engine.increment_epoch();
        }
    })
}

/// Consume `topics` under the app's durable consumer, delivering each event and committing
/// on Ok. `None` tails forever; `Some(n)` stops after n commits (the test path).
pub async fn run(
    app: &str,
    log: &Log,
    host: &AppHost,
    topics: &[String],
    take: Option<NonZeroU64>,
) -> Result<Outcome> {
    let mut streams = Vec::new();
    for topic in topics {
        let stream = log
            .consume(app, topic, Cursor::Resume)
            .with_context(|| format!("consume {topic}"))?;
        streams.push(Box::pin(stream));
    }
    let mut events = select_all(streams);

    let mut instance = host.instantiate().await?;
    let mut handled = 0u64;

    while let Some(event) = events.next().await {
        let event: Event = event.context("reading a topic")?;
        let (topic, offset) = (event.topic.clone(), event.offset);
        let mut attempts = 0u32;

        loop {
            let outcome = instance.deliver(&event).await;
            if outcome.is_err() {
                attempts += 1;
            }
            match step(&outcome, attempts) {
                Step::Commit => break,
                Step::Retry => {
                    tracing::warn!(
                        app,
                        topic,
                        offset,
                        attempt = attempts,
                        "attempt failed; rebuilding instance"
                    );
                    instance = host.instantiate().await?;
                }
                Step::Park => {
                    if let Err(e) = outcome {
                        tracing::error!(app, topic, offset, attempts = MAX_ATTEMPTS, error = %e, "parked: consecutive failures on one event");
                    }
                    return Ok(Outcome::Parked { topic, offset });
                }
            }
        }

        log.commit(app, &topic, offset).await.context("commit")?;
        tracing::info!(app, topic, offset, "committed");
        handled += 1;
        if take.is_some_and(|t| handled >= t.get()) {
            return Ok(Outcome::Completed { handled });
        }
    }
    Ok(Outcome::Completed { handled })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn ok_commits() {
        assert_eq!(step(&Ok(()), 0), Step::Commit);
    }

    #[test]
    fn failure_retries_below_the_cap() {
        assert_eq!(step(&Err(anyhow!("trap")), 1), Step::Retry);
        assert_eq!(step(&Err(anyhow!("trap")), 2), Step::Retry);
    }

    #[test]
    fn the_third_failure_parks() {
        assert_eq!(step(&Err(anyhow!("trap")), MAX_ATTEMPTS), Step::Park);
    }
}
