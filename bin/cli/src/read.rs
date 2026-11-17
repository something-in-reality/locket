//! `belmont read <topic> [--follow]`: a topic's records, one per line.

use std::io::Write as _;
use std::pin::pin;

use anyhow::Result;
use futures_util::StreamExt as _;
use identity::{EndpointId, Format};
use log::{Offset, Payload, Record};
use protocol::{Declaration, Deploy, Newest, Provision, Status, Topology};

use crate::operator::{Operator, answer};
use crate::settings::Settings;

/// How many of an app payload's bytes a line shows.
const SHOWN: usize = 16;

/// Prints `topic`'s records to its end, and with `follow`, each record the log stores after.
pub(crate) async fn run(settings: &Settings, topic: &str, follow: bool) -> Result<()> {
    let operator = Operator::open(settings).await?;
    let (log, name) = operator.log()?;
    let host = format!("the log's host `{name}`");
    let declarations = answer(&host, log.fold::<Declaration, Newest<Declaration>>()).await??;
    let print = |record: &Record<Vec<u8>>| {
        let declarations = declarations.borrow();
        let topology = declarations.get().map(|record| &record.payload.topology);
        writeln!(
            std::io::stdout().lock(),
            "{}",
            line(topic, record, topology)
        )
    };
    if follow {
        let mut records = pin!(log.follow(topic, Offset::default()));
        while let Some(record) = records.next().await {
            print(&record?)?;
        }
    } else {
        for record in answer(&host, log.history(topic, Offset::default())).await?? {
            print(&record)?;
        }
    }
    Ok(())
}

/// Returns `record` of `topic` as one line: its offset, time, author and payload.
fn line(topic: &str, record: &Record<Vec<u8>>, topology: Option<&Topology>) -> String {
    format!(
        "{} {:.0} {} {}",
        record.offset,
        record.time,
        author(record.author, topology),
        payload(topic, &record.payload)
    )
}

/// Returns the name of `author` in `topology`: a host's name, `operator`, or the id when the
/// topology names neither.
fn author(author: EndpointId, topology: Option<&Topology>) -> String {
    let Some(topology) = topology else {
        return author.to_string();
    };
    if topology.operators().contains(&author) {
        return String::from("operator");
    }
    topology
        .hosts()
        .iter()
        .find(|(_, id)| EndpointId::from(**id) == author)
        .map_or_else(|| author.to_string(), |(name, _)| name.to_string())
}

/// Returns `bytes` as a record of `topic` displays: a system record as its `Display`, and any
/// other payload as its length and its first bytes in hex.
fn payload(topic: &str, bytes: &[u8]) -> String {
    match topic {
        Declaration::TOPIC => decoded::<Declaration>(bytes),
        Deploy::TOPIC => decoded::<Deploy>(bytes),
        Status::TOPIC => decoded::<Status>(bytes),
        Provision::TOPIC => decoded::<Provision>(bytes),
        _ => {
            let shown = &bytes[..bytes.len().min(SHOWN)];
            let elided = if bytes.len() > SHOWN { "..." } else { "" };
            format!("{} bytes {}{elided}", bytes.len(), hex::encode(shown))
        }
    }
}

/// Returns `bytes` decoded as `T` and displayed, or why they fail to decode.
fn decoded<T: Format + std::fmt::Display>(bytes: &[u8]) -> String {
    match T::decode(bytes) {
        Ok(payload) => payload.to_string(),
        Err(error) => format!("unreadable: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use identity::Name;
    use nix::System;
    use protocol::Roles;

    use super::*;

    const DEV_3: &str = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb";
    const OPERATOR: &str = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7";
    const STRANGER: &str = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98";
    const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11";

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn topology() -> Topology {
        let roles = Roles {
            log: name("dev-3"),
            provisioner: None,
            object: BTreeSet::new(),
            builder: Vec::new(),
        };
        Topology::new(
            BTreeMap::from([(name("dev-3"), DEV_3.parse().expect("an id"))]),
            roles,
            BTreeMap::new(),
            BTreeSet::from([OPERATOR.parse().expect("an endpoint id")]),
        )
        .expect("a topology")
    }

    fn record(author: &str, payload: Vec<u8>) -> Record<Vec<u8>> {
        Record {
            offset: Offset::from(42),
            time: "2026-11-18T09:30:00.123Z".parse().expect("a time"),
            author: author.parse().expect("an endpoint id"),
            payload,
        }
    }

    #[test]
    fn a_system_record_reads_as_its_display_with_its_author_named() {
        let status = Status {
            system: System::from(SYSTEM.parse::<nix::StorePath>().expect("a store path")),
            result: Ok(()),
        };
        let line = line("status", &record(DEV_3, status.encode()), Some(&topology()));
        assert_eq!(
            line,
            format!("42 2026-11-18T09:30:00Z dev-3 running {SYSTEM}")
        );
    }

    #[test]
    fn an_author_is_a_host_the_operator_or_its_id() {
        let topology = topology();
        let id = |text: &str| text.parse().expect("an endpoint id");
        assert_eq!(author(id(DEV_3), Some(&topology)), "dev-3");
        assert_eq!(author(id(OPERATOR), Some(&topology)), "operator");
        assert_eq!(author(id(STRANGER), Some(&topology)), STRANGER);
        assert_eq!(author(id(DEV_3), None), DEV_3);
    }

    #[test]
    fn an_app_record_reads_as_its_length_and_its_first_bytes() {
        let short = record(DEV_3, b"hello".to_vec());
        assert_eq!(
            line("app/notes/edits", &short, Some(&topology())),
            "42 2026-11-18T09:30:00Z dev-3 5 bytes 68656c6c6f"
        );
        let long = record(OPERATOR, (0u8..40).collect());
        assert_eq!(
            line("app/notes/edits", &long, Some(&topology())),
            "42 2026-11-18T09:30:00Z operator 40 bytes 000102030405060708090a0b0c0d0e0f..."
        );
    }

    #[test]
    fn an_unreadable_system_record_says_so() {
        let line = line("deploy", &record(DEV_3, vec![0xff]), None);
        assert!(
            line.starts_with(&format!("42 2026-11-18T09:30:00Z {DEV_3} unreadable: ")),
            "{line}"
        );
    }
}
