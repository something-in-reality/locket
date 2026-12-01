//! `belmont status`: each host the newest declaration names, with its progress toward the system
//! declared for it, and the system the host runs since when, one line per host.

use std::io::Write as _;

use anyhow::{Context as _, Result};
use identity::{Host, Id, Name};
use protocol::fold::Ref;
use protocol::{Folds, Progress};

use crate::apply::{progressed, unreported_line, version};
use crate::cluster::{Reach, warn_skipped};
use crate::layout::{Detail, Heading, Layout, Line, Mark};
use crate::settings::Settings;

/// Folds the `declaration`, `deploy` and `status` topics to their ends, and prints a heading
/// naming the cluster and a line for each host the newest declaration names.
pub(crate) async fn run(settings: &Settings) -> Result<()> {
    let cluster = Reach::open(settings).await?;
    let layout = Layout::stdout();
    cluster
        .close_after(async {
            let (log, id) = cluster.log();
            let host = format!("failed to read the log of host `{id}`");
            let folds = Folds::fold(&log).await.context(host)?;
            warn_skipped(&log, id).await?;
            let folded = folds.borrow();
            let (folded, layout) = (&folded, &layout);
            let lines = folded.declaration().into_iter().flat_map(move |newest| {
                let hosts = newest.payload.topology().hosts().iter();
                hosts.map(move |(name, &host)| line(name, host, folded, layout))
            });
            let cluster = cluster.name();
            anstream::stdout()
                .lock()
                .write_all(render(cluster, lines, layout).as_bytes())?;
            Ok(())
        })
        .await
}

/// Returns the heading `machines  <cluster>` and each of `lines` laid out for `layout`.
fn render(cluster: &Name, lines: impl Iterator<Item = Line>, layout: &Layout) -> String {
    let lines: Vec<Line> = lines.collect();
    let table = layout.table(lines.iter().map(|line| &line.name));
    let lines: String = lines.iter().map(|line| table.line(line) + "\n").collect();
    format!("{}  {cluster}\n{lines}", Heading("machines"))
}

/// Returns `host`'s line, named `name`: its progress toward the system the newest declaration of
/// `folds` names for it, a failure by the first line of its error; then the system its newest
/// successful `Status` runs, since that record's time as `layout` shows it.
fn line(name: &Name, host: Id<Host>, folds: &Ref<'_>, layout: &Layout) -> Line {
    if folds.unreported(host) {
        return unreported_line(name);
    }
    let line = match folds.progress(host) {
        Some(Progress::Failed(failure)) => {
            let failure = failure.to_string();
            let first = failure.lines().next().unwrap_or_default();
            Line::new(Mark::Failed, name.as_str().into()).with(Detail::text(first))
        }
        Some(progress) => progressed(name, &progress),
        None => {
            Line::new(Mark::Left, name.as_str().into()).with(Detail::text("no system declared"))
        }
    };
    match folds.running(host) {
        Some(record) => line.with(Detail::Text(format!(
            "{} since {}",
            version(name, &record.payload.system),
            layout.time(record.time)
        ))),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use identity::EndpointId;
    use log::{Offset, Record};
    use nix::System;
    use protocol::{
        Build, Closure, Declaration, Deploy, Deploys, Roles, Status, Statuses, Topology,
    };
    use tokio::sync::watch;

    use super::*;
    use crate::layout::Terminal;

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
        Folds::new(
            watch::channel(Some(declaration.clone())).1,
            watch::channel(deploys.clone()).1,
            watch::channel(statuses.clone()).1,
        )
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

    // A darwin host, which no builder builds, is listed as any host: building while it reports
    // another system than the declaration names, running once its `Status` names that system,
    // and failed with the error of a `Status` that failed.
    #[test]
    fn darwin_host_shows_its_progress_as_any_host() {
        const LAPTOP: &str = "f1ec1e0343d960f48ada399801608670f30e81f59d61778a814ede0f70e04bcc";
        const OLD: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-darwin-system-26.11";
        const NEW: &str = "/nix/store/4r28akpkqkj54s6zh5vpbpz57z09h2ii-darwin-system-26.11";
        let hosts = [("laptop", LAPTOP), ("server", SERVER)];
        let topology = Topology::new(
            hosts.map(|(host, text)| (name(host), id(text))).into(),
            Roles::new(name("server"), Vec::new(), vec![name("server")]).expect("the roles"),
            BTreeMap::new(),
        )
        .expect("a topology");
        let build = Build {
            derivation: nix::test_utils::derivation(
                format!("{NEW}.drv").parse().expect("a store path"),
                NEW.parse().expect("a store path"),
            ),
            closure: Closure::from([0x0d; 32]),
            builder: None,
        };
        let builds = BTreeMap::from([(id(LAPTOP), build)]);
        let payload = Declaration::new(topology, builds).expect("a declaration");
        let declaration = record(4, 0, SERVER, payload);
        let deploys = Deploys::default();
        let layout = Layout::default();
        let shown = |statuses: &Statuses| {
            let held = folds(&declaration, &deploys, statuses);
            let lines = std::iter::once(line(&name("laptop"), id(LAPTOP), &held.borrow(), &layout));
            anstream::adapter::strip_str(&render(&name("dev"), lines, &layout)).to_string()
        };

        // A Mac whose process has never reported is not building: nothing builds it, and the line
        // says what `apply` says.
        let silent = shown(&Statuses::default());
        assert!(
            silent.contains("· laptop  no status from its process; run `belmont apply` on the Mac"),
            "{silent}"
        );

        let mut statuses = Statuses::default();
        statuses.insert(record(2, 2, LAPTOP, status(OLD, Ok(()))));
        let building = shown(&statuses);
        assert!(building.contains("laptop  building"), "{building}");
        assert!(building.contains("26.11 (zcc3z2y8) since"), "{building}");

        let mut failed = statuses.clone();
        failed.insert(record(5, 5, LAPTOP, status(NEW, Err("failed to activate"))));
        let failed = shown(&failed);
        assert!(
            failed.contains("✗ laptop  switch: failed to activate"),
            "{failed}"
        );

        statuses.insert(record(5, 5, LAPTOP, status(NEW, Ok(()))));
        let running = shown(&statuses);
        assert!(
            running.contains("✓ laptop  26.11 (4r28akpk) since"),
            "{running}"
        );
    }

    // A recorded log, against declaration 4: dev-3 runs the system an older declaration named,
    // and its switch to the declared one failed; dev-5's build failed and it runs nothing;
    // server runs what is declared; spare, which the declaration names no system for, says so
    // with the system it runs. Each host's `Deploy` is its builder's for declaration 4. On a
    // terminal each time prints relative to now.
    #[test]
    fn each_host_shows_its_progress_and_what_it_runs() {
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
        let held = folds(&declaration, &deploys, &statuses);
        let folded = held.borrow();
        let printed = |layout: Layout| {
            let hosts = declaration.payload.topology().hosts().iter();
            let lines = hosts.map(|(host, &id)| line(host, id, &folded, &layout));
            anstream::adapter::strip_str(&render(&name("dev"), lines, &layout)).to_string()
        };
        let expected = |since: [&str; 3]| {
            [
                String::from("machines  dev"),
                String::from("  ✗ dev-3   switch: activation failed"),
                format!("            26.11 (zcc3z2y8) since {}", since[0]),
                String::from("  ✗ dev-5   build: error: builder failed"),
                format!("  ✓ server  26.11 (4sd8k75h) since {}", since[1]),
                String::from("  · spare   no system declared"),
                format!(
                    "            nixos-system-server-26.11 (4sd8k75h) since {}",
                    since[2]
                ),
            ]
            .map(|line| line + "\n")
            .concat()
        };
        let times = [
            "2026-11-18T09:02:00Z",
            "2026-11-18T09:06:00Z",
            "2026-11-18T09:06:00Z",
        ];
        assert_eq!(printed(Layout::default()), expected(times));
        let now = "2026-11-18T09:12:30Z".parse().expect("a time");
        for width in [80, 120] {
            let terminal = Layout(Some(Terminal { width, now }));
            let ago = ["10 minutes ago", "6 minutes ago", "6 minutes ago"];
            assert_eq!(printed(terminal), expected(ago), "{width}");
        }
    }
}
