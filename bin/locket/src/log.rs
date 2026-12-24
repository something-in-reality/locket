//! `locket log`: every event of locket's own topics, each with its cause.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::pin::pin;

use anyhow::Result;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use schema::certificate::Certificate;
use schema::database::{Position, Start};
use schema::declaration::Envelope;
use schema::kernel::Status;
use schema::outage::Outage;
use schema::service::Failure;
use schema::thing::Thing;
use schema::{Event as _, Name, TopicName};

use crate::deploy::SILENT;
use crate::line::{Line, dimmed};
use crate::locketd::Locketd;
use crate::story::{Event, Events, Story};
use crate::{Exit, Machine};

const TOPICS: [TopicName; 6] = [
    Envelope::TOPIC,
    Status::TOPIC,
    Thing::TOPIC,
    Certificate::TOPIC,
    Failure::TOPIC,
    Outage::TOPIC,
];

pub(crate) async fn log(machine: &Machine, host: Option<&Name>, follow: bool) -> Result<Exit> {
    let mut out = machine.terminal.out();
    let locketd = machine.locketd();
    let mut events = Events::new(&locketd, &TOPICS, Start::All);
    let mut log = Log::default();
    let mut told = {
        let mut held = pin!(events.held());
        match tokio::time::timeout(SILENT, &mut held).await {
            Ok(held) => held?,
            Err(_) => {
                let silent = locketd.unanswered("the database does not answer yet".to_owned());
                writeln!(machine.terminal.err(), "{}", Line::note(silent))?;
                held.await?
            }
        }
    };
    loop {
        for event in &told {
            let lines = log.tell(event);
            if host.is_none_or(|host| event.concerns(host)) {
                write!(out, "{lines}")?;
            }
        }
        out.flush()?;
        if !follow {
            return Ok(Exit::Converged);
        }
        told = following(machine, &locketd, events.next()).await?;
    }
}

/// Awaits `next`, and says once if the database refuses it for [`SILENT`], which no event tells
/// before the database takes one again.
async fn following<T>(
    machine: &Machine,
    locketd: &Locketd,
    next: impl Future<Output = Result<T>>,
) -> Result<T> {
    let mut next = pin!(next);
    let mut noted = false;
    loop {
        if let Ok(next) = tokio::time::timeout(SILENT, &mut next).await {
            return next;
        }
        if let Some(why) = locketd.refusal()
            && !noted
        {
            noted = true;
            let text = format!("the database does not answer: {why}");
            writeln!(machine.terminal.err(), "{}", Line::note(text))?;
        }
    }
}

#[derive(Default)]
struct Log {
    story: Story,
    /// The first line that each event told, without its verb, by which a later one names its cause.
    told: BTreeMap<Position, String>,
}

impl Log {
    fn tell(&mut self, event: &Event) -> String {
        let time = i64::try_from(event.time).ok();
        let time = time.and_then(|time| Timestamp::from_millisecond(time).ok());
        let time = time
            .unwrap_or_default()
            .to_zoned_datetime(TimeZone::system());
        let time = dimmed(time.strftime("%b %d %H:%M:%S"));
        let lines = self.story.tell(event);
        if let Some(first) = lines.first() {
            self.told
                .insert(event.position, first.line.text().to_owned());
        }
        let cause = event.cause.and_then(|cause| self.told.get(&cause));
        let cause = cause.map_or(String::new(), |cause| {
            format!(" {}", dimmed(format!("(after {cause})")))
        });
        let lines = lines
            .iter()
            .map(|told| format!("{time} {}{cause}\n", told.line));
        lines.collect()
    }
}
