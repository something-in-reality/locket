//! `locket status`: one line per host the newest declaration names, in columns: a margin that
//! marks this machine, the host's [`Mark`], its name, where it runs, its roles, and its state.
//! A host that runs the declared system shows the age of its `Status`; one on its way shows a
//! [`changing`] bar of the four [`Stage`]s at the stage and counts its `Progress` reports; one
//! that failed shows the bar stopped at the failed stage and its error; one that never reported
//! shows why. Each app a host's newest `Load` names as failed is a line under the host, with why.
//! `--long` adds the system and the description under each host, and `--watch` redraws the table
//! as records arrive.
//!
//! ```text
//!   ✓ laptop   macOS    store         2h
//! > ✓ dev      laptop   builder       4m
//!   ◐ mail     GCP                    ━━━━ ━━━━ ──── ────  switch
//!   ✗ web      GCP                    ━━━━ ━━━━ ━━━━ ────  error: activation failed
//!   ○ new      GCP                    not created
//! ```

use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::Duration;

use anstyle::{AnsiColor, Style};
use anyhow::{Context as _, Result, anyhow};
use declaration::{Declared, Machine};
use identity::{EndpointId, Host, Id, Name};
use jiff::Timestamp;
use protocol::app::Loads;
use protocol::fold::Ref;
use protocol::{Counts, Failure, Folds, Phase, Progresses, Stage};
use tokio::time::Instant;

use crate::reach::{Reach, warn_skipped};
use crate::render::{self, Block, Layout, Live, Mark, Row, bar, changing};
use crate::report::version;
use crate::{Waited, mac};

/// How often `--watch` redraws the ages when no record arrives.
const REFRESH: Duration = Duration::from_secs(30);

/// Returns the row of the host `name`, whose id is `id`, from `folds`, `progresses` and `loads`;
/// `entry` is what the local locket's file declares of it, and `long` adds its system and
/// description beneath it.
fn row(
    (name, id, here): (&Name, Id<Host>, bool),
    entry: Option<&Declared>,
    folds: &Ref<'_>,
    (progresses, loads): (&Progresses, &Loads),
    (now, long): (Timestamp, bool),
) -> Row {
    let running = folds.running(id);
    let record = folds.progress(progresses, id);
    let reported = |least: Stage| match record.map(|record| &record.payload) {
        Some(progress) if progress.stage >= least => (progress.stage, progress.counts),
        _ => (least, None),
    };
    let (mark, state) = match folds.phase(id) {
        Some(Phase::Running) => {
            let since = running.map(|record| render::age(record.time, now));
            (Mark::Done, since.unwrap_or_default())
        }
        Some(Phase::Built) => {
            let (stage, counts) = reported(Stage::Fetch);
            (Mark::Changing, changing(stage, counts))
        }
        Some(Phase::Failed(failure)) => {
            let (failed, cause) = match &failure {
                Failure::Build(cause) => (Stage::Build, cause),
                Failure::Switch(cause) => (Stage::Switch, cause),
            };
            // A switch fails at the stage the host reported; a build at the one its builder did.
            let stopped = record.filter(|record| {
                matches!(failure, Failure::Build(_)) || record.author == EndpointId::from(id)
            });
            let (stage, counts) = stopped.map_or((failed, None), |record| {
                (record.payload.stage, record.payload.counts)
            });
            let fraction = counts.as_ref().and_then(Counts::fraction);
            let cause = cause.lines().next().unwrap_or_default();
            let bar = bar(stage, fraction, true);
            (Mark::Failed, format!("{bar}  error: {cause}"))
        }
        Some(Phase::Pending) if running.is_some() => {
            let (stage, counts) = reported(Stage::Build);
            (Mark::Changing, changing(stage, counts))
        }
        Some(Phase::Pending) => {
            let machine = entry.map(Declared::machine);
            let state = match machine {
                Some(Machine::Guest(_) | Machine::Cloud(_)) => "not created",
                _ => "not reported",
            };
            (Mark::Absent, String::from(state))
        }
        None => (Mark::Absent, String::from("no system declared")),
    };
    let newest = folds.declaration().map(|newest| &newest.payload);
    let target = newest.and_then(|newest| newest.builds().get(&id).map(|build| build.system()));
    let system = running
        .map(|record| record.payload.system.clone())
        .or(target);
    let system = system.map(|system| version(name, &system));
    let description = entry.and_then(Declared::description).map(str::to_owned);
    let shown: Vec<String> = system.into_iter().chain(description).collect();
    // The roles as a locket's file states them: the log and the object store are `store`.
    let mut roles: Vec<String> = (newest.map(|newest| newest.topology().roles()))
        .into_iter()
        .flat_map(|roles| roles.held(name))
        .map(|role| declaration::Role::from(role).to_string())
        .collect();
    roles.dedup();
    let (dim, red) = (Style::new().dimmed(), AnsiColor::Red.on_default());
    let failed = loads.of(id).into_iter().flat_map(|load| &load.failed);
    let failed = failed.map(|(app, why)| format!("{red}app `{app}` failed to load: {why}{red:#}"));
    let long = (long && !shown.is_empty()).then(|| format!("{dim}{}{dim:#}", shown.join(" · ")));
    Row {
        here,
        mark,
        cells: [
            name.to_string(),
            entry
                .map(|entry| entry.machine().to_string())
                .unwrap_or_default(),
            roles.join(", "),
        ],
        state,
        beneath: failed.chain(long).collect(),
    }
}

/// Returns the table of the hosts of the newest `Declaration` in `folds`, with `progresses` and
/// `loads`; `declared` is the local locket's file's hosts, and `nodename` this machine's host
/// name.
fn table(
    folds: &Ref<'_>,
    records: (&Progresses, &Loads),
    declared: Option<&BTreeMap<Name, Declared>>,
    nodename: &str,
    shown: (Timestamp, bool),
) -> Vec<String> {
    let Some(newest) = folds.declaration() else {
        return Vec::new();
    };
    let topology = newest.payload.topology();
    let rows: Vec<Row> = (topology.hosts().iter())
        .map(|(name, &id)| {
            let entry = declared.and_then(|declared| declared.get(name));
            let host = (name, id, mac::names(nodename, name));
            row(host, entry, folds, records, shown)
        })
        .collect();
    render::rows(&rows)
}

/// Folds the `declaration`, `deploy`, `status`, `progress` and `load` topics through `reach`,
/// and prints the table of the hosts the newest declaration names, once, or with `watch` redrawn
/// as records arrive until interrupted. Where it runs and each description come from `declared`,
/// the hosts of the locket's file, when `status` runs among the locket's files.
///
/// # Errors
///
/// The log failing to fold, standard output failing to write, and the interrupt failing to be
/// listened for.
pub async fn run(
    reach: &Reach,
    declared: Option<&BTreeMap<Name, Declared>>,
    watch: bool,
    long: bool,
) -> Result<()> {
    let nodename = mac::nodename();
    reach
        .close_after(async {
            let (log, id) = reach.log();
            let host = format!("failed to read the log at `{id}`");
            let mut folds = Folds::fold(&log).await.context(host.clone())?;
            let mut progresses = log.fold(Progresses::insert).await.context(host.clone())?;
            let mut loads = log.fold(Loads::insert).await.context(host)?;
            warn_skipped(&log, id).await?;
            let lines = |folds: &Folds, progresses: &Progresses, loads: &Loads| {
                let shown = (Timestamp::now(), long);
                table(
                    &folds.borrow(),
                    (progresses, loads),
                    declared,
                    &nodename,
                    shown,
                )
            };
            if !watch {
                let lines = lines(&folds, &progresses.borrow(), &loads.borrow());
                let text: String = lines.iter().map(|line| line.clone() + "\n").collect();
                let mut stdout = anstream::stdout().lock();
                return stdout.write_all(text.as_bytes()).map_err(render::output);
            }
            let mut block = Block::new(Live::new(&Layout::stdout()));
            let interrupt = tokio::signal::ctrl_c();
            tokio::pin!(interrupt);
            loop {
                let (progressed, loaded) =
                    (progresses.borrow_and_update(), loads.borrow_and_update());
                block.show(lines(&folds, &progressed, &loaded));
                drop((progressed, loaded));
                let changed = async {
                    tokio::select! {
                        changed = folds.changed() => changed,
                        changed = progresses.changed() => changed,
                        changed = loads.changed() => changed,
                    }
                };
                match crate::wait(changed, Some(Instant::now() + REFRESH), &mut interrupt).await {
                    Waited::Came(changed) => {
                        changed.map_err(|_| anyhow!("log connection closed"))?;
                    }
                    Waited::Passed => {}
                    Waited::Interrupted(interrupted) => {
                        interrupted.context("failed to listen for an interrupt")?;
                        block.finish();
                        return Ok(());
                    }
                }
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use identity::{EndpointId, Id};
    use log::{Offset, Record};
    use nix::System;
    use protocol::{
        Build, Closure, Declaration, Deploy, Deploys, Progress, Progresses, Roles, Status,
        Statuses, Topology,
    };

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

    /// Returns the folds holding `declaration`, `deploys` and `statuses`.
    fn folds(declaration: &Record<Declaration>, deploys: &Deploys, statuses: &Statuses) -> Folds {
        Folds::of(Some(declaration.clone()), deploys.clone(), statuses.clone())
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
            Roles::new(vec![name("server")], vec![name("server")]).expect("the roles"),
        )
        .expect("a topology");
        let builds = builds.map(|(host, toplevel)| (id(host), build(toplevel)));
        let payload = Declaration::new(topology, builds.into()).expect("a declaration");
        record(4, 0, SERVER, payload)
    }

    use super::*;

    const NOW: &str = "2026-11-18T09:12:30Z";

    /// The locket file's hosts: a Mac `laptop`, its guest `dev-3`, `dev-5` and `spare` on
    /// Compute Engine, and `server`, a machine of its own, with a description.
    fn declared() -> BTreeMap<Name, Declared> {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let file = infrastructure.path().join("chain/dev.toml");
        fs_err::create_dir_all(file.parent().expect("chain/")).expect("chain/");
        let cloud = r#"{ project = "p", zone = "us-central1-a", machine-type = "c4a-standard-1", disk = "20GiB" }"#;
        fs_err::write(
            &file,
            format!(
                r#"
                [locket]
                nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
                nix-darwin = "github:nix-darwin/nix-darwin"
                [roles]
                store = ["server"]
                builder = ["server"]
                [hosts.laptop]
                system = "aarch64-darwin"
                [hosts.dev-3]
                system = {{ hypervisor = "laptop", memory = "4GiB", disk = "20GiB" }}
                [hosts.dev-5]
                system = {cloud}
                [hosts.spare]
                system = {cloud}
                [hosts.server]
                system = "x86_64-linux"
                description = "builds the others"
                "#
            ),
        )
        .expect("the locket's file");
        declaration::hosts(&file).expect("the hosts")
    }

    /// The table of the hosts of `declaration()`, with the log of `deploys`, `statuses` and
    /// `progresses`, as plain lines; `declared` is the locket file's hosts.
    fn printed(
        records: (&Deploys, &Statuses, &Progresses),
        declared: Option<&BTreeMap<Name, Declared>>,
        long: bool,
    ) -> Vec<String> {
        printed_with(records, &Loads::default(), declared, long)
    }

    /// The table as [`printed`] returns it, with the log of `loads` too.
    fn printed_with(
        (deploys, statuses, progresses): (&Deploys, &Statuses, &Progresses),
        loads: &Loads,
        declared: Option<&BTreeMap<Name, Declared>>,
        long: bool,
    ) -> Vec<String> {
        let declaration = declaration();
        let held = folds(&declaration, deploys, statuses);
        let shown = (NOW.parse().expect("a time"), long);
        let records = (progresses, loads);
        let table = table(&held.borrow(), records, declared, "dev-3.local", shown);
        table.iter().map(|line| render::plain(line)).collect()
    }

    /// The log for the four hosts of `declaration()`: dev-3 failed to switch, dev-5 never built,
    /// server runs what is declared, spare has no system declared.
    fn log() -> (Deploys, Statuses) {
        let mut deploys = Deploys::default();
        deploys.insert(record(5, 5, SERVER, deploy(DEV_3, 4, Ok(()))));
        let mut statuses = Statuses::default();
        for record in [
            record(2, 2, DEV_3, status(ONE, Ok(()))),
            record(8, 6, SERVER, status(SERVER_SYSTEM, Ok(()))),
            record(9, 7, DEV_3, status(TWO, Err("activation failed\n  exit 4"))),
        ] {
            statuses.insert(record);
        }
        (deploys, statuses)
    }

    // Each mark and its state, the columns aligned to the widest cell of each, `>` on this
    // machine: dev-3 failed to switch, dev-5 was never built, server runs what is declared since
    // six minutes, spare has no system declared.
    #[test]
    fn each_mark_states_what_the_records_say() {
        let (deploys, statuses) = log();
        let declared = declared();
        assert_eq!(
            printed(
                (&deploys, &statuses, &Progresses::default()),
                Some(&declared),
                false
            ),
            [
                "> ✗ dev-3    laptop                          ━━━━ ━━━━ ──── ────  error: activation failed",
                "  ○ dev-5    GCP                             not created",
                "  ✓ server   x86_64-linux   store, builder   6m",
                "  ○ spare    GCP                             no system declared",
            ]
        );
    }

    // A host on its way shows the stage and counts of its furthest `Progress` toward the newest
    // declaration, from its builder or itself: building before its `Deploy`, and fetching at
    // least once it is built; a `Progress` toward an older declaration is ignored, and a host
    // running its system shows its age. A failed build stops the bar at the builder's stage, and
    // a failed switch at the host's own.
    #[test]
    fn a_host_on_its_way_shows_its_stage_and_counts() {
        let mut statuses = Statuses::default();
        statuses.insert(record(2, 2, DEV_3, status(ONE, Ok(()))));
        let state = |deploys: &Deploys, statuses: &Statuses, progresses: &Progresses| {
            let table = printed((deploys, statuses, progresses), None, false);
            table[0]
                .split_once("dev-3")
                .expect("a host")
                .1
                .trim()
                .to_owned()
        };
        let progress = |stage, counts| Progress {
            host: id(DEV_3),
            declaration: Offset::from(4),
            stage,
            counts,
        };
        let (mut deploys, mut progresses) = (Deploys::default(), Progresses::default());
        assert_eq!(
            state(&deploys, &statuses, &progresses),
            "──── ──── ──── ────  build"
        );
        let stale = Progress {
            declaration: Offset::from(1),
            ..progress(Stage::Switch, None)
        };
        progresses.insert(record(3, 3, DEV_3, stale));
        assert_eq!(
            state(&deploys, &statuses, &progresses),
            "──── ──── ──── ────  build"
        );
        let building = progress(Stage::Build, Some(Counts::derivations(14, 112)));
        progresses.insert(record(6, 6, SERVER, building));
        assert_eq!(
            state(&deploys, &statuses, &progresses),
            "━─── ──── ──── ────  build  14 / 112"
        );
        let mut failed = Deploys::default();
        failed.insert(record(
            7,
            7,
            SERVER,
            deploy(DEV_3, 4, Err("no space\nleft")),
        ));
        assert_eq!(
            state(&failed, &statuses, &progresses),
            "━─── ──── ──── ────  error: no space"
        );
        deploys.insert(record(7, 7, SERVER, deploy(DEV_3, 4, Ok(()))));
        assert_eq!(
            state(&deploys, &statuses, &progresses),
            "━━━━ ──── ──── ────  fetch"
        );
        let fetching = Counts::bytes(1_288_490_189, 3_113_851_290);
        progresses.insert(record(8, 8, DEV_3, progress(Stage::Fetch, Some(fetching))));
        assert_eq!(
            state(&deploys, &statuses, &progresses),
            "━━━━ ━━── ──── ────  fetch  1.2 / 2.9 GiB"
        );
        for (offset, stage, expected) in [
            (9, Stage::Switch, "━━━━ ━━━━ ──── ────  switch"),
            (10, Stage::Confirm, "━━━━ ━━━━ ━━━━ ────  confirm"),
        ] {
            progresses.insert(record(offset, 9, DEV_3, progress(stage, None)));
            assert_eq!(state(&deploys, &statuses, &progresses), expected);
        }
        let mut unconfirmed = statuses.clone();
        let failure = status(TWO, Err("trial not confirmed"));
        unconfirmed.insert(record(11, 10, DEV_3, failure));
        assert_eq!(
            state(&deploys, &unconfirmed, &progresses),
            "━━━━ ━━━━ ━━━━ ────  error: trial not confirmed"
        );
        statuses.insert(record(11, 10, DEV_3, status(TWO, Ok(()))));
        assert_eq!(state(&deploys, &statuses, &progresses), "2m");
    }

    // Without the locket file the column of where a host runs is left out and the rest prints;
    // `--long` adds each host's system and description beneath it.
    #[test]
    fn the_lockets_file_adds_where_a_host_runs_and_its_description() {
        let (deploys, statuses) = log();
        let bare = printed((&deploys, &statuses, &Progresses::default()), None, false);
        assert_eq!(bare[2], "  ✓ server   store, builder   6m");
        let declared = declared();
        let long = printed(
            (&deploys, &statuses, &Progresses::default()),
            Some(&declared),
            true,
        );
        assert_eq!(long.len(), 7);
        assert_eq!(
            long[4..6],
            [
                "  ✓ server   x86_64-linux   store, builder   6m",
                "    26.11 (4sd8k75h) · builds the others"
            ]
        );
    }

    // Each app a host's newest `Load` names as failed is a line beneath the host, with why; a
    // newer `Load` naming none clears it.
    #[test]
    fn an_app_that_failed_to_load_is_a_line_beneath_its_host() {
        let (deploys, statuses) = log();
        let mut loads = Loads::default();
        let failed = protocol::app::Load {
            apps: std::collections::BTreeSet::from([name("site")]),
            failed: BTreeMap::from([(name("site"), "exports no `wasi:http/handler`".to_owned())]),
        };
        loads.insert(record(10, 8, SERVER, failed));
        let table = printed_with(
            (&deploys, &statuses, &Progresses::default()),
            &loads,
            None,
            false,
        );
        expect![[r#"
            > ✗ dev-3                     ━━━━ ━━━━ ──── ────  error: activation failed
              ○ dev-5                     not reported
              ✓ server   store, builder   6m
                app `site` failed to load: exports no `wasi:http/handler`
              ○ spare                     no system declared"#]]
        .assert_eq(&table.join("\n"));
        loads.insert(record(11, 9, SERVER, protocol::app::Load::default()));
        let table = printed_with(
            (&deploys, &statuses, &Progresses::default()),
            &loads,
            None,
            false,
        );
        assert_eq!(table.len(), 4);
    }
}
