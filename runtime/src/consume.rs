//! The consume loop, one per app: merge the app's topics, deliver each event, commit on Ok.
//! A failed attempt rebuilds the instance and retries the same event; `MAX_ATTEMPTS`
//! consecutive failures park the app, loudly, without touching its neighbours.

use anyhow::{Context, Result};
use event_log::{Cursor, Event, Log};
use futures::StreamExt;
use futures::stream::select_all;

use crate::host::{AppHost, Delivered};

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

pub fn step(outcome: &Delivered, attempts: u32) -> Step {
    match outcome {
        Delivered::Ok => Step::Commit,
        Delivered::Failed(_) if attempts >= MAX_ATTEMPTS => Step::Park,
        Delivered::Failed(_) => Step::Retry,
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
/// on Ok. `take == 0` tails forever; a positive `take` stops after that many commits (the
/// test path).
pub async fn run(
    app: &str,
    log: &Log,
    host: &AppHost,
    topics: &[String],
    take: u64,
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
            attempts += matches!(outcome, Delivered::Failed(_)) as u32;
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
                    if let Delivered::Failed(e) = outcome {
                        tracing::error!(app, topic, offset, attempts = MAX_ATTEMPTS, error = %e, "parked: consecutive failures on one event");
                    }
                    return Ok(Outcome::Parked { topic, offset });
                }
            }
        }

        log.commit(app, &topic, offset).await.context("commit")?;
        tracing::info!(app, topic, offset, "committed");
        handled += 1;
        if take != 0 && handled >= take {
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
        assert_eq!(step(&Delivered::Ok, 0), Step::Commit);
    }

    #[test]
    fn failure_retries_below_the_cap() {
        assert_eq!(step(&Delivered::Failed(anyhow!("trap")), 1), Step::Retry);
        assert_eq!(step(&Delivered::Failed(anyhow!("trap")), 2), Step::Retry);
    }

    #[test]
    fn the_third_failure_parks() {
        assert_eq!(
            step(&Delivered::Failed(anyhow!("trap")), MAX_ATTEMPTS),
            Step::Park
        );
    }
}
