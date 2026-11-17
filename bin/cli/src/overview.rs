//! `belmont`: each host, declared, deployed and running, as a table.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;

use anyhow::Result;
use identity::Name;
use jiff::Timestamp;
use protocol::{Declaration, Deploy, Deploys, Newest, Overview, Status, Statuses};

use crate::operator::{Operator, answer};
use crate::settings::Settings;

/// The table's columns.
const HEADER: [&str; 6] = ["HOST", "DECLARED", "AT", "RUNNING", "AT", "AGREE"];

/// Folds the `declaration`, `deploy` and `status` topics to their ends, and prints the overview.
pub(crate) async fn run(settings: &Settings) -> Result<()> {
    let operator = Operator::open(settings).await?;
    let (log, name) = operator.log()?;
    let host = format!("the log's host `{name}`");
    let declarations = answer(&host, log.fold::<Declaration, Newest<Declaration>>()).await??;
    let deploys = answer(&host, log.fold::<Deploy, Deploys>()).await??;
    let statuses = answer(&host, log.fold::<Status, Statuses>()).await??;
    let (declarations, deploys, statuses) =
        (declarations.borrow(), deploys.borrow(), statuses.borrow());
    let table = table(&protocol::overview(&declarations, &deploys, &statuses));
    std::io::stdout().lock().write_all(table.as_bytes())?;
    Ok(())
}

/// Returns the overview as a table: a header, then one line per host, its columns aligned.
fn table(overview: &BTreeMap<&Name, Overview<'_>>) -> String {
    let rows: Vec<[String; 6]> = overview
        .iter()
        .map(|(name, overview)| row(name, overview))
        .collect();
    let mut widths = HEADER.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    let mut table = String::new();
    for row in std::iter::once(HEADER.map(str::to_owned)).chain(rows) {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(widths) {
            write!(line, "{cell:<width$}  ").expect("a string takes every write");
        }
        table.push_str(line.trim_end());
        table.push('\n');
    }
    table
}

/// Returns a host's row: its name, the system its newest `Deploy` declares or that build's error,
/// the system its newest successful `Status` runs, each with its record's time, and whether the
/// two systems agree, or why not when a switch to the declared system failed.
fn row(name: &Name, overview: &Overview<'_>) -> [String; 6] {
    let declared = overview
        .declared
        .map(|record| match &record.payload.result {
            Ok((system, _)) => (system.to_string(), record.time),
            Err(error) => (format!("build failed: {}", first_line(error)), record.time),
        });
    let running = overview
        .running
        .map(|record| (record.payload.system.to_string(), record.time));
    let agree = match (overview.failed, overview.declared, overview.running) {
        (Some(failed), ..) => match &failed.payload.result {
            Err(error) => format!("no: switch failed: {}", first_line(error)),
            Ok(()) => String::from("no"),
        },
        (None, Some(declared), Some(running))
            if declared
                .payload
                .result
                .as_ref()
                .is_ok_and(|(system, _)| *system == running.payload.system) =>
        {
            String::from("yes")
        }
        _ => String::from("no"),
    };
    let [declared, declared_at] = cells(declared);
    let [running, running_at] = cells(running);
    [
        name.to_string(),
        declared,
        declared_at,
        running,
        running_at,
        agree,
    ]
}

/// Returns a value and its time as two cells, or `-` twice.
fn cells(value: Option<(String, Timestamp)>) -> [String; 2] {
    match value {
        Some((value, time)) => [value, format!("{time:.0}")],
        None => [String::from("-"), String::from("-")],
    }
}

/// Returns the first line of `error`.
fn first_line(error: &str) -> &str {
    error.lines().next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use identity::{EndpointId, Host, Id};
    use log::Offset;
    use nix::System;
    use object::Closure;
    use protocol::{Roles, Topology};

    use log::Record;

    use super::*;

    const DEV_3: &str = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb";
    const DEV_5: &str = "be19de7fbecb4e75f845f191815f72e63df7e4d89afcccb8f1e426d20ec20942";
    const SERVER: &str = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98";
    const OPERATOR: &str = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7";
    const ONE: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11";
    const TWO: &str = "/nix/store/4r28akpkqkj54s6zh5vpbpz57z09h2ii-nixos-system-dev-3-26.11";
    const SERVER_SYSTEM: &str =
        "/nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11";

    fn record<T>(offset: u64, minute: u8, author: &str, payload: T) -> Record<T> {
        Record {
            offset: Offset::from(offset),
            time: format!("2026-11-18T09:{minute:02}:00.25Z")
                .parse()
                .expect("a time"),
            author: author.parse::<EndpointId>().expect("an endpoint id"),
            payload,
        }
    }

    fn id(text: &str) -> Id<Host> {
        text.parse().expect("an id")
    }

    fn system(text: &str) -> System {
        System::from(text.parse::<nix::StorePath>().expect("a store path"))
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn deploy(host: &str, result: Result<&str, &str>) -> Deploy {
        Deploy {
            host: id(host),
            declaration: Offset::from(0),
            result: result
                .map(|toplevel| {
                    let closure = Closure::from(iroh_blobs::Hash::from_bytes([0x0c; 32]));
                    (system(toplevel), closure)
                })
                .map_err(str::to_owned),
        }
    }

    fn status(toplevel: &str, result: Result<(), &str>) -> Status {
        Status {
            system: system(toplevel),
            result: result.map_err(str::to_owned),
        }
    }

    // A recorded log: dev-3 runs the system its older deploy declared, and its switch to the
    // newer one failed; dev-5's build failed and it runs nothing; server runs what it was
    // declared.
    #[test]
    fn overview_prints_each_host_declared_and_running() {
        let roles = Roles {
            log: name("server"),
            provisioner: None,
            object: BTreeSet::from([name("server")]),
            builder: vec![name("server")],
        };
        let topology = Topology::new(
            BTreeMap::from([
                (name("dev-3"), id(DEV_3)),
                (name("dev-5"), id(DEV_5)),
                (name("server"), id(SERVER)),
            ]),
            roles,
            BTreeMap::new(),
            BTreeSet::from([OPERATOR.parse().expect("an endpoint id")]),
        )
        .expect("a topology");
        let declaration = Declaration {
            source: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-source"
                .parse()
                .expect("a store path"),
            closure: Closure::from(iroh_blobs::Hash::from_bytes([0x0e; 32])),
            belmont: String::from("github:012-dev/belmont/0123abc").into(),
            topology,
        };
        let mut declarations = Newest::default();
        declarations.extend([record(0, 0, OPERATOR, declaration)]);
        let mut deploys = Deploys::default();
        deploys.extend([
            record(1, 1, SERVER, deploy(DEV_3, Ok(ONE))),
            record(2, 2, SERVER, deploy(SERVER, Ok(SERVER_SYSTEM))),
            record(
                3,
                3,
                SERVER,
                deploy(DEV_5, Err("error: builder failed\n  exit 1")),
            ),
            record(5, 5, SERVER, deploy(DEV_3, Ok(TWO))),
        ]);
        let mut statuses = Statuses::default();
        statuses.extend([
            record(4, 4, DEV_3, status(ONE, Ok(()))),
            record(6, 6, SERVER, status(SERVER_SYSTEM, Ok(()))),
            record(7, 7, DEV_3, status(TWO, Err("activation failed\n  exit 4"))),
        ]);

        let table = table(&protocol::overview(&declarations, &deploys, &statuses));
        let expected = [
            "HOST    DECLARED                                                               AT                    RUNNING                                                                AT                    AGREE",
            "dev-3   /nix/store/4r28akpkqkj54s6zh5vpbpz57z09h2ii-nixos-system-dev-3-26.11   2026-11-18T09:05:00Z  /nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11   2026-11-18T09:04:00Z  no: switch failed: activation failed",
            "dev-5   build failed: error: builder failed                                    2026-11-18T09:03:00Z  -                                                                      -                     no",
            "server  /nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11  2026-11-18T09:02:00Z  /nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11  2026-11-18T09:06:00Z  yes",
        ];
        assert_eq!(table.lines().collect::<Vec<_>>(), expected);
    }
}
