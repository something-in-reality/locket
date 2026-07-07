//! The consume loop: pull the topic, deliver each event, commit on Ok. A failed attempt rebuilds the
//! instance and retries the same event; `MAX_ATTEMPTS` consecutive failures park the app, loudly.

use anyhow::{Context, Result};
use event_log::{Cursor, Log};
use futures::StreamExt;

use crate::host::{Delivered, Runtime};

/// Consecutive failures on one event before the app parks. Retry survives a transient trap; parking
/// stops a poison event from committing-past (silent corruption) or spinning forever.
const MAX_ATTEMPTS: u32 = 3;

/// What the loop does next after an attempt, given the running failure count for the current event.
#[derive(Debug, PartialEq)]
enum Step {
    Commit,
    Retry,
    Park,
}

fn step(outcome: &Delivered, attempts: u32) -> Step {
    match outcome {
        Delivered::Ok => Step::Commit,
        Delivered::Failed(_) if attempts >= MAX_ATTEMPTS => Step::Park,
        Delivered::Failed(_) => Step::Retry,
    }
}

/// Why the loop stopped.
pub enum Outcome {
    /// Reached `take`, or the stream ended.
    Completed { handled: u64 },
    /// An event failed `MAX_ATTEMPTS` times; the loop stops but the unit stays up (parked, degraded).
    Parked { offset: u64 },
}

/// Consume `topic` under the app's durable consumer, delivering each event and committing on Ok.
/// `take == 0` tails forever; a positive `take` stops after that many commits (the test path).
pub async fn run(
    app: &str,
    log: &Log,
    runtime: &Runtime,
    topic: &str,
    take: u64,
) -> Result<Outcome> {
    // Advance the epoch on a timer so a stuck handle reaches its deadline (set per call in `deliver`).
    let ticker = runtime.engine().clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(crate::host::EPOCH_TICK).await;
            ticker.increment_epoch();
        }
    });

    let mut instance = runtime.instantiate().await?;
    let stream = log.consume(app, topic, Cursor::Resume).context("consume")?;
    futures::pin_mut!(stream);
    let mut handled = 0u64;

    while let Some(event) = stream.next().await {
        let event = event.context("reading the topic")?;
        let offset = event.offset;
        let mut attempts = 0u32;

        loop {
            let outcome = instance.deliver(&event).await;
            attempts += matches!(outcome, Delivered::Failed(_)) as u32;
            match step(&outcome, attempts) {
                Step::Commit => break,
                Step::Retry => {
                    tracing::warn!(
                        app,
                        offset,
                        attempt = attempts,
                        "attempt failed; rebuilding instance"
                    );
                    instance = runtime.instantiate().await?;
                }
                Step::Park => {
                    if let Delivered::Failed(e) = outcome {
                        tracing::error!(app, offset, attempts = MAX_ATTEMPTS, error = %e, "parked: consecutive traps on one event");
                    }
                    return Ok(Outcome::Parked { offset });
                }
            }
        }

        log.commit(app, topic, offset).await.context("commit")?;
        tracing::info!(app, offset, "committed");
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
