//! `belmont read <TOPIC> [--follow]`: a topic's records, one per line, each as a fold prints it.

use std::fmt::Display;
use std::io::{self, Write as _};

use anyhow::{Context as _, Result};
use log::{Log, Payload, Record, Undecoded};
use protocol::{Declaration, Declarations, Deploy, Diagnostic, Status, Topology};

use crate::cluster::Reach;
use crate::settings::Settings;

/// A topic `belmont read` prints: the topic of one of the records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Topic {
    /// The `Declaration` records.
    #[value(help = None::<&str>)]
    Declaration,
    /// The `Deploy` records.
    #[value(help = None::<&str>)]
    Deploy,
    /// The `Status` records.
    #[value(help = None::<&str>)]
    Status,
    /// The `Diagnostic` records: the journal entries of belmont's units on each host.
    #[value(help = None::<&str>)]
    Diagnostic,
}

/// The author of a record no host of the topology wrote: a `belmont` the cluster's key signed.
const COMMAND: &str = "belmont";

/// Prints `topic`'s records to its end, and with `follow`, each record the log stores after.
pub(crate) async fn run(settings: &Settings, topic: Topic, follow: bool) -> Result<()> {
    let cluster = Reach::open(settings).await?;
    cluster
        .close_after(async {
            let (log, id) = cluster.log();
            let host = format!("failed to read the log of host `{id}`");
            let declarations = log.fold(Declaration::newest).await.context(host.clone())?;
            match topic {
                Topic::Declaration => print::<Declaration>(&log, &host, declarations, follow).await,
                Topic::Deploy => print::<Deploy>(&log, &host, declarations, follow).await,
                Topic::Status => print::<Status>(&log, &host, declarations, follow).await,
                Topic::Diagnostic => print::<Diagnostic>(&log, &host, declarations, follow).await,
            }
        })
        .await
}

/// Folds `T`'s topic by printing each record as a line, with its author named by the newest
/// declaration's topology, and with `follow` holds the fold until the log ends it. A line that
/// fails to write stops the printing and returns its error.
///
/// The fold's function writes the line itself, so standard output paces the log's stream and
/// the process holds one record at a time. It prints what the log holds: an append the log
/// stored twice is two records and two lines, a log found empty again is printed from its
/// first record, and a record this belmont fails to read, which every other fold skips, is a
/// line that says so, with the reason ([`shown`]).
async fn print<T: Payload + Display>(
    log: &Log,
    host: &str,
    declarations: Declarations,
    follow: bool,
) -> Result<()> {
    let printing = log.fold(
        move |failed: &mut Option<io::ErrorKind>, record: Record<Undecoded<T>>| {
            if failed.is_some() {
                return;
            }
            let declaration = declarations.borrow();
            let topology = declaration.as_ref().map(|newest| newest.payload.topology());
            let line = line(&shown(record), topology);
            if let Err(error) = writeln!(io::stdout().lock(), "{line}") {
                *failed = Some(error.kind());
            }
        },
    );
    let mut printed = printing.await.context(host.to_owned())?;
    loop {
        if let Some(kind) = *printed.borrow_and_update() {
            return Err(io::Error::from(kind).into());
        }
        if !follow {
            return Ok(());
        }
        printed
            .changed()
            .await
            .context("log closed before the output ended")?;
    }
}

/// Returns `record` with its payload as it is shown: the payload's own line, or for a record
/// that fails to read as `T`, `skipped: ` and the reason.
fn shown<T: Payload + Display>(record: Record<Undecoded<T>>) -> Record<String> {
    let payload = match record.payload.decoded() {
        Ok(payload) => payload.to_string(),
        Err(error) => format!("skipped: {:#}", anyhow::Error::from(error)),
    };
    Record {
        offset: record.offset,
        time: record.time,
        author: record.author,
        payload,
    }
}

/// Returns `record` as one line: its offset, time, author and payload. The author is the name of
/// the host of `topology` whose endpoint it is, or `belmont`, the command, for any other.
fn line<T: Display>(record: &Record<T>, topology: Option<&Topology>) -> String {
    let name = topology.and_then(|topology| topology.name(topology.host(&record.author)?));
    let author = name.map_or_else(|| String::from(COMMAND), ToString::to_string);
    format!(
        "{} {:.0} {author} {}",
        record.offset, record.time, record.payload
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use identity::Name;
    use log::Offset;
    use protocol::Roles;

    use super::*;

    const DEV_3: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
    const PROCESS: &str = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7";
    const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11";

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn topology() -> Topology {
        let roles = Roles::new(name("dev-3"), Vec::new(), Vec::new()).expect("the roles");
        Topology::new(
            BTreeMap::from([(name("dev-3"), DEV_3.parse().expect("an id"))]),
            roles,
            BTreeMap::new(),
        )
        .expect("a topology")
    }

    fn record(author: &str) -> Record<Status> {
        Record {
            offset: Offset::from(42),
            time: "2026-11-18T09:30:00.123Z".parse().expect("a time"),
            author: author.parse().expect("an endpoint id"),
            payload: Status::new(
                nix::test_utils::system(SYSTEM.parse::<nix::StorePath>().expect("a store path")),
                Ok(()),
            ),
        }
    }

    // A record that fails to read, here one of a version this belmont does not read, is shown
    // in its place as skipped, with the reason; one that reads is shown as its payload.
    #[test]
    fn a_record_that_fails_to_read_is_shown_as_skipped() {
        use identity::Format as _;

        let undecoded = |bytes: &[u8]| {
            let payload = Undecoded::<Status>::decode(bytes).expect("bytes as they are");
            let Record {
                offset,
                time,
                author,
                ..
            } = record(DEV_3);
            Record {
                offset,
                time,
                author,
                payload,
            }
        };
        let skipped = line(&shown(undecoded(&[9])), Some(&topology()));
        let expected = "42 2026-11-18T09:30:00Z dev-3 skipped: ";
        assert!(skipped.starts_with(expected), "{skipped}");
        assert!(skipped.contains("version"), "{skipped}");
        let read = line(&shown(undecoded(&record(DEV_3).payload.encode())), None);
        assert_eq!(
            read,
            format!("42 2026-11-18T09:30:00Z belmont running {SYSTEM}")
        );
    }

    // A record reads as its offset, its time to the second, its author and its payload's
    // `Display`; a host's author is its name, and any other `belmont`.
    #[test]
    fn a_record_reads_with_its_author_named_or_its_id() {
        assert_eq!(
            line(&record(DEV_3), Some(&topology())),
            format!("42 2026-11-18T09:30:00Z dev-3 running {SYSTEM}")
        );
        assert_eq!(
            line(&record(PROCESS), Some(&topology())),
            format!("42 2026-11-18T09:30:00Z belmont running {SYSTEM}")
        );
        assert_eq!(
            line(&record(DEV_3), None),
            format!("42 2026-11-18T09:30:00Z belmont running {SYSTEM}")
        );
    }
}
