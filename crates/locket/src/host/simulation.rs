//! The life of a host in a simulation: a machine whose disk survives and whose memory does not, and
//! faults from a seed.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    future::pending,
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Result, bail};
use futures::stream;
use locket_core::{
    self as core, App, AppName, AppendError, Archive, Author, Batch, Configuration, Declared,
    Digest, Encoded, Encrypted, Event, Failed, HostName, Key, Log, Outcome, Page, Position, Record,
    SecretKey, Signed, Step, Switched, System,
};
use locket_log::{Local, Store, storage};
use locket_runtime::{Runtime, World as AppWorld, begin};
use locket_switch::decide;
use rand::{RngExt, SeedableRng, rngs::StdRng};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncWrite},
    runtime::Builder,
    select,
    sync::watch,
    task::{JoinSet, LocalSet, spawn_local},
    time::{Instant, sleep},
};
use tokio_util::io::StreamReader;

use super::{machine::Machine, system};
use crate::diff::{self, Nothing};

const LIMIT: Duration = Duration::from_secs(600);

/// The time for which the daemon can note an answer after the network has broken: `Net::online` looks
/// for one every second.
const ANSWER: Duration = Duration::from_secs(1);

/// A file of `switch-to-configuration` with the units that it has yet to start.
const START_LIST: &str = "/run/nixos/start-list";

/// The secrets that each system declares.
const DECLARED: &str = r#"{ "mail/relay": { "owner": "stalwart", "generated": 1 } }"#;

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
    /// Whether the host serves the log, from its own disk.
    has_log: bool,
}

/// A machine in a boot. The machine of an earlier boot does nothing any more.
#[derive(Clone)]
struct Simulated {
    world: Arc<Mutex<World>>,
    end: watch::Sender<Option<End>>,
}

impl World {
    /// Returns a machine that has only the system `first`.
    fn new(
        first: &str,
        systems: BTreeMap<String, Kept>,
        key: SecretKey,
        has_log: bool,
        random: StdRng,
    ) -> Self {
        Self {
            systems,
            key,
            store: [first.into()].into(),
            generations: [(0, Generation { system: first.into(), number: 1, is_other: false })]
                .into(),
            entries: [(0, Entry { system: first.into(), version: 1, left: None })].into(),
            loader: Some(0),
            has_leftover: false,
            chosen: None,
            has_chosen: false,
            disk: BTreeMap::new(),
            number: 0,
            running: first.into(),
            booted: first.into(),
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
            has_log,
            random,
        }
    }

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
        // The entry that they prefer can be older than each generation of its system.
        let chosen = self.chosen.and_then(|id| self.entries.get(&id)).map(|entry| &entry.system);
        let used = used.chain([&self.running, &self.booted]).chain(chosen);
        let used = used.collect::<BTreeSet<_>>();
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

    fn print_secrets(&self) -> String {
        let files = self.memory.keys().filter(|file| file.starts_with("/run/secrets"));
        files.map(|file| file.to_string_lossy()).collect::<Vec<_>>().join("\n")
    }

    fn print_entries(&self) -> Result<String> {
        if self.is_emergency {
            bail!("`/boot` is not mounted");
        }
        let default = self.default_entry();
        let entries = self.entries.iter().map(|(id, Entry { system, left, .. })| {
            serde_json::json!({
                "id": id.to_string(), "type": "type1", "triesLeft": left,
                "path": format!("/boot/loader/entries/{id}+"),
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
        let seconds = [0, 30][self.world().random.random_range(0..2)];
        let result = self.wait(seconds).await;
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
    fn is_mac(&self) -> bool {
        false
    }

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
                // Nix makes a path valid before the end of its archive.
                let read = Box::pin(input).read_to_string(&mut path).await;
                read.expect("the archive is complete");
                self.world().store.insert(path);
                Ok(String::new())
            }
            ("nix-env", ["--profile", profile, "--set", path]) => {
                let mut world = self.world();
                anyhow::ensure!(world.store.contains(*path), "it is not valid");
                world.set_profile(profile.contains("/system-profiles/"), path);
                Ok(String::new())
            }
            ("mv", [from, to]) => {
                assert_eq!(*from, format!("{to}+"), "an entry loses its limit");
                let id = to.rsplit('/').next().expect("a name").parse::<usize>()?;
                self.world().entries.get_mut(&id).expect("an entry").left = None;
                Ok(String::new())
            }
            ("find", ["/run/secrets", ..]) => Ok(self.world().print_secrets()),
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
        if path.starts_with("/nix/store") {
            return Ok(Some(DECLARED.into()));
        }
        let mut world = self.world();
        let files = if path.starts_with("/run") { &mut world.memory } else { &mut world.disk };
        Ok(files.get(path).cloned())
    }

    async fn write(&self, path: &Path, contents: &[u8], _: Option<&str>) -> io::Result<()> {
        self.call(format!("write {}", path.display())).await;
        let mut world = self.world();
        let files = if path.starts_with("/run") { &mut world.memory } else { &mut world.disk };
        files.insert(path.into(), contents.into());
        Ok(())
    }

    fn temporary(&self) -> io::Result<impl AsyncRead + AsyncWrite + AsyncSeek + Unpin> {
        Ok(io::Cursor::new(Vec::new()))
    }

    async fn connect(&self, _: &str) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
        Err::<tokio::io::DuplexStream, _>(io::ErrorKind::Unsupported.into())
    }
}

/// The log as the daemon of a machine has it: unavailable without a network, unless the host
/// serves it.
#[derive(Clone)]
struct Remote {
    log: Local,
    world: Arc<Mutex<World>>,
}

impl Remote {
    async fn available(&self) {
        let is_available = || {
            let world = self.world.lock().expect("no panic");
            world.has_log || world.is_online()
        };
        while !is_available() {
            sleep(Duration::from_secs(1)).await;
        }
    }
}

impl Log for Remote {
    fn ordered(&self) -> Self {
        Self { log: self.log.ordered(), ..self.clone() }
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        self.available().await;
        let page = self.log.read(prefixes, after).await;
        self.available().await;
        page
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        self.available().await;
        let result = self.log.append(batch).await;
        self.available().await;
        result
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        self.log.store(contents).await
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        self.available().await;
        let contents = self.log.load(digest, offset).await?;
        let is_lost = self.world.lock().expect("no panic").random.random_ratio(1, 4);
        let limit = if is_lost { 5 } else { u64::MAX };
        let error =
            is_lost.then(|| Err::<&[u8], _>(io::Error::from(io::ErrorKind::ConnectionReset)));
        Some(contents.take(limit).chain(StreamReader::new(stream::iter(error))))
    }
}

/// A configuration with one host.
#[derive(Clone)]
struct Deployment {
    number: u64,
    /// The path of the system.
    system: String,
    /// The event with the app `switch`, or `None` if the function that the app calls takes its place.
    app: Option<Event>,
}

/// Builds a component of the workspace whose manifest is at `manifest`.
pub(crate) fn build(manifest: &str, selected: [&str; 2], file: &str) -> PathBuf {
    let target = env::current_exe().expect("a test has a path").with_file_name("components");
    let status = Command::new(env!("CARGO"))
        .args(["build", "--release", "--locked", "--target", "wasm32-wasip3"])
        .args(selected)
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(manifest))
        .arg("--target-dir")
        .arg(&target)
        .status();
    assert!(status.expect("cargo can be started").success(), "{file} can't be built");
    target.join("wasm32-wasip3/release").join(file)
}

/// The components `switch` and `broken`.
pub(crate) static COMPONENTS: LazyLock<[Vec<u8>; 2]> = LazyLock::new(|| {
    let apps = "crates/runtime/tests/apps/Cargo.toml";
    [
        build("Cargo.toml", ["--package", "locket-switch"], "locket_switch.wasm"),
        build(apps, ["--example", "broken"], "examples/broken.wasm"),
    ]
    .map(|path| fs::read(path).expect("it has been built"))
});

pub(super) fn host() -> HostName {
    "server".parse().expect("a host name")
}

fn digest(path: &str) -> Digest {
    blake3::hash(path.as_bytes()).into()
}

/// Publishes the configuration `number`, whose app `switch` is `component`, and returns its event.
async fn deploy(log: &Local, key: &SecretKey, number: u64, component: &[u8]) -> Event {
    let name = "switch".parse::<AppName>().expect("an app name");
    let app = App {
        hosts: [host()].into(),
        component: log.store(component).await.expect("a blob"),
        arguments: BTreeMap::new(),
    };
    let worlds = [(app.component, AppWorld::of(component).expect("a component"))].into();
    let declared = Declared { apps: [(name, app)].into(), ..Declared::default() };
    let configuration = Configuration {
        number,
        hosts: BTreeMap::new(),
        declared: Encoded::new(&declared),
        commit: String::new(),
    };
    let types = [Signed::<Configuration>::key("")];
    loop {
        let mut batch = Batch::after(log.read(&[], None).await.position);
        begin(log, &mut batch, &declared.apps, &worlds).await;
        batch.publish("", Some(&Signed::new(&configuration, key)));
        if log.append(batch).await.is_ok() {
            return log.read(&types, None).await.events.remove(0);
        }
    }
}

/// Decides the steps of the host by the app of the configuration `event`, or by the function that the
/// app calls.
async fn decide_steps(event: Option<&Event>, key: &SecretKey, log: Remote) {
    if let Some(event) = event {
        let signed = event.decode::<Signed<Configuration>>().expect("a configuration");
        let configuration = signed.expect("a value").verify(&key.public()).expect("it is signed");
        let declared = configuration.declared.decode::<Declared>().expect("this release");
        let runtime = Runtime::new(host(), key.clone(), log, Nothing);
        let (name, app) = declared.apps.into_iter().next().expect("an app");
        runtime.load(name, &app, event).await.expect("it is linked").run().await;
    } else {
        decide_natively(&log).await;
    }
}

pub(super) async fn decide_natively(log: &impl Log) {
    let mut after = None;
    loop {
        let page = log.read(&[core::Machine::key("")], after).await;
        for event in &page.events {
            let machine = event.decode::<core::Machine>().expect("a machine").expect("a value");
            let number = machine.number;
            let (step, outcome) = decide(machine, event.position.into());
            let mut batch = Batch::after(event.position);
            batch.publish(host(), step.as_ref());
            if let Some(outcome) = outcome {
                batch.publish(host(), Some(&Switched { number, outcome }));
            }
            // On a conflict, the daemon has decided it before it has ended.
            let _ = log.append(batch).await;
        }
        after = Some(page.position);
    }
}

/// Adds the events of the host to what has happened.
async fn record(log: &Local, world: &Mutex<World>) {
    let types = [core::Machine::key(""), Step::key(""), Switched::key(""), Failed::key("")];
    let mut after = Position::default();
    loop {
        let page = log.read(&types, Some(after)).await;
        after = page.position;
        for event in page.events {
            let line = match event.key.type_name() {
                Switched::TYPE => event.decode().map(|value| {
                    value.map(|Switched { number, outcome }| format!("{number} {outcome:?}"))
                }),
                Step::TYPE => event.decode::<Step>().map(|step| step.map(|it| format!("{it:?}"))),
                Failed::TYPE => event.decode::<Failed>().map(|it| it.map(|it| format!("{it:?}"))),
                _ => event.decode::<core::Machine>().map(|it| it.map(|it| format!("{it:?}"))),
            };
            let line = line.expect("this release");
            world.lock().expect("no panic").log.extend(line);
        }
    }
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
///
/// If `has_app` is set, the component decides its steps, and that of a random deployment panics.
async fn live(
    mut random: StdRng,
    systems: BTreeMap<String, Kept>,
    deployed: &[(usize, usize)],
    has_app: bool,
) -> Vec<String> {
    let paths = systems.keys().cloned().collect::<Vec<_>>();
    let first = paths[0].clone();
    let key = SecretKey::from_bytes(&[7; 32]);
    let has_log = deployed.is_empty() && random.random();
    let own = StdRng::seed_from_u64(random.random());
    let world = World::new(&first, systems, key.clone(), has_log, own);
    let world = Arc::new(Mutex::new(world));
    let store = Store::open(storage("memory:///", None).expect("a URL")).await.expect("a log");
    let (log, locket) = (store.log(Author::Host(host())), store.log(Author::Locket));
    for path in &paths {
        log.store(path.as_bytes()).await.expect("a blob");
    }
    let first = Deployment { number: 0, system: first, app: None };
    let (configuration, configurations) = watch::channel(first);
    let deploy = async |number, system, component: usize| {
        let app = async { deploy(&locket, &key, number, &COMPONENTS[component]).await };
        let app = if has_app { Some(app.await) } else { None };
        configuration.send_replace(Deployment { number, system: system_at(system), app });
    };

    let daemon = {
        let (world, log, key) = (world.clone(), log.clone(), key.clone());
        async move {
            loop {
                let machine = Simulated { world: world.clone(), end: watch::Sender::new(None) };
                let is_counted = machine.world().boot();
                Box::pin(run(&machine, is_counted, &configurations, &log, &key)).await;
            }
        }
    };
    let surroundings = async {
        for (number, (system, component)) in (1..).zip(deployed) {
            deploy(number, *system, *component).await;
            sleep(Duration::from_hours(1)).await;
        }
        let deployments = if deployed.is_empty() { random.random_range(1..6) } else { 0 };
        for number in 1..=deployments {
            let is_broken = number < deployments && random.random_ratio(1, 3);
            deploy(number, random.random_range(0..paths.len()), usize::from(is_broken)).await;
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
        // Each entry has three attempts.
        let limit = 3 * world.entries.len() + 6;
        assert!(boots <= limit, "the host reboots without end: {boots} {:#?}", world.log);
    };
    // The order is always the same, so that a seed has one result.
    select! {
        biased;
        () = record(&log, &world) => {}
        () = daemon => {}
        () = surroundings => {}
    }

    let events = log.read(&[Switched::key("")], None).await.events;
    let outcome = events.first().and_then(|event| event.decode::<Switched>().expect("it is one"));
    let world = world.lock().expect("no panic");
    let Deployment { number, system, .. } = &*configuration.borrow();
    let outcome = outcome.filter(|it| it.number == *number).map(|it| it.outcome);
    check(&world, *number, system, outcome.as_ref());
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
    configurations: &watch::Receiver<Deployment>,
    log: &Local,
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
                follow(machine, configurations.clone(), log, key)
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
    let (mut answered, mut marked) = (None::<Instant>, None::<Instant>);
    loop {
        if machine.world().is_online() {
            answered = Some(Instant::now());
        }
        if answered.is_some_and(|at| at.elapsed() <= ANSWER)
            && marked.is_none_or(|at| at.elapsed() >= Duration::from_secs(10))
        {
            drop(machine.write(Path::new(system::CONNECTED), b"", None).await);
            machine.world().connected = answered;
            marked = Some(Instant::now());
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn follow(
    machine: &Simulated,
    mut configurations: watch::Receiver<Deployment>,
    log: &Local,
    key: &SecretKey,
) {
    let (host, log) = (host(), Remote { log: log.clone(), world: machine.world.clone() });
    loop {
        // A configuration arrives over the network, and the log keeps it.
        while !machine.world().is_online()
            && machine.world().number != configurations.borrow().number
        {
            sleep(Duration::from_secs(1)).await;
        }
        let Deployment { number, system, app } = configurations.borrow_and_update().clone();
        machine.world().number = number;
        let system = declared(&system, key);
        let work = async {
            tokio::join!(
                decide_steps(app.as_ref(), key, log.clone()),
                system::switch(machine, key, &host, number, &system, &log),
            )
        };
        let changed = select! {
            biased;
            _ = work => unreachable!("the switch does not return"),
            changed = async { configurations.clone().changed().await } => changed,
        };
        if changed.is_err() {
            pending::<()>().await;
        }
    }
}

/// A host takes the steps that `locket diff` prints, up to one that fails.
#[test]
fn a_host_takes_the_steps_of_the_diff() {
    for seed in 0..40 {
        let mut expected = Vec::new();
        let life = simulate(seed, async |mut random| {
            let kept = |random: &mut StdRng| {
                let (kernel, inhibitor) = (random.random_range(0..2), random.random_range(0..2));
                Kept { kind: Kind::Good, kernel, inhibitor }
            };
            let (old, new) = (kept(&mut random), kept(&mut random));
            let is_same = |part: &str| match part {
                "switch-inhibitors" => old.inhibitor == new.inhibitor,
                _ => old.kernel == new.kernel,
            };
            let store = Store::open(storage("memory:///", None).expect("a URL")).await;
            let log = store.expect("a log").log(Author::Host(host()));
            let host = host();
            expected = select! {
                steps = diff::steps(&log, &host, is_same) => steps.expect("no app fails"),
                () = decide_natively(&log) => unreachable!(),
            };
            let systems = [(system_at(0), old), (system_at(1), new)];
            live(random, systems.into(), &[(1, 0)], false).await
        });
        let steps = life.iter().filter_map(|line| line.strip_prefix("Step { kind: StepKind::"));
        let steps = steps.filter_map(|line| line.split(',').next()).map(str::to_lowercase);
        let steps = steps.collect::<Vec<_>>();
        let has_failed = life.iter().any(|line| line.starts_with("1 Outcome::Failed"));
        assert_eq!(steps, expected[..if has_failed { steps.len() } else { expected.len() }]);
    }
}

fn simulate(seed: u64, life: impl AsyncFnOnce(StdRng) -> Vec<String>) -> Vec<String> {
    println!("SEED={seed}");
    let runtime = Builder::new_current_thread().enable_time().start_paused(true).build();
    let tasks = LocalSet::new();
    let life = tasks.run_until(life(StdRng::seed_from_u64(seed)));
    runtime.expect("a runtime").block_on(life)
}

// r[host.switch] r[host.connected] r[step.current]
#[test]
fn a_host_ends_on_a_system_that_works() {
    many_lives(300, false);
}

// r[switch.newest]
#[test]
fn a_component_that_panics_is_replaced_by_the_next_deployment() {
    let life = simulate(0, async |random| {
        let good = Kept { kind: Kind::Good, kernel: 0, inhibitor: 0 };
        let systems = [(system_at(0), good), (system_at(1), good)];
        live(random, systems.into(), &[(1, 1), (1, 0)], true).await
    });
    let at = |text| life.iter().position(|line| line.starts_with(text));
    assert!(at("Failed {").is_some() && at("1 Outcome").is_none(), "{life:#?}");
    assert!(at("Failed {") < at("2 Outcome"), "{life:#?}");

    many_lives(50, true);
}

fn many_lives(default: u64, has_app: bool) {
    let number = |name: &str| env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
    let start = number("SEED").unwrap_or_else(rand::random);
    let seeds = number("SEEDS").unwrap_or(if number("SEED").is_some() { 1 } else { default });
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
            live(random, systems, &[], has_app).await
        });
        if number("SEED").is_some() {
            println!("{}", life.join("\n"));
        }
    }
}

/// Boots without a network do not use up the boot entries of a system that has booted.
#[tokio::test(start_paused = true)]
async fn a_system_that_has_booted_has_no_limit_of_attempts() {
    let paths = [0, 1, 2].map(system_at);
    let good = Kept { kind: Kind::Good, kernel: 0, inhibitor: 0 };
    let systems = paths.iter().map(|path| (path.clone(), good)).collect();
    let (key, random) = (SecretKey::from_bytes(&[7; 32]), StdRng::seed_from_u64(0));
    let world = Arc::new(Mutex::new(World::new(&paths[0], systems, key, true, random)));
    let machine = Simulated { world, end: watch::Sender::new(None) };
    for path in &paths[1..] {
        machine.world().store.insert(path.clone());
        let activate = format!("{path}/bin/switch-to-configuration");
        system::set_next_boot(&machine, path, &activate).await.expect("no fault");
        // This removes the generation with which the host has started.
        machine.world().collect_garbage();
    }
    let world = machine.world();
    let booted = world.entries.values().filter(|entry| entry.system == paths[0]);
    assert_eq!(booted.map(|entry| entry.left).collect::<Vec<_>>(), [None]);
}

// r[host.connected]
#[test]
fn a_release_that_cannot_open_the_log_is_replaced() {
    for seed in 0..20 {
        let life = simulate(seed, async |random| {
            let kept = |kind| Kept { kind, kernel: 0, inhibitor: 0 };
            let systems = [(system_at(0), kept(Kind::Good)), (system_at(1), kept(Kind::NoLog))];
            live(random, systems.into(), &[(1, 0)], false).await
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
            live(random, systems.into(), &[(1, 0), (2, 0), (0, 0), (1, 0)], false).await
        });
        let outcome = life.iter().rfind(|line| line.starts_with("4 ")).expect("an outcome");
        assert!(outcome.contains("Switched"), "{outcome}");
    }
}
