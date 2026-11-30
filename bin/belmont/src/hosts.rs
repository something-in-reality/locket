//! `belmont`: each host the newest declaration names, with the system it declares for the host,
//! the host's progress toward it, and the system the host runs, as a table.

use std::io::Write as _;

use anyhow::Result;
use identity::{Host, Id, Name};
use protocol::{Declaration, Deploys, Folds, Progress, Statuses};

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
                let folds = Folds::new(newest, &deploys, &statuses);
                let hosts = newest.payload.topology().hosts().iter();
                hosts.map(move |(name, &host)| row(name, host, folds))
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

/// Returns `host`'s row, named `name`: the system the newest declaration of `folds` names for
/// it, the host's progress toward it with the first line of a failure's error, and the system its
/// newest successful `Status` runs with that record's time.
fn row(name: &Name, host: Id<Host>, folds: Folds<'_>) -> [String; 5] {
    let build = folds.declaration().payload.build(host);
    let system = build.map(protocol::Build::system);
    let progress = folds.progress(host).map(|progress| match progress {
        Progress::Failed(failure) => {
            let failure = failure.to_string();
            format!("failed: {}", failure.lines().next().unwrap_or_default())
        }
        progress => progress.to_string(),
    });
    let running = folds.running(host);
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
    use std::collections::BTreeMap;

    use identity::EndpointId;
    use log::{Offset, Record};
    use nix::System;
    use protocol::{Build, Closure, Deploy, Roles, Status, Topology};

    use super::*;

    const DEV_3: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
    const DEV_5: &str = "330e4b32bb0bed5b85fc62cf0ab5ef03b0d9c8b5ca02510d1913a248d0cca3fa";
    const SERVER: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";
    const SPARE: &str = "9f0d2e549fc723b164b3c05c01a596407725b4ba9090fed7e96c1650be296f93";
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
                .map(|()| Closure::from([0x0c; 32]))
                .map_err(str::to_owned),
        }
    }

    fn status(toplevel: &str, result: Result<(), &str>) -> Status {
        Status::new(system(toplevel), result.map_err(str::to_owned))
    }

    /// The declaration at offset 4: dev-3, dev-5 and server at `TWO`, `DEV_5_SYSTEM` and
    /// `SERVER_SYSTEM`, each built by server, and spare with no system.
    fn declaration() -> Record<Declaration> {
        let build = |toplevel: &str| Build {
            derivation: nix::test_utils::derivation(
                format!("{toplevel}.drv").parse().expect("a store path"),
                toplevel.parse().expect("a store path"),
            ),
            closure: Closure::from([0x0d; 32]),
            builder: Some(id(SERVER)),
        };
        let builds = [(DEV_3, TWO), (DEV_5, DEV_5_SYSTEM), (SERVER, SERVER_SYSTEM)];
        let hosts = [
            ("dev-3", DEV_3),
            ("dev-5", DEV_5),
            ("server", SERVER),
            ("spare", SPARE),
        ];
        let topology = Topology::new(
            hosts.map(|(host, text)| (name(host), id(text))).into(),
            Roles::new(name("server"), Vec::new(), vec![name("server")]).expect("the roles"),
            BTreeMap::new(),
        )
        .expect("a topology");
        let builds = builds.map(|(host, toplevel)| (id(host), build(toplevel)));
        let payload = Declaration::new(topology, builds.into()).expect("a declaration");
        record(4, 0, SERVER, payload)
    }

    // A recorded log, against declaration 4: dev-3 runs the system an older declaration named,
    // and its switch to the declared one failed; dev-5's build failed and it runs nothing;
    // server runs what is declared; spare, which the declaration names no system for, shows
    // dashes but for the system it runs. Each host's `Deploy` is its builder's for declaration 4.
    #[test]
    fn table_shows_each_host_declared_progress_and_running() {
        let mut deploys = Deploys::default();
        for record in [
            record(5, 5, SERVER, deploy(SERVER, 4, Ok(()))),
            record(
                6,
                5,
                SERVER,
                deploy(DEV_5, 4, Err("error: builder failed\n  exit 1")),
            ),
            record(7, 5, SERVER, deploy(DEV_3, 4, Ok(()))),
        ] {
            deploys.insert(record);
        }
        let mut statuses = Statuses::default();
        for record in [
            record(2, 2, DEV_3, status(ONE, Ok(()))),
            record(8, 6, SERVER, status(SERVER_SYSTEM, Ok(()))),
            record(9, 7, DEV_3, status(TWO, Err("activation failed\n  exit 4"))),
            record(10, 6, SPARE, status(SERVER_SYSTEM, Ok(()))),
        ] {
            statuses.insert(record);
        }

        let declaration = declaration();
        let folds = Folds::new(&declaration, &deploys, &statuses);
        let hosts = declaration.payload.topology().hosts().iter();
        let rows = hosts.map(|(host, &id)| row(host, id, folds));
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
