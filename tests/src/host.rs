//! [`Host`], the handle a test uses to act on one host.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kernel::{Directories, Kernel};
use schema::declaration::Declaration;
use schema::{Name, native};
use simulation::{Hosts, Machine};

/// A host of a simulation. A test can stop, start, reboot and lose its kernel, read and write its
/// disk, and read the kernel's status.
#[derive(Debug, Clone)]
pub struct Host {
    hosts: Arc<Hosts>,
    name: Name,
}

impl Host {
    /// Returns the host `name` of `hosts`.
    pub(crate) fn new(hosts: Arc<Hosts>, name: Name) -> Host {
        Host { hosts, name }
    }

    /// Stops the host's kernel, as if its machine were powered off. Its directories are kept.
    pub async fn stop(&self) {
        self.hosts.stop(&self.name).await;
    }

    /// Starts the host's kernel from its directories, as at boot.
    ///
    /// # Panics
    ///
    /// Panics if the host is already running, or if its kernel fails to start.
    pub async fn start(&self) {
        let start = self.hosts.start(&self.name).await;
        start.expect("the host starts");
    }

    /// Stops and starts the host's kernel.
    ///
    /// # Panics
    ///
    /// Panics in the same cases as [`Host::start`].
    pub async fn reboot(&self) {
        let reboot = self.hosts.reboot(&self.name).await;
        reboot.expect("the host starts again");
    }

    /// Stops the host, empties its directories, and starts it again as a new machine waiting for a
    /// declaration.
    ///
    /// # Panics
    ///
    /// Panics if a directory cannot be removed, or if the kernel fails to start.
    pub async fn lose(&self) {
        let lose = self.hosts.lose(&self.name).await;
        lose.expect("the host starts empty");
    }

    /// Returns the host's machine.
    #[must_use]
    pub fn machine(&self) -> Machine {
        self.hosts.machine(&self.name)
    }

    /// Returns the directories in which the host's kernel keeps its files: the root, under which each path on the host lives (`/run/secrets` is
    /// `root.join("run/secrets")`), and the state directory.
    #[must_use]
    pub fn directories(&self) -> Directories {
        self.hosts.directories(&self.name)
    }

    /// Returns the contents of each file under `path` in the host's root, keyed by its path
    /// relative to `path`.
    #[must_use]
    pub fn files(&self, path: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        self.read(&self.directories().root, path)
    }

    /// Returns the contents of each file under `path` in the kernel's state directory, keyed by
    /// its path relative to `path`: a component's state is under its name, as `edge/certificates`.
    #[must_use]
    pub fn state(&self, path: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        self.read(&self.directories().state, path)
    }

    /// Returns the contents of each file under `path` in `base`, keyed by its path relative to
    /// `path`.
    fn read(&self, base: &Path, path: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        Host::walk(&base.join(path.trim_start_matches('/')), |below, path| {
            if path.is_dir() {
                return true;
            }
            if let Ok(bytes) = std::fs::read(path) {
                files.insert(below, bytes);
            }
            false
        });
        files
    }

    /// Returns the target of each symbolic link under `path` in the host's root, keyed by its
    /// path relative to `path`.
    #[must_use]
    pub fn links(&self, path: &str) -> BTreeMap<PathBuf, PathBuf> {
        let mut links = BTreeMap::new();
        let top = self.directories().root.join(path.trim_start_matches('/'));
        Host::walk(&top, |below, path| match std::fs::read_link(path) {
            Ok(target) => {
                links.insert(below, target);
                false
            }
            Err(_) => path.is_dir(),
        });
        links
    }

    /// Calls `each` with each entry under `top` and its path relative to `top`, and descends into
    /// each entry for which `each` returns `true`.
    fn walk(top: &Path, mut each: impl FnMut(PathBuf, &Path) -> bool) {
        let top = top.to_owned();
        let mut directories = vec![top.clone()];
        while let Some(directory) = directories.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let below = path.strip_prefix(&top).expect("under the path").to_owned();
                if each(below, &path) {
                    directories.push(path);
                }
            }
        }
    }

    /// Copies the database's directory to `to`, whose `database` does not run, in place of the one
    /// there: as its backup, taken while the database runs, is restored on another host.
    ///
    /// # Panics
    ///
    /// Panics if a file cannot be copied.
    pub fn copy_database(&self, to: &Host) {
        let [from, to] = [self, to].map(|host| {
            let state = host.directories().state;
            state.join(native::DATABASE.as_str())
        });
        if to.exists() {
            std::fs::remove_dir_all(&to).expect("the directory is removed");
        }
        crate::copy(&from, &to);
    }

    /// Returns the serial of the declaration the host's kernel applies, or `None` if it has none.
    ///
    /// # Panics
    ///
    /// Panics if the kernel is not running.
    #[must_use]
    pub fn serial(&self) -> Option<u64> {
        self.kernel()
            .declaration()
            .map(|declaration| declaration.serial)
    }

    /// Returns the declaration stored by the host's kernel, or `None` if it has not received one.
    ///
    /// # Panics
    ///
    /// Panics if the kernel is not running.
    #[must_use]
    pub fn declaration(&self) -> Option<Declaration> {
        let kept = self.kernel().declaration();
        kept.map(|declaration| (*declaration).clone())
    }

    /// Returns the time of the host's wall clock, which its kernel, its components and, on its
    /// host, the database read: the simulation's, skewed in a skewed simulation.
    #[must_use]
    pub fn now(&self) -> Duration {
        let clock = self.hosts.clock().skewed(self.hosts.skew(&self.name));
        wasmtime_wasi::HostWallClock::now(&clock)
    }

    /// Returns the IP addresses of the host's machine, which are also the addresses of its
    /// kernel's endpoint.
    #[must_use]
    pub fn addresses(&self) -> BTreeSet<IpAddr> {
        self.hosts.addresses(&self.name)
    }

    /// Returns the host's kernel.
    fn kernel(&self) -> Kernel {
        let kernel = self.hosts.kernel(&self.name);
        kernel.unwrap_or_else(|| panic!("`{}`'s kernel does not run", self.name))
    }
}
