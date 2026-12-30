//! launchd in place of systemd, on a host with macOS.

use anyhow::Result;

use super::machine::Machine;

/// The job that activates the system of the profile `system`.
const SWITCH: &str = "org.nixos.locket-switch";

/// Starts an activation, which continues if it restarts the daemon.
pub(super) async fn switch(machine: &impl Machine) -> Result<()> {
    machine.run("launchctl", &["kickstart", &format!("system/{SWITCH}")]).await.map(drop)
}

/// Returns whether an activation has a process.
pub(super) async fn is_switching(machine: &impl Machine) -> Result<bool> {
    Ok(machine.run("launchctl", &["list", SWITCH]).await?.contains("\"PID\""))
}

// r[macos.failed]
/// Returns the names of the daemons that do not run and whose last exit status is not 0.
pub(super) async fn failed(machine: &impl Machine) -> Result<Vec<String>> {
    let jobs = machine.run("launchctl", &["list"]).await?;
    // The columns are the process or `-`, the status, and the label.
    let ended = jobs.lines().filter_map(|job| job.strip_prefix("-\t")?.split_once("\torg.nixos."));
    Ok(ended.filter(|(status, _)| *status != "0").map(|(_, name)| name.into()).collect())
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{RefCell, RefMut},
        collections::{BTreeMap, BTreeSet},
        env, io,
        path::{Path, PathBuf},
        rc::Rc,
        time::Duration,
    };

    use locket_core::{Author, Encrypted, Log, Outcome, Record, SecretKey, Switched, System};
    use locket_log::{Store, storage};
    use rand::{RngExt, SeedableRng, rngs::StdRng};
    use tokio::{
        io::{AsyncRead, AsyncWrite, DuplexStream},
        runtime::Builder,
        task::{LocalSet, spawn_local},
        time::{sleep, timeout},
    };

    use super::*;
    use crate::host::{
        simulation::{decide_natively, host},
        system,
    };

    const ACTIVATING: &str = "/var/lib/locket/activating";
    const PROFILE: &str = "/nix/var/nix/profiles/system";

    /// What a Mac has. The files below `/run` are removed by a start.
    struct World {
        random: StdRng,
        key: SecretKey,
        store: BTreeSet<String>,
        profile: String,
        running: String,
        /// The contents and the owner of each file.
        files: BTreeMap<PathBuf, (Vec<u8>, Option<String>)>,
        /// The number of the start in which the job `locket-switch` has begun, while it runs.
        job: Option<u32>,
        starts: u32,
        has_faults: bool,
        /// What `launchctl list` prints.
        list: &'static str,
    }

    impl World {
        /// Returns whether an activation that has begun in this start of the machine ends here.
        fn fails(&mut self, start: u32) -> bool {
            self.starts != start || self.has_faults && self.random.random_ratio(1, 10)
        }
    }

    #[derive(Clone)]
    struct Mac(Rc<RefCell<World>>);

    impl Mac {
        fn new(random: StdRng, list: &'static str) -> Self {
            let first = path(0);
            Self(Rc::new(RefCell::new(World {
                random,
                key: SecretKey::from_bytes(&[7; 32]),
                store: [first.clone()].into(),
                profile: first.clone(),
                running: first,
                files: BTreeMap::new(),
                job: None,
                starts: 0,
                has_faults: true,
                list,
            })))
        }

        fn world(&self) -> RefMut<'_, World> {
            self.0.borrow_mut()
        }

        /// Activates the system of the profile. An error is one of a step that is not Locket's.
        async fn activate(&self) -> Result<()> {
            let start = self.world().starts;
            let profile = self.world().profile.clone();
            for step in 0..4 {
                let seconds = self.world().random.random_range(0..60);
                sleep(Duration::from_secs(seconds)).await;
                anyhow::ensure!(!self.world().fails(start), "a step has failed");
                if step == 2 {
                    self.decrypt(&profile).await;
                }
            }
            self.world().running = profile;
            Ok(())
        }

        /// Runs `locket host secrets`, whose failure ends neither an activation nor the daemon.
        async fn decrypt(&self, link: &str) {
            let key = self.world().key.clone();
            drop(system::decrypt_secrets(self, &key, link).await);
        }

        /// Starts the machine again, which activates only `/etc`.
        fn restart(&self) {
            let world = &mut *self.world();
            world.files.retain(|file, _| !file.starts_with("/run"));
            world.running.clone_from(&world.profile);
            (world.starts, world.job) = (world.starts + 1, None);
        }

        /// Runs the daemon.
        async fn daemon(&self, number: u64, system: &System, log: &impl Log) {
            self.decrypt(PROFILE).await;
            let (key, host) = (self.world().key.clone(), host());
            tokio::join!(
                system::switch(self, &key, &host, number, system, log),
                decide_natively(log)
            );
        }
    }

    #[expect(clippy::unused_async_trait_impl, reason = "the trait has asynchronous functions")]
    impl Machine for Mac {
        fn is_mac(&self) -> bool {
            true
        }

        async fn run(&self, program: &str, arguments: &[&str]) -> Result<String> {
            sleep(Duration::from_millis(100)).await;
            let world = &mut *self.world();
            Ok(match (program, arguments) {
                ("readlink", [_, "/run/current-system"]) => world.running.clone(),
                ("readlink", [_, PROFILE]) => world.profile.clone(),
                ("readlink", [_, link]) => (*link).into(),
                ("launchctl", ["kickstart", "system/org.nixos.locket-switch"]) => {
                    if world.job.is_none() {
                        let (mac, start) = (self.clone(), world.starts);
                        world.job = Some(start);
                        world.files.insert(ACTIVATING.into(), (Vec::new(), None));
                        spawn_local(async move {
                            let result = mac.activate().await;
                            let world = &mut *mac.world();
                            if world.starts == start {
                                world.job = None;
                                if result.is_ok() {
                                    world.files.remove(Path::new(ACTIVATING));
                                }
                            }
                        });
                    }
                    String::new()
                }
                ("launchctl", ["list", SWITCH]) => {
                    world.job.map_or("{\n};", |_| "{\n\t\"PID\" = 7;\n};").into()
                }
                ("launchctl", ["list"]) => world.list.into(),
                ("find", [directory, ..]) => {
                    let files = world.files.keys().filter(|file| file.starts_with(directory));
                    files.map(|file| file.to_string_lossy()).collect::<Vec<_>>().join("\n")
                }
                ("rm", ["--force", file]) => {
                    world.files.remove(Path::new(file));
                    String::new()
                }
                ("tail", _) => "a step has failed".into(),
                _ => panic!("{program} {arguments:?}"),
            })
        }

        async fn has(&self, path: &Path) -> Result<bool> {
            sleep(Duration::from_millis(100)).await;
            Ok(self.world().store.contains(&*path.to_string_lossy()))
        }

        async fn realise(&self, paths: &[PathBuf]) -> Result<()> {
            sleep(Duration::from_millis(100)).await;
            let paths = paths.iter().map(|path| path.to_string_lossy().into_owned());
            self.world().store.extend(paths);
            Ok(())
        }

        async fn import(&self, _: impl AsyncRead + Send + Unpin + 'static) -> Result<()> {
            unreachable!("the caches have each system")
        }

        async fn set_profile(&self, _: &str, path: &str) -> Result<()> {
            sleep(Duration::from_millis(100)).await;
            path.clone_into(&mut self.world().profile);
            Ok(())
        }

        async fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
            if let Ok(rest) = path.strip_prefix("/nix/store") {
                let name = rest.iter().next().expect("a store path").to_string_lossy();
                let declared =
                    format!(r#"{{ "mail/{name}": {{ "owner": "user{name}", "file": "" }} }}"#);
                return Ok(Some(declared.into()));
            }
            Ok(self.world().files.get(path).map(|(contents, _)| contents.clone()))
        }

        async fn write(&self, path: &Path, contents: &[u8], owner: Option<&str>) -> io::Result<()> {
            sleep(Duration::from_millis(100)).await;
            self.world().files.insert(path.into(), (contents.into(), owner.map(Into::into)));
            Ok(())
        }

        async fn connect(&self, _: &str) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
            Err::<DuplexStream, _>(io::ErrorKind::Unsupported.into())
        }
    }

    fn path(system: u32) -> String {
        format!("/nix/store/{system}")
    }

    /// Lets a Mac live through deployments, systems that its owner activates before the host has
    /// their secrets, restarts, and activations that fail.
    async fn live(mut random: StdRng) {
        let mac = Mac::new(StdRng::seed_from_u64(random.random()), "");
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let log = store.log(Author::Host(host()));
        let deployments = random.random_range(1..5);
        for number in 1..=deployments {
            let id = random.random_range(1..4);
            let key = mac.world().key.clone();
            let system = System {
                id: key.public(),
                path: path(id).into(),
                cached: vec![path(id).into()],
                archives: Vec::new(),
                secrets: [(format!("mail/{id}"), Encrypted::new(&[7], &key))].into(),
            };
            if random.random() {
                // `darwin-rebuild switch`
                mac.world().store.insert(path(id));
                mac.world().profile = path(id);
                drop(mac.activate().await);
            }
            for _ in 0..random.random_range(0..4) {
                let seconds = Duration::from_secs(random.random_range(1..300));
                let _ = timeout(seconds, mac.daemon(number, &system, &log)).await;
                if random.random() {
                    mac.restart();
                }
            }
            if number < deployments {
                continue;
            }
            // From here on, nothing disturbs the host.
            mac.world().has_faults = false;
            sleep(Duration::from_hours(1)).await;
            let _ = timeout(Duration::from_hours(1), mac.daemon(number, &system, &log)).await;

            let events = log.read(&[Switched::key("")], None).await.events;
            let outcome = events[0].decode::<Switched>().unwrap().unwrap();
            assert_eq!((outcome.number, outcome.outcome), (number, Outcome::Switched));
            let world = mac.world();
            assert_eq!((&world.running, &world.profile), (&path(id), &path(id)));
            assert!(!world.files.contains_key(Path::new(ACTIVATING)));
            let secrets = world.files.iter().filter(|(file, _)| file.starts_with("/run"));
            let expected =
                (format!("/run/secrets/mail/{id}").into(), (vec![7], Some(format!("user{id}"))));
            assert_eq!(secrets.collect::<Vec<_>>(), [(&expected.0, &expected.1)]);
        }
    }

    // r[macos.complete] r[macos.secrets] r[secret.declared]
    #[test]
    fn a_mac_ends_on_its_system_with_its_secrets() {
        let number = |name: &str| env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
        let start = number("SEED").unwrap_or_else(rand::random);
        let seeds = number("SEEDS").unwrap_or(if number("SEED").is_some() { 1 } else { 300 });
        for seed in (0..seeds).map(|n| start.wrapping_add(n)) {
            println!("SEED={seed}");
            let runtime = Builder::new_current_thread().enable_time().start_paused(true).build();
            let life = live(StdRng::seed_from_u64(seed));
            runtime.unwrap().block_on(LocalSet::new().run_until(life));
        }
    }

    // r[macos.failed]
    #[tokio::test(start_paused = true)]
    async fn a_daemon_has_failed_if_it_does_not_run_and_its_status_is_not_0() {
        // The form is that of macOS 27.2.
        let list = "PID\tStatus\tLabel\n-\t3\torg.nixos.exit\n71663\t1\torg.nixos.runs\n\
                    -\t-15\torg.nixos.killed\n-\t0\torg.nixos.ends\n-\t78\tcom.apple.other\n";
        let mac = Mac::new(StdRng::seed_from_u64(0), list);
        assert_eq!(failed(&mac).await.unwrap(), ["exit", "killed"]);
    }
}
