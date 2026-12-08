//! The reconcile loop the components share: rounds run one after another, each reading the log
//! afresh, with a backoff after a failed one, and a wait for the next event of the declaration's
//! topic or the runs'.

use std::convert::Infallible;
use std::pin::pin;
use std::time::Duration;

use futures::future::{self, Either};
use locket::declaration::Declaration;
use locket::log::Expected;
use locket::nix::{Run, Switch};
use locket::{Client, Event, Record};

use crate::error::Result;

/// The wait after a first failed round; it doubles with each failure after, up to [`LONGEST`].
const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a failed round.
const LONGEST: Duration = Duration::from_mins(5);

/// The most events of the runs' topic one wait reads.
const WATCH: u32 = 256;

/// Runs `round` for as long as the component runs, one round after another. A failed round is
/// written to standard error, after `name`, and followed by a backoff.
pub async fn run<F>(name: &str, mut round: F) -> Infallible
where
    F: AsyncFnMut(&mut Cursor) -> Result<()>,
{
    let mut cursor = Cursor::default();
    let mut failures = 0;
    loop {
        match round(&mut cursor).await {
            Ok(()) => failures = 0,
            Err(error) => {
                eprintln!("{name}: round failed: {}", report(&error));
                failures += 1;
                sleep(
                    FIRST
                        .saturating_mul(1 << (failures - 1).min(16))
                        .min(LONGEST),
                )
                .await;
            }
        }
    }
}

/// The newest offset a round has read of the declaration's topic and the runs', which a wait
/// for the log starts after.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cursor(Option<u64>);

impl Cursor {
    /// Returns the event of `record`, and moves the cursor to its offset where that is later.
    pub fn read<E: Event>(&mut self, record: Option<Record<E>>) -> Option<E> {
        let record = record?;
        self.seen(record.offset);
        record.value
    }

    /// Waits for the next event of the declaration's topic or of the runs' after the cursor, and
    /// moves the cursor past what it read.
    ///
    /// # Errors
    ///
    /// Returns the error of the watch that ended first.
    pub async fn changed(&mut self, client: &impl Client) -> Result<()> {
        let declarations = pin!(client.watch::<Declaration>(self.0, 1));
        let runs = pin!(client.watch::<Run>(self.0, WATCH));
        let records = match future::select(declarations, runs).await {
            Either::Left((records, _)) => records?.last().map(|record| record.offset),
            Either::Right((records, _)) => records?.last().map(|record| record.offset),
        };
        if let Some(offset) = records {
            self.seen(offset);
        }
        Ok(())
    }

    /// Moves the cursor to `offset` where that is later.
    pub fn seen(&mut self, offset: u64) {
        self.0 = Some(self.0.map_or(offset, |after| after.max(offset)));
    }
}

/// Returns the name of the host the component runs on, its setting [`locket::setting::HOST`].
///
/// # Errors
///
/// Returns [`Error::Reject`](locket::Error::Reject) where the component has no such setting.
pub fn host() -> Result<String> {
    let host = locket::config::get(locket::setting::HOST)?;
    Ok(host.ok_or_else(|| locket::Error::Reject("no setting `host`".into()))?)
}

/// What a round of a host's switch reads of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switching {
    /// The host's name.
    pub host: String,
    /// The newest declaration.
    pub declaration: Declaration,
    /// The newest run of the derivation of the host's system, where the declaration states one.
    pub run: Option<Run>,
    /// The host's newest switch.
    pub switch: Option<Switch>,
    /// The condition a switch published next holds to: that `switch` is the newest.
    pub expected: Expected,
}

impl Switching {
    /// Reads the newest declaration, the run of the host's system and the host's newest switch,
    /// moving `cursor` past the first two. Returns `None` where no declaration is published.
    ///
    /// # Errors
    ///
    /// Returns the error of a read of the log.
    pub async fn read(client: &impl Client, cursor: &mut Cursor) -> Result<Option<Self>> {
        let host = host()?;
        let Some(declaration) = cursor.read(client.get::<Declaration>(&()).await?) else {
            return Ok(None);
        };
        let derivation = declaration
            .hosts
            .get(&host)
            .and_then(|host| host.system.as_ref());
        let run = match derivation {
            Some(derivation) => cursor.read(client.get::<Run>(&derivation.path).await?),
            None => None,
        };
        let switch = client.get::<Switch>(&host).await?;
        let expected = switch
            .as_ref()
            .map_or(Expected::Absent, |record| Expected::At(record.offset));
        let switch = switch.and_then(|record| record.value);
        Ok(Some(Self {
            host,
            declaration,
            run,
            switch,
            expected,
        }))
    }

    /// Publishes `switch` where the host's newest switch is still the one read. A newer switch
    /// is left as it is, and written to standard error.
    ///
    /// # Errors
    ///
    /// Returns the error of the publish.
    pub async fn publish(&self, client: &impl Client, switch: &Switch) -> Result<()> {
        if client.publish_if(switch, self.expected).await?.is_err() {
            eprintln!(
                "switch to `{}` not published: a newer switch is",
                switch.system
            );
        }
        Ok(())
    }
}

/// Returns `error` followed by each of its sources, after `: `.
pub fn report(error: &dyn std::error::Error) -> String {
    let mut report = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        report = format!("{report}: {cause}");
        source = cause.source();
    }
    report
}

/// Returns the time, in nanoseconds since the Unix epoch.
#[cfg(target_arch = "wasm32")]
pub fn now() -> u64 {
    let now = wasip3::clocks::system_clock::now();
    u64::try_from(now.seconds).unwrap_or(0) * 1_000_000_000 + u64::from(now.nanoseconds)
}

/// Returns the time, in nanoseconds since the Unix epoch.
#[cfg(not(target_arch = "wasm32"))]
pub fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
    })
}

/// Waits `duration`.
#[cfg(target_arch = "wasm32")]
pub async fn sleep(duration: Duration) {
    let nanoseconds = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}

/// Waits `duration`, blocking the thread: natively, a component runs only in its tests.
#[cfg(not(target_arch = "wasm32"))]
pub async fn sleep(duration: Duration) {
    std::thread::sleep(duration);
}

#[cfg(test)]
mod tests {
    use locket::Principal;
    use locket::nix::State;

    use super::*;

    // The cursor keeps the newest offset it has read, and reads past an absent record.
    #[test]
    fn cursor_keeps_newest_offset() {
        let mut cursor = Cursor::default();
        let run = Run {
            derivation: "/nix/store/a.drv".into(),
            state: State::Building {
                host: "york".into(),
            },
        };
        let record = |offset| {
            let (author, key) = (Principal::Operator, run.derivation.clone());
            Some(Record {
                offset,
                time: 0,
                author,
                key,
                value: Some(run.clone()),
            })
        };
        assert!(cursor.read::<Run>(None).is_none());
        assert_eq!(cursor, Cursor(None));
        assert!(cursor.read(record(7)).is_some());
        cursor.read(record(3));
        assert_eq!(cursor, Cursor(Some(7)));
    }
}
