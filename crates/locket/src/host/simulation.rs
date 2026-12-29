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
/// A file of `switch-to-configuration` with the units that it has yet to start.
const START_LIST: &str = "/run/nixos/start-list";

/// What happens to a machine with a system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Good,
    /// It has no network.
    Offline,
    /// It has no network after a switch, and has one after a boot.
    Unplugged,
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

/// A generation of a profile.
#[derive(Clone, Debug)]
struct Generation {
    system: String,
    /// The number of the generation in its profile, which is the version of its boot entry.
    number: usize,
    /// Whether the profile is the one below `system-profiles`.
    is_other: bool,
}

/// A file in `loader/entries`, with the attempts that it has left.
#[derive(Clone, Debug)]
struct Entry {
    system: String,
    version: usize,
    left: Option<u32>,
}

#[expect(clippy::struct_excessive_bools, reason = "each is a fact of its own")]
struct World {
    random: StdRng,
    systems: BTreeMap<String, Kept>,
    key: SecretKey,
    // The disk.
    store: BTreeSet<String>,
    generations: BTreeMap<usize, Generation>,
    entries: BTreeMap<usize, Entry>,
    /// The entry that `loader.conf` names.
    loader: Option<usize>,
    /// Whether `loader.tmp` exists.
    has_leftover: bool,
    /// The entry that the user prefers, and whether this has ever changed.
    chosen: Option<usize>,
    has_chosen: bool,
    disk: BTreeMap<PathBuf, Vec<u8>>,
    /// The number of the configuration that the host has received.
    number: u64,
    // The memory.
    running: String,
    booted: String,
    entry: usize,
    memory: BTreeMap<PathBuf, Vec<u8>>,
    /// Whether the unit `locket-secrets` is active.
    has_secrets: bool,
    /// Whether the services that need `locket-secrets` are active.
    has_services: bool,
    /// Whether the boot has reached `multi-user.target`.
    has_booted: bool,
    /// Whether a switch has ended after the activation and before it had started all units.
    is_half: bool,
    is_switching: bool,
    /// Whether the unit of the switch is stopped before its end.
    is_stopped: bool,
    is_watching: bool,
    is_emergency: bool,
    /// The last time at which the daemon was connected.
    connected: Option<Instant>,
    // The surroundings.
    has_network: bool,
    /// Whether a check of the user or another switch prevents each switch.
    is_refused: bool,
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
        self.has_network
            && match self.kept(&self.running).kind {
                Kind::Offline => false,
                Kind::Unplugged => self.booted == self.running,
                _ => true,
            }
    }

    /// Adds a generation, unless the last one of the profile has the same system.
    fn set_profile(&mut self, is_other: bool, system: &str) {
        let last = self.generations.values().rfind(|it| it.is_other == is_other);
        if last.is_none_or(|last| last.system != system) {
            let number = last.map_or(1, |last| last.number + 1);
            let id = self.generations.keys().last().map_or(0, |last| last + 1);
            self.generations.insert(id, Generation { system: system.into(), number, is_other });
        }
    }

    /// Writes the boot entries of the generations, and removes all others.
    fn write_entries(&mut self, system: &str) {
        assert!(!self.has_failed(system), "a system that has failed is started again");
        self.entries.retain(|id, _| self.generations.contains_key(id));
        for (id, Generation { system, number, .. }) in &self.generations {
            let entry = Entry { system: system.clone(), version: *number, left: Some(3) };
            self.entries.entry(*id).or_insert(entry);
        }
    }

    // r[host.switch]
    fn has_failed(&self, system: &str) -> bool {
        self.booted != system
            && self.entries.values().any(|entry| entry.system == system && entry.left == Some(0))
    }

    /// Removes the generations and the systems that nothing uses.
    fn collect_garbage(&mut self) {
        let last = |is_other| self.generations.iter().rfind(|(_, it)| it.is_other == is_other);
        let kept = [last(false), last(true)].into_iter().flatten().map(|(id, _)| *id);
        // Nobody removes the system that they prefer.
        let kept = kept.chain(self.chosen).collect::<BTreeSet<_>>();
        self.generations.retain(|id, _| kept.contains(id));
        let used = self.generations.values().map(|generation| &generation.system);
        let used = used.chain([&self.running, &self.booted]).collect::<BTreeSet<_>>();
        self.store.retain(|system| used.contains(system));
        self.log.push("collect garbage".into());
    }

    /// Returns the entry that systemd-boot starts next.
    fn next_entry(&self) -> usize {
        let is_good = |id: &usize| self.entries.get(id).is_some_and(|it| it.left != Some(0));
        let named = [self.chosen, self.loader].into_iter().flatten().find(is_good);
        let newest = || self.entries.iter().max_by_key(|(id, it)| (is_good(id), it.version));
        named.or_else(|| newest().map(|(id, _)| *id)).expect("an entry")
    }

    /// Returns the default of `bootctl`, which ignores that an entry has no attempt left.
    fn default_entry(&self) -> usize {
        let mut named = [self.chosen, self.loader].into_iter().flatten();
        let named = named.find(|id| self.entries.contains_key(id));
        named.unwrap_or_else(|| self.next_entry())
    }

    /// Starts the system that systemd-boot chooses, and returns whether the boot is counted.
    fn boot(&mut self) -> bool {
        for _ in 0..20 {
            self.entry = self.next_entry();
            let entry = self.entries.get_mut(&self.entry).expect("the entry");
            let is_counted = entry.left.is_some();
            entry.left = entry.left.map(|left| left.saturating_sub(1));
            self.booted.clone_from(&entry.system);
            self.log.push(format!("boot {} {is_counted}", self.booted));
            let has_system = self.store.contains(&self.booted);
            if has_system && self.systems[&self.booted].kind != Kind::Panics {
                self.running.clone_from(&self.booted);
                self.memory.clear();
                (self.is_switching, self.is_watching) = (false, false);
                (self.has_secrets, self.has_services) = (false, false);
                (self.has_booted, self.is_half) = (false, false);
                self.is_emergency = self.kept(&self.running).kind == Kind::Emergency;
                (self.session, self.connected) = (None, None);
                return is_counted;
            }
        }
        panic!("no system of the host starts: {:#?}", self.log);
    }

    /// Lets something happen that the host has not caused.
    fn disturb(&mut self, random: &mut StdRng) {
        match random.random_range(0..8) {
            0 => {
                self.calls = Some(random.random_range(1..60));
                self.crashes = random.random();
            }
            1 => self.has_network ^= true,
            2 if !self.is_emergency => {
                self.session = Some(["active", "online"][random.random_range(0..2)]);
                self.login = Instant::now();
            }
            3 => self.is_stopped = true,
            4 => self.is_refused ^= true,
            5 => self.collect_garbage(),
            6 => {
                // Nobody prefers a system that is gone.
                let entries = self.entries.iter();
                let entries = entries.filter(|(_, entry)| self.store.contains(&entry.system));
                let entries = entries.map(|(id, _)| *id).collect::<Vec<_>>();
                let chosen = entries.get(random.random_range(0..2 * self.entries.len()));
                self.log.push(format!("the user prefers {chosen:?}"));
                (self.chosen, self.has_chosen) = (chosen.copied(), true);
            }
            _ => self.session = self.session.map(|_| "closing"),
        }
    }

    // r[host.connected]
    /// Checks that the watch has a reason to reboot the host.
    fn check_watch(&self) {
        let has_booted = |entry: &Entry| entry.system == self.running && entry.left.is_none();
        let is_known = self.booted == self.running && self.entries.values().any(has_booted);
        assert!(!is_known || self.is_emergency, "a system that has booted before is given up");
        // The watch ignores a connection within the first 30 s after a switch, and can overlook one
        // that begins while it decides.
        let recently = Duration::from_secs(2)..Duration::from_mins(9);
        let is_connected = self.connected.is_some_and(|at| recently.contains(&at.elapsed()));
        assert!(!is_connected, "a host that is connected is rebooted: {:#?}", self.log);
    }

    fn print_entries(&self) -> Result<String> {
        if self.is_emergency {
            bail!("`/boot` is not mounted");
        }
        let default = self.default_entry();
        let entries = self.entries.iter().map(|(id, Entry { system, left, .. })| {
            serde_json::json!({
                "id": id.to_string(), "type": "type1", "triesLeft": left,
                "isDefault": *id == default,
                "options": format!("init={system}/init loglevel=4"),
            })
        });
        // The entry of the running boot, whose file has been removed.
        let loader = serde_json::json!({
            "id": "old.conf", "type": "loader", "triesLeft": null, "isDefault": false,
        });
        Ok(serde_json::Value::from_iter(entries.chain([loader])).to_string())
    }

    fn resolve(&self, link: &str) -> String {
        let generations = self.generations.values();
        let profile = generations.rev().find(|it| !it.is_other).expect("a generation");
        let of_store;
        let (system, part) = match link.trim_start_matches('/').split('/').collect::<Vec<_>>()[..] {
            ["run", "current-system", ref part @ ..] => (&self.running, part.first().copied()),
            ["run", "booted-system", ref part @ ..] => (&self.booted, part.first().copied()),
            [_, _, _, _, "system", ref part @ ..] => (&profile.system, part.first().copied()),
            ["nix", "store", number, ref part @ ..] => {
                of_store = format!("/nix/store/{number}");
                (&of_store, part.first().copied())
            }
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

    /// Runs the installer of the boot loader, which writes `loader.conf` last.
    async fn install(&self, system: &str) -> Result<()> {
        self.call(format!("  writes the entries for {system}")).await;
        self.world().write_entries(system);
        self.call("  writes `loader.tmp`".into()).await;
        if std::mem::replace(&mut self.world().has_leftover, true) {
            bail!("`loader.tmp` exists");
        }
        self.call("  writes `loader.conf`".into()).await;
        let mut world = self.world();
        world.has_leftover = false;
        let generations = world.generations.iter();
        let generations =
            generations.filter(|(id, it)| it.system == system && world.entries.contains_key(id));
        let default = generations.max_by_key(|(version, it)| (it.is_other, **version));
        let default = default.map(|(version, _)| *version);
        world.loader = default.filter(|version| world.entries[version].left != Some(0));
        Ok(())
    }

    /// Runs `switch-to-configuration`, also if the daemon ends in the meantime.
    async fn activate(&self, system: &str, action: &str) -> Result<()> {
        if self.world().is_refused {
            bail!("a check before the switch has failed");
        }
        if action == "boot" {
            return self.install(system).await;
        }
        // The switch starts each target that is active now.
        let starts_target = self.world().has_booted;
        let seconds = [60, 60, 60, 1500][self.world().random.random_range(0..4)];
        let seconds = self.world().random.random_range(1..seconds);
        self.wait(seconds).await?;
        self.call(format!("  activates {system}")).await;
        let kind = {
            let mut world = self.world();
            let kind = world.kept(system).kind;
            if world.random.random_ratio(1, 10) && kind == Kind::Good {
                bail!("a unit prevents the switch");
            }
            system.clone_into(&mut world.running);
            world.is_emergency = kind == Kind::Emergency;
            if world.is_emergency {
                world.session = None;
            }
            world.memory.entry(START_LIST.into()).or_default();
            world.is_half = true;
            world.has_secrets = false;
            kind
        };
        let result = self.wait(30).await;
        if result.is_err() && self.world().random.random() {
            // What stops the switch can stop the daemon too.
            self.finish(End::Daemon);
        }
        result?;
        self.start_secrets().await;
        if starts_target {
            self.start_target();
        }
        self.world().memory.remove(Path::new(START_LIST));
        self.world().is_half = false;
        if matches!(kind, Kind::Emergency | Kind::Broken | Kind::NoLog)
            || self.world().random.random()
        {
            self.finish(End::Daemon);
        }
        Ok(())
    }

    /// Waits, and fails if the unit of the switch is stopped.
    async fn wait(&self, seconds: u64) -> Result<()> {
        for _ in 0..seconds {
            sleep(Duration::from_secs(1)).await;
            if self.is_over() {
                pending::<()>().await;
            }
            if std::mem::take(&mut self.world().is_stopped) {
                bail!("the switch is stopped");
            }
        }
        Ok(())
    }

    /// Starts the unit `locket-secrets`, unless it is active.
    async fn start_secrets(&self) {
        if !self.world().has_secrets {
            let key = self.world().key.clone();
            let has_secrets =
                system::decrypt_secrets(self, &key, "/run/current-system").await.is_ok();
            self.world().has_secrets = has_secrets;
        }
    }

    /// Starts the units that are not active, at a boot and in a switch.
    fn start_target(&self) {
        let mut world = self.world();
        world.has_services = world.has_secrets;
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
        match (program, arguments) {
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
            ("nix-env", ["--profile", profile, "--set", path]) => {
                let mut world = self.world();
                anyhow::ensure!(world.store.contains(*path), "it is not valid");
                world.set_profile(profile.contains("/system-profiles/"), path);
                Ok(String::new())
            }
            ("mkdir", _) => Ok(String::new()),
            ("bootctl", ["--print-esp-path"]) => Ok("/boot".into()),
            ("rm", ["--force", "/boot/loader/loader.tmp"]) => {
                self.world().has_leftover = false;
                Ok(String::new())
            }
            ("rm", ["--force", path]) => {
                self.world().memory.remove(Path::new(path));
                Ok(String::new())
            }
            (program, ["boot"]) => {
                let system = program.split_once("/bin/").expect("a program").0;
                Box::pin(self.activate(system, "boot")).await?;
                Ok(String::new())
            }
            ("systemctl", ["is-active", "default.target"]) => {
                anyhow::ensure!(self.world().has_booted, "inactive");
                Ok(String::new())
            }
            ("systemctl", ["is-active", "locket-secrets"]) => {
                anyhow::ensure!(self.world().has_secrets, "inactive");
                Ok(String::new())
            }
            ("systemd-run", [.., program, action]) => {
                assert!(!self.world().is_switching, "two switches run at the same time");
                (self.world().is_switching, self.world().is_stopped) = (true, false);
                let action = (*action).to_owned();
                let post = " start --no-block multi-user.target default.target";
                let starts_targets = arguments.iter().any(|it| it.ends_with(post));
                assert!(arguments.contains(&"--property=Wants=locket-connected.service"));
                // It continues if it runs already.
                if !std::mem::replace(&mut self.world().is_watching, true) {
                    let boot = self.clone();
                    spawn_local(async move { boot.watch().await });
                }
                let system = program.split_once("/bin/").expect("a program").0.to_owned();
                let boot = self.clone();
                // It continues if its caller ends.
                let switch = async move {
                    let result = boot.activate(&system, &action).await;
                    boot.world().is_switching = false;
                    if starts_targets {
                        boot.start_target();
                    }
                    result
                };
                spawn_local(switch).await??;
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

    async fn write(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        self.call(format!("write {}", path.display())).await;
        let mut world = self.world();
        let files = if path.starts_with("/run") { &mut world.memory } else { &mut world.disk };
        files.insert(path.into(), contents.into());
        Ok(())
    }

    async fn connect(&self, _: &str) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
        Err::<tokio::io::DuplexStream, _>(io::ErrorKind::Unsupported.into())
    }
}

/// A log with an archive for each system, whose contents are its path.
#[derive(Clone)]
struct Archives(BTreeMap<Digest, String>);

#[expect(clippy::unused_async_trait_impl, reason = "the trait has asynchronous functions")]
impl Log for Archives {
    fn ordered(&self) -> Self {
        self.clone()
    }

    async fn read(&self, _: &[Key], _: Option<Position>) -> Page {
        pending().await
    }

    async fn append(&self, _: Batch) -> Result<Position, AppendError> {
        pending().await
    }

    async fn store(&self, _: impl AsyncRead + Send) -> io::Result<Digest> {
        pending().await
    }

    async fn load(&self, digest: Digest, _: u64) -> Option<impl AsyncRead + Send> {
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

/// Lets a host with the system 0 live through deployments of `deployed`, or else through random
/// ones with faults. Checks how it ends, and returns what has happened.
async fn live(
    mut random: StdRng,
    systems: BTreeMap<String, Kept>,
    deployed: &[usize],
) -> Vec<String> {
    let paths = systems.keys().cloned().collect::<Vec<_>>();
    let first = paths[0].clone();
    let key = SecretKey::from_bytes(&[7; 32]);
    let world = World {
        systems,
        key: key.clone(),
        store: [first.clone()].into(),
        generations: [(0, Generation { system: first.clone(), number: 1, is_other: false })].into(),
        entries: [(0, Entry { system: first.clone(), version: 1, left: None })].into(),
        loader: Some(0),
        has_leftover: false,
        chosen: None,
        has_chosen: false,
        disk: BTreeMap::new(),
        number: 0,
        running: first.clone(),
        booted: first.clone(),
        entry: 0,
        memory: BTreeMap::new(),
        has_secrets: false,
        has_services: false,
        has_booted: false,
        is_half: false,
        is_stopped: false,
        is_switching: false,
        is_watching: false,
        is_emergency: false,
        connected: None,
        has_network: true,
        is_refused: false,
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
        for (number, system) in (1..).zip(deployed) {
            configuration.send_replace((number, system_at(*system)));
            sleep(Duration::from_hours(1)).await;
        }
        let deployments = if deployed.is_empty() { random.random_range(1..6) } else { 0 };
        for number in 1..=deployments {
            let system = random.random_range(0..paths.len());
            configuration.send_replace((number, system_at(system)));
            for _ in 0..random.random_range(0..4) {
                let wait = [5, 60, 900][random.random_range(0..3)];
                sleep(Duration::from_secs(random.random_range(0..wait))).await;
                let mut world = world.lock().expect("no panic");
                world.disturb(&mut random);
            }
        }
        // From here on, nothing disturbs the host.
        let boots = |world: &World| world.log.iter().filter(|it| it.starts_with("boot /")).count();
        let before = {
            let mut world = world.lock().expect("no panic");
            (world.has_network, world.calls) = (true, None);
            world.session = world.session.map(|_| "closing");
            boots(&world)
        };
        sleep(Duration::from_hours(4)).await;
        let world = world.lock().expect("no panic");
        let boots = boots(&world) - before;
        assert!(boots < 12, "the host reboots without end: {boots} {:#?}", world.log);
    };
    // The order is always the same, so that a seed has one result.
    select! { biased; () = host => {}, () = surroundings => {} }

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
    let (is_half, has_list) = (world.is_half, world.memory.contains_key(Path::new(START_LIST)));
    // After a switch that is stopped, the daemon of the previous system continues. If the daemon
    // then ends too, only the next boot finds out that the release does not start.
    if is_half && matches!(runs.kind, Kind::Broken | Kind::NoLog) {
        return;
    }
    // Only a boot shows that a kernel panics.
    let works = matches!(runs.kind, Kind::Good | Kind::Panics | Kind::Unplugged);
    let works = works && world.is_online() || is_half;
    let next = &world.entries[&world.next_entry()].system;
    let is_default = world.entries[&world.default_entry()].system == wanted;
    assert!(works, "the host ends on a system that does not work: {}", context());
    match outcome {
        Some(Outcome::Switched) => {
            assert_eq!(world.running, wanted, "{}", context());
            let is_next = next == wanted || world.has_chosen;
            assert!(is_next, "the next boot starts another system: {}", context());
            assert!(!is_half && !has_list, "the switch has not ended: {}", context());
            let booted = world.kept(&world.booted);
            let parts = (runs.kernel, runs.inhibitor);
            assert_eq!(parts, (booted.kernel, booted.inhibitor), "{}", context());
            let secret = world.memory.get(Path::new("/run/secrets/mail/relay"));
            let has_secret = secret.is_some_and(|it| it == wanted.as_bytes());
            assert!(has_secret, "the system has no secrets: {}", context());
            assert!(world.has_services, "the services have not started: {}", context());
        }
        Some(Outcome::CameBack(_)) => {
            assert_ne!(world.running, wanted, "{}", context());
            assert!(world.has_failed(wanted), "{}", context());
        }
        Some(Outcome::Failed(reason)) => {
            assert!(!reason.contains("loader.tmp"), "a file is left: {}", context());
            // `bootctl` ignores that the entry in `loader.conf` has failed, so the host writes the
            // file again, and publishes it if that fails.
            let is_next = next == wanted && is_default;
            let is_true = world.running != wanted || !is_next || world.has_chosen || has_list;
            // The switch that would start its services has failed.
            let is_true = is_true || !world.has_services;
            assert!(is_true, "the system runs: {}", context());
        }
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
            let booted = world.entry;
            if let Some(entry) = world.entries.get_mut(&booted) {
                entry.left = None;
            }
        });
    }
    let secrets = machine.clone();
    units.spawn_local(async move {
        secrets.start_secrets().await;
        secrets.start_target();
        let seconds = secrets.world().random.random_range(0..60);
        sleep(Duration::from_secs(seconds)).await;
        secrets.world().has_booted = true;
    });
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
            biased;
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
            drop(machine.write(Path::new(system::CONNECTED), b"").await);
            machine.world().connected = Some(Instant::now());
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
        // A configuration arrives over the network, and the log keeps it.
        while !machine.world().is_online() && machine.world().number != configurations.borrow().0 {
            sleep(Duration::from_secs(1)).await;
        }
        let (number, path) = configurations.borrow_and_update().clone();
        machine.world().number = number;
        let report = async |outcome: Outcome| {
            // The log is unavailable without a network.
            while !machine.world().is_online() {
                sleep(Duration::from_secs(1)).await;
            }
            if outcome == Outcome::Switched {
                assert_eq!(machine.world().running, path, "another system runs");
            }
            machine.world().log.push(format!("{number} {path} {outcome:?}"));
            outcomes.lock().expect("no panic").insert(number, outcome);
        };
        let system = declared(&path, key);
        let changed = select! {
            biased;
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
            let kinds = [
                Kind::Offline,
                Kind::Unplugged,
                Kind::Panics,
                Kind::Emergency,
                Kind::Broken,
                Kind::NoLog,
            ];
            let systems = (0..5).map(|number| {
                let kind = kinds[random.random_range(0..kinds.len())];
                let is_good = number == 0 || random.random_ratio(2, 3);
                let kind = if is_good { Kind::Good } else { kind };
                let (kernel, inhibitor) = (random.random_range(0..2), random.random_range(0..2));
                (system_at(number), Kept { kind, kernel, inhibitor })
            });
            let systems = systems.collect();
            live(random, systems, &[]).await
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
            live(random, systems.into(), &[1]).await
        });
        let boots = life.iter().filter_map(|line| line.strip_prefix("boot /nix/store/"));
        let boots = boots.filter_map(|line| line.split(' ').next()).collect::<Vec<_>>();
        assert_eq!(boots, ["0", "1", "1", "1", "0"]);
        let outcome = life.iter().rfind(|line| line.starts_with("1 ")).expect("an outcome");
        assert!(outcome.contains("CameBack"), "{outcome}");
    }
}

// r[host.connected]
#[test]
fn a_switch_that_breaks_the_network_ends_with_a_reboot() {
    for seed in 0..20 {
        let life = simulate(seed, async |random| {
            let kept = |kind, kernel| Kept { kind, kernel, inhibitor: 0 };
            let systems = [
                (system_at(0), kept(Kind::Good, 0)),
                (system_at(1), kept(Kind::Unplugged, 0)),
                (system_at(2), kept(Kind::Good, 1)),
            ];
            // The system 1 has booted successfully when the host switches to it again, and the
            // system 2 makes the host boot the system 0 before that.
            live(random, systems.into(), &[1, 2, 0, 1]).await
        });
        let outcome = life.iter().rfind(|line| line.starts_with("4 ")).expect("an outcome");
        assert!(outcome.contains("Switched"), "{outcome}");
    }
}
