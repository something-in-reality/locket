//! `belmont`: each host the newest declaration names, with the system deployed for it and the
//! system it runs, as a table.

use std::fmt::Write as _;
use std::io::Write as _;

use anyhow::Result;
use identity::{Host, Id, Name};
use jiff::Timestamp;
use log::Record;
use protocol::{Declaration, Deploys, Statuses};

use crate::operator::{Operator, answer};
use crate::settings::Settings;

/// The table's columns.
const HEADER: [&str; 6] = ["HOST", "DEPLOYED", "AT", "RUNNING", "AT", "AGREE"];

/// Folds the `declaration`, `deploy` and `status` topics to their ends, and prints the table: a
/// header, and a row for each host the newest declaration names.
pub(crate) async fn run(settings: &Settings) -> Result<()> {
    let operator = Operator::open(settings).await?;
    let (log, name) = operator.log();
    let host = format!("the log's host `{name}`");
    let declarations = log.fold(|newest: &mut Option<Record<Declaration>>, record| {
        *newest = Some(record);
    });
    let declarations = answer(&host, declarations).await??;
    let deploys = answer(&host, log.fold(Deploys::insert)).await??;
    let statuses = answer(&host, log.fold(Statuses::insert)).await??;
    let declaration = declarations.borrow();
    let hosts = declaration
        .as_ref()
        .map(|declaration| declaration.payload.topology.hosts());
    let (deploys, statuses) = (deploys.borrow(), statuses.borrow());
    let rows = hosts
        .into_iter()
        .flatten()
        .map(|(name, &host)| row(name, host, &deploys, &statuses));
    std::io::stdout().lock().write_all(table(rows).as_bytes())?;
    Ok(())
}

/// Returns the rows as a table: a header, then one line per row, its columns aligned.
fn table(rows: impl Iterator<Item = [String; 6]>) -> String {
    let rows: Vec<[String; 6]> = rows.collect();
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

/// Returns `host`'s row, named `name`: the system its newest `Deploy` deploys or that build's
/// error, the system its newest successful `Status` runs, each with its record's time, and
/// whether the two systems agree, or the failed switch to the deployed system when there is one.
fn row(name: &Name, host: Id<Host>, deploys: &Deploys, statuses: &Statuses) -> [String; 6] {
    let deployed = deploys.get(host);
    let running = statuses.running(host);
    let system = deployed.and_then(|deploy| deploy.payload.result.as_ref().ok());
    let failure = system.and_then(|(system, _)| statuses.failure(deploys, host, system));
    let agree = match (failure, system, running) {
        (Some(failure), ..) => match &failure.payload.result {
            Err(error) => format!("no: switch failed: {}", first_line(error)),
            Ok(()) => String::from("no"),
        },
        (None, Some((system, _)), Some(running)) if *system == running.payload.system => {
            String::from("yes")
        }
        _ => String::from("no"),
    };
    let deployed = deployed.map(|record| match &record.payload.result {
        Ok((system, _)) => (system.to_string(), record.time),
        Err(error) => (format!("build failed: {}", first_line(error)), record.time),
    });
    let running = running.map(|record| (record.payload.system.to_string(), record.time));
    let [deployed, deployed_at] = cells(deployed);
    let [running, running_at] = cells(running);
    [
        name.to_string(),
        deployed,
        deployed_at,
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
    use identity::EndpointId;
    use log::{Offset, Record};
    use nix::System;
    use object::Closure;
    use protocol::{Deploy, Status};

    use super::*;

    const DEV_3: &str = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb";
    const DEV_5: &str = "be19de7fbecb4e75f845f191815f72e63df7e4d89afcccb8f1e426d20ec20942";
    const SERVER: &str = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98";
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

    // A recorded log: dev-3 runs the system its older deploy deployed, and its switch to the
    // newer one failed; dev-5's build failed and it runs nothing; server runs what was deployed.
    #[test]
    fn table_shows_each_host_deployed_and_running() {
        let mut deploys = Deploys::default();
        for record in [
            record(1, 1, SERVER, deploy(DEV_3, Ok(ONE))),
            record(2, 2, SERVER, deploy(SERVER, Ok(SERVER_SYSTEM))),
            record(
                3,
                3,
                SERVER,
                deploy(DEV_5, Err("error: builder failed\n  exit 1")),
            ),
            record(5, 5, SERVER, deploy(DEV_3, Ok(TWO))),
        ] {
            deploys.insert(record);
        }
        let mut statuses = Statuses::default();
        for record in [
            record(4, 4, DEV_3, status(ONE, Ok(()))),
            record(6, 6, SERVER, status(SERVER_SYSTEM, Ok(()))),
            record(7, 7, DEV_3, status(TWO, Err("activation failed\n  exit 4"))),
        ] {
            statuses.insert(record);
        }

        let hosts = [("dev-3", DEV_3), ("dev-5", DEV_5), ("server", SERVER)];
        let rows = hosts
            .iter()
            .map(|(host, text)| row(&name(host), id(text), &deploys, &statuses));
        let expected = [
            "HOST    DEPLOYED                                                               AT                    RUNNING                                                                AT                    AGREE",
            "dev-3   /nix/store/4r28akpkqkj54s6zh5vpbpz57z09h2ii-nixos-system-dev-3-26.11   2026-11-18T09:05:00Z  /nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11   2026-11-18T09:04:00Z  no: switch failed: activation failed",
            "dev-5   build failed: error: builder failed                                    2026-11-18T09:03:00Z  -                                                                      -                     no",
            "server  /nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11  2026-11-18T09:02:00Z  /nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11  2026-11-18T09:06:00Z  yes",
        ];
        assert_eq!(table(rows).lines().collect::<Vec<_>>(), expected);
    }
}
