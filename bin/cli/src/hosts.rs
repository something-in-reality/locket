//! `belmont`: each host the newest declaration names, with the system it declares for the host,
//! the host's progress toward it, and the system the host runs, as a table.

use std::io::Write as _;

use anyhow::Result;
use identity::{Host, Id, Name};
use log::{Offset, Record};
use nix::System;
use protocol::{Declaration, Deploy, Deploys, Progress, Statuses};

use crate::cluster::{Cluster, answer, warn_skipped};
use crate::columns::Columns;
use crate::settings::Settings;

/// The table's columns.
const HEADER: [&str; 5] = ["HOST", "DECLARED", "PROGRESS", "RUNNING", "AT"];

/// Folds the `declaration`, `deploy` and `status` topics to their ends, and prints the table: a
/// header, and a row for each host the newest declaration names.
pub(crate) async fn run(settings: &Settings) -> Result<()> {
    let cluster = Cluster::open(settings).await?;
    cluster
        .close_after(async {
            let (log, name) = cluster.log();
            let host = format!("the log's host `{name}`");
            let declarations = log.fold(Declaration::newest);
            let declarations = answer(&host, declarations).await??;
            let deploys = answer(&host, log.fold(Deploys::insert)).await??;
            let statuses = answer(&host, log.fold(Statuses::insert)).await??;
            warn_skipped(&log, &host).await?;
            let declaration = declarations.borrow();
            let (deploys, statuses) = (deploys.borrow(), statuses.borrow());
            let rows = declaration.iter().flat_map(|newest| {
                let builds = newest.payload.builds();
                newest
                    .payload
                    .topology()
                    .hosts()
                    .iter()
                    .map(|(name, &host)| {
                        let system = builds.get(name).map(protocol::Build::system);
                        let deploy = deploys.get(newest, host);
                        row(name, host, system, newest.offset, deploy, &statuses)
                    })
            });
            std::io::stdout().lock().write_all(table(rows).as_bytes())?;
            Ok(())
        })
        .await
}

/// Returns the rows as a table: a header, then one line per row, its columns aligned.
fn table(rows: impl Iterator<Item = [String; 5]>) -> String {
    let rows: Vec<[String; 5]> = rows.collect();
    let rows = || rows.iter().map(|row| row.each_ref().map(String::as_str));
    let columns = Columns::fit(std::iter::once(HEADER).chain(rows()));
    let lines = std::iter::once(HEADER).chain(rows());
    lines.map(|row| columns.line(row) + "\n").collect()
}

/// Returns `host`'s row, named `name`: the system the declaration at `declaration` names for it,
/// the host's progress toward it with the first line of a failure's error, and the system its
/// newest successful `Status` runs with that record's time.
fn row(
    name: &Name,
    host: Id<Host>,
    system: Option<System>,
    declaration: Offset,
    deploy: Option<&Record<Deploy>>,
    statuses: &Statuses,
) -> [String; 5] {
    let progress =
        system.as_ref().map(
            |system| match statuses.progress(host, system, declaration, deploy) {
                Progress::Failed(failure) => {
                    let failure = failure.to_string();
                    format!("failed: {}", failure.lines().next().unwrap_or_default())
                }
                progress => progress.to_string(),
            },
        );
    let running = statuses.running(host);
    let dash = || String::from("-");
    [
        name.to_string(),
        system.map_or_else(dash, |system| system.to_string()),
        progress.unwrap_or_else(dash),
        running.map_or_else(dash, |record| record.payload.system.to_string()),
        running.map_or_else(dash, |record| format!("{:.0}", record.time)),
    ]
}

#[cfg(test)]
mod tests {
    use closure::Closure;
    use identity::EndpointId;
    use log::{Offset, Record};
    use nix::System;
    use protocol::{Deploy, Status};

    use super::*;

    const DEV_3: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
    const DEV_5: &str = "330e4b32bb0bed5b85fc62cf0ab5ef03b0d9c8b5ca02510d1913a248d0cca3fa";
    const SERVER: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";
    const ONE: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11";
    const TWO: &str = "/nix/store/4r28akpkqkj54s6zh5vpbpz57z09h2ii-nixos-system-dev-3-26.11";
    const DEV_5_SYSTEM: &str =
        "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-5-26.11";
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
        nix::test_utils::system(text.parse::<nix::StorePath>().expect("a store path"))
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn deploy(host: &str, declaration: u64, result: Result<(), &str>) -> Deploy {
        Deploy {
            host: id(host),
            declaration: Offset::from(declaration),
            result: result
                .map(|()| Closure::from(iroh_blobs::Hash::from_bytes([0x0c; 32])))
                .map_err(str::to_owned),
        }
    }

    fn status(toplevel: &str, result: Result<(), &str>) -> Status {
        Status::new(system(toplevel), result.map_err(str::to_owned))
    }

    // A recorded log, against declaration 4: dev-3 runs the system an older declaration named,
    // and its switch to the declared one failed; dev-5's build failed and it runs nothing;
    // server runs what is declared; a host the declaration names no system for shows dashes.
    // Each host's `Deploy` is its builder's for declaration 4.
    #[test]
    fn table_shows_each_host_declared_progress_and_running() {
        let deploys = [
            record(5, 5, SERVER, deploy(SERVER, 4, Ok(()))),
            record(
                6,
                5,
                SERVER,
                deploy(DEV_5, 4, Err("error: builder failed\n  exit 1")),
            ),
            record(7, 5, SERVER, deploy(DEV_3, 4, Ok(()))),
        ];
        let mut statuses = Statuses::default();
        for record in [
            record(2, 2, DEV_3, status(ONE, Ok(()))),
            record(8, 6, SERVER, status(SERVER_SYSTEM, Ok(()))),
            record(9, 7, DEV_3, status(TWO, Err("activation failed\n  exit 4"))),
        ] {
            statuses.insert(record);
        }

        let declared = [
            ("dev-3", DEV_3, Some(TWO)),
            ("dev-5", DEV_5, Some(DEV_5_SYSTEM)),
            ("server", SERVER, Some(SERVER_SYSTEM)),
            ("spare", SERVER, None),
        ];
        let rows = declared.iter().map(|(host, text, declared)| {
            let deploy = deploys
                .iter()
                .find(|deploy| deploy.payload.host == id(text) && declared.is_some());
            let declared = declared.map(system);
            row(
                &name(host),
                id(text),
                declared,
                Offset::from(4),
                deploy,
                &statuses,
            )
        });
        let expected = [
            "HOST    DECLARED                                                               PROGRESS                              RUNNING                                                                AT",
            "dev-3   /nix/store/4r28akpkqkj54s6zh5vpbpz57z09h2ii-nixos-system-dev-3-26.11   failed: switch: activation failed     /nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11   2026-11-18T09:02:00Z",
            "dev-5   /nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-5-26.11   failed: build: error: builder failed  -                                                                      -",
            "server  /nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11  running                               /nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11  2026-11-18T09:06:00Z",
            "spare   -                                                                      -                                     /nix/store/4sd8k75h8ycwaj8ly4pyvq5alakrf405-nixos-system-server-26.11  2026-11-18T09:06:00Z",
        ];
        assert_eq!(table(rows).lines().collect::<Vec<_>>(), expected);
    }
}
