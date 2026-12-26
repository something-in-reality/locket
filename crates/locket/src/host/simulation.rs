//! The life of a host in a simulation: a machine whose disk survives and whose memory does not, and
//! faults from a seed.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    future::pending,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Result, bail};
use locket_core::{
    AppendError, Archive, Batch, Digest, Encrypted, Key, Log, Outcome, Page, Position, SecretKey,
    System,
};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    runtime::Builder,
    select,
    sync::watch,
    task::{JoinSet, LocalSet, spawn_local},
    time::{Instant, sleep},
};

use super::{machine::Machine, system};

const LIMIT: Duration = Duration::from_secs(600);

/// What happens to a machine with a system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Good,
    /// It has no network.
    Offline,
    /// The kernel panics.
    Panics,
    /// A switch and a boot end in emergency mode, which stops the daemon.
    Emergency,
    /// Its release of Locket does not start.
    Broken,
    /// Its release of Locket can't open the log of the log host.
    NoLog,
}

/// A system: what it does, and the parts whose change requires a reboot.
#[derive(Clone, Copy, Debug)]
struct Kept {
    kind: Kind,
    kernel: u8,
    inhibitor: u8,
}

/// Why a boot ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    PowerCut,
    Reboot,
    /// The switch has restarted the daemon, or emergency mode has stopped it.
    Daemon,
}

struct Entry {
    system: String,
    left: Option<u32>,
}

#[expect(clippy::struct_excessive_bools, reason = "each is a fact of its own")]
struct World {
    random: StdRng,
    systems: BTreeMap<String, Kept>,
    key: SecretKey,
    // The disk.
    store: BTreeSet<String>,
    profile: String,
    entries: Vec<Entry>,
    disk: BTreeMap<PathBuf, Vec<u8>>,
    // The memory.
    running: String,
    booted: String,
    memory: BTreeMap<PathBuf, Vec<u8>>,
    is_switching: bool,
    is_watching: bool,
    is_emergency: bool,
    /// The last time at which the daemon was connected.
    connected: Option<Instant>,
    // The surroundings.
    has_network: bool,
    session: Option<&'static str>,
    /// The time of the last login.
    login: Instant,
    /// The number of calls until the power is cut, or until the daemon crashes.
    calls: Option<u32>,
    crashes: bool,
    log: Vec<String>,
}

/// A machine in a boot. The machine of an earlier boot does nothing any more.
#[derive(Clone)]
struct Simulated {
    world: Arc<Mutex<World>>,
    end: watch::Sender<Option<End>>,
}

impl World {
    fn kept(&self, system: &str) -> Kept {
        self.systems[system]
    }

    fn is_online(&self) -> bool {
        self.has_network && self.kept(&self.running).kind != Kind::Offline
    }

    fn install(&mut self, system: &str) {
        assert!(!self.has_failed(system), "a system that has failed is started again");
        if !self.entries.iter().any(|entry| entry.system == system) {
            self.entries.push(Entry { system: system.into(), left: Some(1) });
        }
    }

    // r[host.switch]
    fn has_failed(&self, system: &str) -> bool {
        self.booted != system
            && self.entries.iter().any(|entry| entry.system == system && entry.left == Some(0))
    }

    /// Starts the system that systemd-boot chooses, and returns whether the boot is counted.
    fn boot(&mut self) -> bool {
        loop {
            let rank = |entry: &&mut Entry| (entry.left != Some(0), entry.system == self.profile);
            let entry = self.entries.iter_mut().max_by_key(rank).expect("an entry");
            let is_counted = entry.left.is_some();
            entry.left = entry.left.map(|left| left.saturating_sub(1));
            self.booted.clone_from(&entry.system);
            self.log.push(format!("boot {} {is_counted}", self.booted));
            if self.systems[&self.booted].kind != Kind::Panics {
                self.running.clone_from(&self.booted);
                self.memory.clear();
                (self.is_switching, self.is_watching) = (false, false);
                self.is_emergency = self.kept(&self.running).kind == Kind::Emergency;
                (self.session, self.connected) = (None, None);
                return is_counted;
            }
        }
    }

    // r[host.connected]
    /// Checks that the watch has a reason to reboot the host.
    fn check_watch(&self) {
        let of_running = |entry: &&Entry| entry.system == self.running;
        let has_booted = self.entries.iter().filter(of_running).any(|entry| entry.left.is_none());
        assert!(!has_booted || self.is_emergency, "a system that has booted before is given up");
        // The watch ignores a connection within the first 30 s after a switch.
        let recently = Duration::from_mins(9);
        let is_connected = self.connected.is_some_and(|at| at.elapsed() < recently);
        assert!(!is_connected, "a host that is connected is rebooted: {:#?}", self.log);
    }

    fn print_entries(&self) -> Result<String> {
        if self.is_emergency {
            bail!("`/boot` is not mounted");
        }
        let entries = self.entries.iter().map(|Entry { system, left }| {
            serde_json::json!({
                "id": "nixos.conf", "type": "type1", "triesLeft": left,
                "options": format!("init={system}/init loglevel=4"),
            })
        });
        // The entry of the running boot, whose file has been removed.
        let loader = serde_json::json!({ "id": "old.conf", "type": "loader", "triesLeft": null });
        Ok(serde_json::Value::from_iter(entries.chain([loader])).to_string())
    }

    fn resolve(&self, link: &str) -> String {
        let (system, part) = match link.trim_start_matches('/').split('/').collect::<Vec<_>>()[..] {
            ["run", "current-system", ref part @ ..] => (&self.running, part.first().copied()),
            ["run", "booted-system", ref part @ ..] => (&self.booted, part.first().copied()),
            [_, _, _, _, "system", ref part @ ..] => (&self.profile, part.first().copied()),
            _ => panic!("{link}"),
        };
        match part {
            None => system.clone(),
            Some("switch-inhibitors") => format!("inhibitor-{}", self.kept(system).inhibitor),
            Some(part) => format!("{part}-{}", self.kept(system).kernel),
        }
    }
}

impl Simulated {
    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().expect("no panic")
    }

    /// Counts a call, at which the power can be cut. Nothing happens after the end of a boot.
    async fn call(&self, text: String) {
        if self.is_over() {
            pending::<()>().await;
        }
        let is_cut = {
            let mut world = self.world();
            world.log.push(text);
            if let Some(calls) = &mut world.calls {
                *calls = calls.saturating_sub(1);
            }
            world.calls == Some(0)
        };
        if is_cut {
            let mut world = self.world();
            world.calls = None;
            let end = if world.crashes { End::Daemon } else { End::PowerCut };
            drop(world);
            self.finish(end);
        }
        if self.is_over() {
            pending::<()>().await;
        }
        sleep(Duration::from_millis(100)).await;
    }

    fn is_over(&self) -> bool {
        matches!(*self.end.borrow(), Some(End::PowerCut | End::Reboot))
    }

    fn finish(&self, end: End) {
        self.end.send_if_modified(|current| {
            let is_first = matches!(current, None | Some(End::Daemon));
            if is_first {
                *current = Some(end);
            }
            is_first
        });
    }

    /// Ends the boot because the host decides so.
    fn reboot(&self) {
        // r[host.connected]
        let is_used = matches!(self.world().session, Some("active" | "online"));
        // A login can coincide with the reboot.
        let is_used = is_used && self.world().login.elapsed() > Duration::from_secs(1);
        assert!(!is_used, "a user who is logged in is cut off");
        self.finish(End::Reboot);
    }

    /// Runs `switch-to-configuration switch`, also if the daemon ends in the meantime.
    async fn switch(&self, system: &str) -> Result<()> {
        self.call(format!("  writes the entry of {system}")).await;
        self.world().install(system);
        let seconds = [60, 60, 60, 1500][self.world().random.random_range(0..4)];
        let seconds = self.world().random.random_range(1..seconds);
        sleep(Duration::from_secs(seconds)).await;
        self.call(format!("  starts the units of {system}")).await;
        let kind = {
            let mut world = self.world();
            let kind = world.kept(system).kind;
            if world.random.random_ratio(1, 10) && kind == Kind::Good {
                world.is_switching = false;
                bail!("a unit prevents the switch");
            }
            system.clone_into(&mut world.running);
            world.is_emergency = kind == Kind::Emergency;
            kind
        };
        let key = self.world().key.clone();
        let _ = system::decrypt_secrets(self, &key).await;
        self.world().is_switching = false;
        if kind != Kind::Good && kind != Kind::Offline && kind != Kind::Panics
            || self.world().random.random()
        {
            self.finish(End::Daemon);
        }
        Ok(())
    }

    /// Runs the watch as a unit whose failure reboots the machine.
    async fn watch(self) {
        let result = system::watch(&self, LIMIT).await;
        self.world().is_watching = false;
        if result.is_err() {
            self.world().check_watch();
            self.reboot();
        }
    }
}

#[expect(clippy::unused_async_trait_impl, reason = "the trait has asynchronous functions")]
impl Machine for Simulated {
    async fn pipe(
        &self,
        program: &str,
        arguments: &[&str],
        input: impl AsyncRead,
    ) -> Result<String> {
        self.call(format!("{program} {}", arguments.join(" "))).await;
        let (system, name) = program.split_once("/bin/").unwrap_or(("", program));
        match (name, arguments) {
            ("readlink", ["--canonicalize-missing", links @ ..]) => {
                let world = self.world();
                Ok(links.iter().map(|it| world.resolve(it)).collect::<Vec<_>>().join("\n"))
            }
            ("bootctl", ["list", "--json=short"]) => self.world().print_entries(),
            ("nix-store", ["--check-validity", path]) => {
                anyhow::ensure!(self.world().store.contains(*path), "it is not valid");
                Ok(String::new())
            }
            ("nix-store", ["--realise", ..]) => {
                anyhow::ensure!(self.world().is_online(), "the cache is unavailable");
                Ok(String::new())
            }
            ("nix-store", ["--import"]) => {
                let mut path = String::new();
                Box::pin(input).read_to_string(&mut path).await?;
                self.world().store.insert(path);
                Ok(String::new())
            }
            ("nix-env", ["--profile", _, "--set", path]) => {
                let mut world = self.world();
                assert!(world.store.contains(*path), "the profile has a system without files");
                (*path).clone_into(&mut world.profile);
                Ok(String::new())
            }
            ("switch-to-configuration", ["check"]) => {
                let world = self.world();
                let fits = world.kept(system).inhibitor == world.kept(&world.running).inhibitor;
                anyhow::ensure!(fits, "a switch inhibitor has changed");
                Ok(String::new())
            }
            ("switch-to-configuration", ["boot"]) => {
                self.world().install(system);
                Ok(String::new())
            }
            ("systemctl", ["start", "--no-block", "locket-connected"]) => {
                // It continues if it runs already.
                if !std::mem::replace(&mut self.world().is_watching, true) {
                    let boot = self.clone();
                    spawn_local(async move { boot.watch().await });
                }
                Ok(String::new())
            }
            ("systemd-run", [.., program, "switch"]) => {
                assert!(!self.world().is_switching, "two switches run at the same time");
                self.world().is_switching = true;
                let system = program.split_once("/bin/").expect("a program").0.to_owned();
                let boot = self.clone();
                // It continues if its caller ends.
                spawn_local(async move { boot.switch(&system).await }).await??;
                Ok(String::new())
            }
            ("systemctl", ["show", ..]) => {
                Ok(if self.world().is_switching { "active" } else { "inactive" }.into())
            }
            ("systemctl", ["reboot"]) => {
                self.reboot();
                Ok(String::new())
            }
            ("systemctl", ["list-units", ..]) | ("journalctl", _) => Ok(String::new()),
            ("loginctl", ["list-sessions", ..]) => {
                let world = self.world();
                anyhow::ensure!(!world.is_emergency, "there is no logind");
                let user = world.session.map(|_| r#",{"session":"7","class":"user"}"#);
                let user = user.unwrap_or_default();
                Ok(format!(r#"[{{"session":"1","class":"manager","seat":null}}{user}]"#))
            }
            ("loginctl", ["show-session", .., "7"]) => {
                Ok(self.world().session.unwrap_or("closing").into())
            }
            _ => panic!("{program} {arguments:?}"),
        }
    }

    async fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        let mut world = self.world();
        let files = if path.starts_with("/run") { &mut world.memory } else { &mut world.disk };
        Ok(files.get(path).cloned())
    }

    async fn write(&self, path: &Path, contents: Option<&[u8]>) -> io::Result<()> {
        self.call(format!("write {}", path.display())).await;
        let mut world = self.world();
        let files = if path.starts_with("/run") { &mut world.memory } else { &mut world.disk };
        match contents {
            Some(contents) => drop(files.insert(path.into(), contents.into())),
            None => drop(files.remove(path)),
        }
        Ok(())
    }

    async fn connect(&self, _: &Path) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
        Err::<tokio::io::DuplexStream, _>(io::ErrorKind::Unsupported.into())
    }
}

/// A log with an archive for each system, whose contents are its path.
struct Archives(BTreeMap<Digest, String>);

#[expect(clippy::unused_async_trait_impl, reason = "the trait has asynchronous functions")]
impl Log for Archives {
    async fn read(&self, _: &[Key], _: Option<Position>) -> Page {
        pending().await
    }

    async fn append(&self, _: Batch) -> Result<Position, AppendError> {
        pending().await
    }

    async fn store(&self, _: impl AsyncRead + Send) -> io::Result<Digest> {
        pending().await
    }

    async fn load(&self, digest: Digest) -> Option<impl AsyncRead + Send> {
        Some(io::Cursor::new(self.0.get(&digest)?.clone().into_bytes()))
    }
}

fn digest(path: &str) -> Digest {
    blake3::hash(path.as_bytes()).into()
}

fn declared(path: &str, key: &SecretKey) -> System {
    System {
        id: key.public(),
        path: path.into(),
        cached: vec!["/nix/store/cached".into()],
        archives: vec![Archive { path: path.into(), contents: digest(path) }],
        secrets: [("mail/relay".to_owned(), Encrypted::new(path.as_bytes(), key))].into(),
    }
}

fn system_at(number: usize) -> String {
    format!("/nix/store/{number}")
}

/// Lets a host with the system 0 live through a deployment of `deployed`, or else through random
/// ones with faults. Checks how it ends, and returns what has happened.
async fn live(
    mut random: StdRng,
    systems: BTreeMap<String, Kept>,
    deployed: Option<usize>,
) -> Vec<String> {
    let paths = systems.keys().cloned().collect::<Vec<_>>();
    let first = paths[0].clone();
    let key = SecretKey::from_bytes(&[7; 32]);
    let world = World {
        systems,
        key: key.clone(),
        store: [first.clone()].into(),
        profile: first.clone(),
        entries: vec![Entry { system: first.clone(), left: None }],
        disk: BTreeMap::new(),
        running: first.clone(),
        booted: first.clone(),
        memory: BTreeMap::new(),
        is_switching: false,
        is_watching: false,
        is_emergency: false,
        connected: None,
        has_network: true,
        session: None,
        login: Instant::now(),
        calls: None,
        crashes: false,
        log: Vec::new(),
        random: StdRng::seed_from_u64(random.random()),
    };
    let world = Arc::new(Mutex::new(world));
    let log = Arc::new(Archives(paths.iter().map(|it| (digest(it), it.clone())).collect()));
    let (configuration, configurations) = watch::channel((0, first));
    let outcomes = Arc::new(Mutex::new(BTreeMap::new()));

    let host = {
        let (world, outcomes, key) = (world.clone(), outcomes.clone(), key.clone());
        async move {
            loop {
                let machine = Simulated { world: world.clone(), end: watch::Sender::new(None) };
                let is_counted = machine.world().boot();
                run(&machine, is_counted, &configurations, &log, &outcomes, &key).await;
            }
        }
    };
    let surroundings = async {
        let (deployments, faults) = if deployed.is_some() { (1, 1) } else { (6, 4) };
        for number in 1..=random.random_range(0..deployments).max(1) {
            let system = deployed.unwrap_or_else(|| random.random_range(0..paths.len()));
            configuration.send_replace((number, system_at(system)));
            for _ in 0..random.random_range(0..faults) {
                let wait = [5, 60, 900][random.random_range(0..3)];
                sleep(Duration::from_secs(random.random_range(0..wait))).await;
                let mut world = world.lock().expect("no panic");
                match random.random_range(0..4) {
                    0 => {
                        world.calls = Some(random.random_range(1..60));
                        world.crashes = random.random();
                    }
                    1 => world.has_network ^= true,
                    2 if !world.is_emergency => {
                        world.session = Some(["active", "online"][random.random_range(0..2)]);
                        world.login = Instant::now();
                    }
                    _ => world.session = world.session.map(|_| "closing"),
                }
            }
        }
        // From here on, nothing disturbs the host.
        {
            let mut world = world.lock().expect("no panic");
            (world.has_network, world.calls) = (true, None);
            world.session = world.session.map(|_| "closing");
        }
        sleep(Duration::from_hours(2)).await;
    };
    select! { () = host => {}, () = surroundings => {} }

    let world = world.lock().expect("no panic");
    let (number, wanted) = &*configuration.borrow();
    let outcome = outcomes.lock().expect("no panic").remove(number);
    check(&world, *number, wanted, outcome.as_ref());
    world.log.clone()
}

/// Checks that the host works, and that the outcome for the last configuration is true.
fn check(world: &World, number: u64, wanted: &str, outcome: Option<&Outcome>) {
    let context =
        || format!("{number} {wanted} {outcome:?} {:#?}\n{:#?}", world.systems, world.log);
    let runs = world.kept(&world.running);
    // Only a boot shows that a kernel panics.
    let works = matches!(runs.kind, Kind::Good | Kind::Panics);
    assert!(works, "the host ends on a system that does not work: {}", context());
    match outcome {
        Some(Outcome::Switched) => {
            assert_eq!(world.running, wanted, "{}", context());
            assert_eq!(world.profile, wanted, "{}", context());
            assert!(world.entries.iter().any(|it| it.system == wanted), "{}", context());
            let booted = world.kept(&world.booted);
            let parts = (runs.kernel, runs.inhibitor);
            assert_eq!(parts, (booted.kernel, booted.inhibitor), "{}", context());
            // The first system has started before the host received its secrets.
            let secret = world.memory.get(Path::new("/run/secrets/mail/relay"));
            assert!(
                wanted == system_at(0) || secret.is_some_and(|it| it == wanted.as_bytes()),
                "{}",
                context()
            );
        }
        Some(Outcome::CameBack(_)) => {
            assert_ne!(world.running, wanted, "{}", context());
            assert!(world.has_failed(wanted), "{}", context());
        }
        Some(Outcome::Failed(_)) => assert_ne!(world.running, wanted, "{}", context()),
        _ => panic!("the host has not published an outcome: {}", context()),
    }
}

/// Runs a host from a boot to its end.
async fn run(
    machine: &Simulated,
    is_counted: bool,
    configurations: &watch::Receiver<(u64, String)>,
    log: &Arc<Archives>,
    outcomes: &Arc<Mutex<BTreeMap<u64, Outcome>>>,
    key: &SecretKey,
) {
    let mut units = JoinSet::new();
    let kind = {
        let world = machine.world();
        world.kept(&world.booted).kind
    };
    if is_counted {
        let machine = machine.clone();
        units.spawn_local(async move {
            machine.world().is_watching = true;
            // Its own release does not start either.
            if kind == Kind::Broken {
                return machine.finish(End::Reboot);
            }
            if system::watch(&machine, LIMIT).await.is_err() {
                machine.world().check_watch();
                return machine.reboot();
            }
            let mut world = machine.world();
            world.is_watching = false;
            let booted = world.booted.clone();
            for entry in world.entries.iter_mut().filter(|entry| entry.system == booted) {
                entry.left = None;
            }
        });
    }
    let (secrets, of_locket) = (machine.clone(), key.clone());
    units.spawn_local(async move { drop(system::decrypt_secrets(&secrets, &of_locket).await) });
    let mut ended = machine.end.subscribe();
    loop {
        let runs = {
            let world = machine.world();
            let kind = world.kept(&world.running).kind;
            !world.is_emergency && kind != Kind::Broken && kind != Kind::NoLog
        };
        let daemon = async {
            if !runs {
                pending::<()>().await;
            }
            tokio::join!(
                mark_connected(machine),
                follow(machine, configurations.clone(), log, outcomes, key)
            );
        };
        let end = select! {
            () = daemon => unreachable!("the daemon does not end"),
            end = ended.wait_for(Option::is_some) => end.expect("the machine has the sender").to_owned(),
        };
        if end != Some(End::Daemon) {
            // It takes a while until the machine is off.
            return;
        }
        machine.end.send_replace(None);
        machine.world().memory.remove(Path::new(system::CONNECTED));
        sleep(Duration::from_secs(1)).await;
    }
}

async fn mark_connected(machine: &Simulated) {
    loop {
        if machine.world().is_online() {
            machine.world().connected = Some(Instant::now());
            drop(machine.write(Path::new(system::CONNECTED), Some(b"")).await);
        }
        sleep(Duration::from_secs(10)).await;
    }
}

async fn follow(
    machine: &Simulated,
    mut configurations: watch::Receiver<(u64, String)>,
    log: &Arc<Archives>,
    outcomes: &Mutex<BTreeMap<u64, Outcome>>,
    key: &SecretKey,
) {
    loop {
        let (number, path) = configurations.borrow_and_update().clone();
        let report = async |outcome: Outcome| {
            // The log is unavailable without a network.
            while !machine.world().is_online() {
                sleep(Duration::from_secs(1)).await;
            }
            if outcome == Outcome::Switched {
                assert_eq!(machine.world().running, path, "the outcome is wrong");
            }
            machine.world().log.push(format!("{number} {path} {outcome:?}"));
            outcomes.lock().expect("no panic").insert(number, outcome);
        };
        let system = declared(&path, key);
        let changed = select! {
            () = system::switch(machine, &system, &**log, report) => configurations.changed().await,
            changed = async { configurations.clone().changed().await } => changed,
        };
        if changed.is_err() {
            pending::<()>().await;
        }
    }
}

fn simulate(seed: u64, life: impl AsyncFnOnce(StdRng) -> Vec<String>) -> Vec<String> {
    println!("SEED={seed}");
    let runtime = Builder::new_current_thread().enable_time().start_paused(true).build();
    let tasks = LocalSet::new();
    let life = tasks.run_until(life(StdRng::seed_from_u64(seed)));
    runtime.expect("a runtime").block_on(life)
}

// r[host.switch] r[host.connected]
#[test]
fn a_host_ends_on_a_system_that_works() {
    let number = |name: &str| env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
    let start = number("SEED").unwrap_or_else(rand::random);
    let seeds = number("SEEDS").unwrap_or(if number("SEED").is_some() { 1 } else { 300 });
    for seed in (0..seeds).map(|n| start.wrapping_add(n)) {
        let life = simulate(seed, async |mut random| {
            let kinds = [Kind::Offline, Kind::Panics, Kind::Emergency, Kind::Broken, Kind::NoLog];
            let systems = (0..5).map(|number| {
                let kind = kinds[random.random_range(0..kinds.len())];
                let is_good = number == 0 || random.random_ratio(2, 3);
                let kind = if is_good { Kind::Good } else { kind };
                let (kernel, inhibitor) = (random.random_range(0..2), random.random_range(0..2));
                (system_at(number), Kept { kind, kernel, inhibitor })
            });
            let systems = systems.collect();
            live(random, systems, None).await
        });
        if number("SEED").is_some() {
            println!("{}", life.join("\n"));
        }
    }
}

// r[host.connected]
#[test]
fn a_release_that_cannot_open_the_log_is_replaced() {
    for seed in 0..20 {
        let life = simulate(seed, async |random| {
            let kept = |kind| Kept { kind, kernel: 0, inhibitor: 0 };
            let systems = [(system_at(0), kept(Kind::Good)), (system_at(1), kept(Kind::NoLog))];
            live(random, systems.into(), Some(1)).await
        });
        let boots = life.iter().filter(|line| line.starts_with("boot /")).collect::<Vec<_>>();
        let expected =
            ["boot /nix/store/0 false", "boot /nix/store/1 true", "boot /nix/store/0 false"];
        assert_eq!(boots, expected);
        let outcome = life.iter().rfind(|line| line.starts_with("1 ")).expect("an outcome");
        assert!(outcome.contains("CameBack"), "{outcome}");
    }
}
