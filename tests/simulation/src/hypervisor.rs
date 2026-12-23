//! [`Hypervisor`]: the app Hypervisor of a Mac, and the programs that reach its guests' files.
//!
//! A guest is a directory of the Mac's user with `disk.raw` and `config.toml`. The program
//! `hypervisor` answers `list --json`, `start <name>` and `stop <name>` as the app's does, and `stat`,
//! `chown` and `rm` act below the guests' directory alone. A guest that starts joins the locket's hosts
//! with the credential on its disk, as it does when it boots.

mod before;

use std::collections::BTreeMap;
use std::io::{self, Cursor};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use schema::Name;
use serde_json::{Value, json};

use crate::hosts::Hosts;
use crate::programs::Output;

/// The directory of a Mac's guests, below its root.
const DIRECTORY: &str = "/Users/alice/.hypervisor";

/// The Mac's user and their group.
const OWNER: &str = "501:20";

/// The guests of a Mac.
#[derive(Debug)]
pub struct Hypervisor {
    /// The directory of the guests.
    directory: PathBuf,
    /// The text of `config.toml` with which each guest that runs has started, by the guest's name.
    running: Mutex<BTreeMap<String, String>>,
    /// Whether a person has replaced the app of locket 3.1.0.
    replaced: AtomicBool,
}

impl Hypervisor {
    /// Returns the hypervisor of the Mac whose filesystem is at `root`.
    pub(crate) fn new(root: PathBuf) -> Hypervisor {
        Hypervisor {
            directory: root.join(DIRECTORY.trim_start_matches('/')),
            running: Mutex::default(),
            replaced: AtomicBool::new(false),
        }
    }

    /// Returns the text of the `config.toml` of each guest, by the guest's name.
    #[must_use]
    pub fn guests(&self) -> BTreeMap<String, String> {
        let entries = fs_err::read_dir(&self.directory).into_iter().flatten();
        let guests = entries.filter_map(|entry| {
            let entry = entry.ok()?;
            let config = fs_err::read_to_string(entry.path().join("config.toml")).ok()?;
            Some((entry.file_name().into_string().ok()?, config))
        });
        guests.collect()
    }

    /// Makes the guest `name`, with the text `config` and an empty disk, as a person does.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that is not written.
    pub fn make(&self, name: &str, config: &str) -> io::Result<()> {
        let directory = self.directory.join(name);
        fs_err::create_dir_all(&directory)?;
        fs_err::write(directory.join("disk.raw"), "")?;
        fs_err::write(directory.join("config.toml"), config)
    }

    /// Replaces the app of locket 3.1.0, as a person does before they deploy the next release. Its guests
    /// stay as they are, and run.
    pub fn replace(&self) {
        self.replaced.store(true, Ordering::Relaxed);
    }

    /// Runs `program`, for a Mac of `hosts`, with the words of `words`, given `input`. `before` says
    /// whether the Mac runs locket 3.1.0, whose app it has until it is replaced.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that is not read or written.
    pub(crate) async fn run(
        &self,
        hosts: &Hosts,
        (program, words): (&str, &[&str]),
        input: &[u8],
        before: bool,
    ) -> io::Result<Output> {
        let ran = match (program, words) {
            _ if before && !self.replaced.load(Ordering::Relaxed) => {
                self.run_before(hosts, (program, words), input)?
            }
            ("hypervisor", ["list", "--json"]) => {
                fs_err::create_dir_all(&self.directory)?;
                Output::ok(self.list().to_string())
            }
            ("hypervisor", ["start", name]) => self.start(hosts, name)?,
            ("hypervisor", ["stop", name]) => {
                self.running.lock().remove(*name);
                if let Ok(host) = name.parse::<Name>() {
                    hosts.stop(&host).await;
                }
                Output::default()
            }
            ("stat", ["-f", "%u:%g", DIRECTORY]) => Output::ok(OWNER),
            ("chown", ["-h", OWNER, paths @ ..]) => {
                let there = paths.iter().all(|path| self.path(path).exists());
                match there {
                    true => Output::default(),
                    false => Output::failed("chown: No such file or directory", 1),
                }
            }
            ("rm", ["-rf", disk, guest]) => {
                fs_err::remove_file(self.path(disk))?;
                fs_err::remove_dir_all(self.path(guest))?;
                let name = guest.rsplit('/').next().and_then(|name| name.parse().ok());
                if let Some(host) = name {
                    let deleted = hosts.deleted(&host).await;
                    deleted.map_err(io::Error::other)?;
                }
                Output::default()
            }
            _ => Output::failed("error: a command that the stand-in does not model", 2),
        };
        Ok(ran)
    }

    /// Returns the file at `path`, an absolute path of the Mac, below the guests' directory.
    fn path(&self, path: &str) -> PathBuf {
        let below = path.strip_prefix(DIRECTORY);
        let below = below.unwrap_or_else(|| panic!("`{path}` is no guest's"));
        self.directory.join(below.trim_start_matches('/'))
    }

    /// Returns what `list --json` prints.
    fn list(&self) -> Value {
        let running = self.running.lock();
        let guests = self.guests().into_iter().filter_map(|(name, config)| {
            let file: toml::Table = config.parse().ok()?;
            let started = running.get(&name);
            Some(json!({
                "name": name,
                "running": started.is_some(),
                "changed": started.is_some_and(|started| *started != config),
                "memory": file.get("memory"),
                "disk_size": file.get("disk_size"),
                "sound": { "output": true, "input": true },
            }))
        });
        json!({ "directory": DIRECTORY, "guests": guests.collect::<Value>() })
    }

    /// Starts the guest `name`, which joins with the credential on its disk.
    fn start(&self, hosts: &Hosts, name: &str) -> io::Result<Output> {
        let Some(config) = self.guests().remove(name) else {
            return Ok(Output::failed(&format!("error: no guest `{name}`"), 1));
        };
        let disk = fs_err::read(self.directory.join(name).join("disk.raw"))?;
        self.running.lock().insert(name.to_owned(), config);
        if let Ok(host) = name.parse::<Name>() {
            let esp = Cursor::new(crate::vendors::esp(disk));
            hosts.joined(&host, crate::vendors::credential(esp));
        }
        Ok(Output::default())
    }
}
