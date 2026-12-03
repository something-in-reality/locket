//! [`Switch`]: `locket switch <system>`, which converge starts as a transient systemd unit
//! through [`Launcher`], so it outlives the restart of the process the activation may cause, and
//! asks systemd about.
//!
//! A switch tries, then commits, and each step it takes rests on a record it read: the
//! [`Trial`] in the state directory. The unit records the trial as unconfirmed, in place of
//! whatever an earlier switch left there, which is what a reboot during the trial leaves, and
//! activates nothing when that record fails to write. It syncs every filesystem, so a reboot
//! keeps the trial and the system's closure, and activates the system with
//! `switch-to-configuration test`,
//! which leaves the system profile and the boot entries alone and restarts `locket.service` when
//! the system changes its unit. It then reloads the unit, or starts it when it is stopped, and
//! waits a bound to read the trial as confirmed: the host process, restarted or not, records the
//! confirmation once its reconcile reaches the switch while it runs the system, and otherwise
//! records why it has not, which a trial unconfirmed within the bound fails with. A trial that is
//! removed or replaced meanwhile is a failed switch, as one that stays unconfirmed is. Confirmed,
//! the unit sets the system profile with `nix-env --set`, installs the boot entry with
//! `switch-to-configuration boot`, as `nixos-rebuild switch` does, and reloads the host process,
//! which then reports the system. Failed, unconfirmed, or confirmed and then failing to commit, it
//! records the failure in place of the trial, activates the system that was running by its store
//! path, and reloads `locket.service`, whose process appends the failure. A reboot during a
//! trial boots the system profile, which still names the system that was running, and that
//! process appends the failure as well. The process also reads the trial once the unit has
//! ended, so a switch that ends at any step without its reload is settled as what it left.
//!
//! The failure is recorded once, before the way back, whose activation may start the process
//! that reads it: one try yields one failed `Status`. A way back that fails too is logged, and
//! reaches the log as the unit's diagnostics. A failure that cannot be recorded, as on a full
//! disk, joins the switch's error while the way back runs all the same.
//!
//! Before it activates, the switch reads both systems' [`Layout`]s. A system that keeps paths is
//! refused while its persistent root holds an entry no kept path holds, among the entries of each
//! home, of `var/lib` and of `var` but its [`VOLATILE`] ones, and the failure names every such
//! entry. A system that drops or changes a mount of the running one ([`Layout::reboots`]) is
//! committed before it is tried, and the host reboots into it: the unit sets the profile,
//! installs the boot entry and runs `systemctl reboot`, and the trial, unconfirmed, awaits the
//! process that boots the system, which confirms it; a boot of the system that fails falls back
//! to the one before, as boot counting does, and that process appends the failure. The unit is
//! ordered before `locket.service`, so a shutdown stops the host process before the unit, and no
//! process observes the trial between the reboot and the boot.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use nix::{Profile, StorePath, System};
use protocol::persistence::{Layout, Persistence, VOLATILE};
use tokio::process::Command;
use tokio::sync::OnceCell;
use tracing::{info, warn};

use super::manager::Manager;
use super::{CONFIRM_UNIT, SWITCH_UNIT, UNIT};
use crate::trial::{self, POLL, Phase, Trial};

/// The longest systemd takes to start a transient unit, and to answer whether the switch runs.
const START: Duration = Duration::from_secs(30);

/// The longest setting the profile takes.
const PROFILE: Duration = Duration::from_mins(2);

/// The file of a system's toplevel that states its layout, among the rest of its configuration.
const CONFIGURATION: &str = "configuration.json";

/// The longest `switch-to-configuration` takes.
const ACTIVATE: Duration = Duration::from_mins(10);

/// The longest the reload or start of the host process takes.
const RESTART: Duration = Duration::from_secs(90);

/// The switch to one system.
#[derive(Debug, clap::Args)]
pub struct Switch {
    /// The toplevel of the system to switch to.
    system: StorePath,
    /// The system profile.
    #[arg(long, default_value = Profile::SYSTEM)]
    profile: PathBuf,
    /// The link to the system the host runs.
    #[arg(long, default_value = System::CURRENT)]
    current: PathBuf,
    /// The longest the system takes to reach the log once its process has started, in seconds.
    #[arg(long, default_value_t = 90)]
    confirm: u64,
}

impl Switch {
    /// Records the unconfirmed trial of the system in `$STATE_DIRECTORY`, tries the system, and
    /// commits it once the trial is confirmed; when either fails, records the failure in place of
    /// the trial, activates the system that was running and reloads the host process.
    ///
    /// # Errors
    ///
    /// The system or the trial failing to read or to record, in which case nothing is activated;
    /// the switch failing or going unconfirmed, the commit failing, the last reload failing, and
    /// `$STATE_DIRECTORY` missing.
    pub(crate) async fn run(self) -> Result<()> {
        let state = super::state()?;
        let running = fs_err::read_link(&self.current)?;
        let system = System::from_link(PathBuf::from(&self.system))?;
        let programs = Programs {
            profile: Profile::new(&self.profile),
            path: self.profile,
        };
        let confirm = Duration::from_secs(self.confirm);
        switch(&programs, &state, system, &running, confirm).await
    }
}

/// What a switch does to its host, each step of [`Switch::run`]: a NixOS host's programs
/// ([`Programs`]), or a test's.
pub(crate) trait Activation {
    /// Syncs every filesystem.
    async fn sync(&self) -> Result<()>;

    /// Runs `<system>/bin/switch-to-configuration <action>`.
    async fn activate(&self, system: &Path, action: &str) -> Result<()>;

    /// Reloads the host process, which observes the host again, or starts it when it is
    /// stopped, and waits for it to serve.
    async fn reload(&self) -> Result<()>;

    /// Returns the system the profile names.
    fn profiled(&self) -> Result<StorePath>;

    /// Sets the profile to `system`.
    async fn set_profile(&self, system: &StorePath) -> Result<()>;

    /// Returns the layout of the system at `system`, as its `configuration.json` states it; a
    /// system without the file states none.
    fn layout(&self, system: &Path) -> Result<Layout>;

    /// Returns each entry of `persistence`'s root that the switch checks, as the root names it
    /// below `/`: each home's entries, `var/lib`'s, and `var`'s but `lib` and its [`VOLATILE`]
    /// ones.
    fn entries(&self, persistence: &Persistence) -> Result<Vec<PathBuf>>;

    /// Reboots the host, and returns only when the reboot fails to start.
    async fn reboot(&self) -> Result<Infallible>;
}

/// A NixOS host's programs: `sync`, `switch-to-configuration`, systemd's manager, and `nix-env`
/// on the system profile.
struct Programs {
    /// The system profile.
    profile: Profile,
    /// Its path.
    path: PathBuf,
}

impl Activation for Programs {
    async fn sync(&self) -> Result<()> {
        run(&mut Command::new("sync"), PROFILE).await
    }

    /// Runs `switch-to-configuration` as `nixos-rebuild` runs it.
    async fn activate(&self, system: &Path, action: &str) -> Result<()> {
        let mut activate = Command::new(system.join("bin/switch-to-configuration"));
        activate.arg(action).env("NIXOS_INSTALL_BOOTLOADER", "0");
        run(&mut activate, ACTIVATE).await
    }

    async fn reload(&self) -> Result<()> {
        let reloaded = async { Manager::system().await?.reload_or_restart(UNIT).await };
        tokio::time::timeout(RESTART, reloaded)
            .await
            .with_context(|| format!("timed out reloading `{UNIT}` after {RESTART:?}"))?
    }

    fn profiled(&self) -> Result<StorePath> {
        let profiled = fs_err::canonicalize(&self.path)?;
        let profiled = profiled
            .to_str()
            .with_context(|| format!("invalid profile path `{}`: not UTF-8", profiled.display()))?;
        Ok(profiled.parse()?)
    }

    fn layout(&self, system: &Path) -> Result<Layout> {
        layout(system)
    }

    fn entries(&self, persistence: &Persistence) -> Result<Vec<PathBuf>> {
        entries(&persistence.root)
    }

    async fn reboot(&self) -> Result<Infallible> {
        run(Command::new("systemctl").arg("reboot"), START).await?;
        std::future::pending().await
    }

    /// Sets the profile ([`Profile::set`]) within [`PROFILE`].
    async fn set_profile(&self, system: &StorePath) -> Result<()> {
        tokio::time::timeout(PROFILE, self.profile.set(system))
            .await
            .with_context(|| {
                format!("timed out setting the profile to `{system}` after {PROFILE:?}")
            })?
            .with_context(|| format!("failed to set the profile to `{system}`"))
    }
}

/// Switches `host`, whose state directory is `state` and which runs the system at `running`, to
/// `system`: records its unconfirmed trial, tries it, and commits it once the trial is confirmed
/// within `confirm`; when either fails, records the failure in place of the trial, activates the
/// system that was running and reloads the host process.
async fn switch(
    host: &impl Activation,
    state: &Path,
    system: System,
    running: &Path,
    confirm: Duration,
) -> Result<()> {
    let trial = Trial::new(system);
    let system = trial.system.store_path();
    trial::remove_reason(state)
        .and_then(|()| trial::record(state, &trial))
        .context("failed to record the trial")?;
    info!(%system, running = %running.display(), "trying");
    host.sync().await?;
    let tried = match checked(host, running, &PathBuf::from(system)) {
        Ok(true) => reboot(host, system).await.map(|never| match never {}),
        Ok(false) => match try_system(host, state, &trial, confirm).await {
            Ok(()) => {
                info!(%system, "confirmed");
                commit(host, system)
                    .await
                    .context("failed to commit the confirmed system")
            }
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    let Err(mut error) = tried else {
        return host
            .reload()
            .await
            .context("failed to reload the host process");
    };
    warn!(%system, error = %format_args!("{error:#}"), "switching back");
    let failed = trial.with(Phase::Failed(format!("{error:#}")));
    if let Err(unrecorded) = trial::record(state, &failed) {
        error = error.context(format!("failed to record the failure: {unrecorded:#}"));
    }
    if let Err(back) = host.activate(running, "test").await {
        let back = format!("{back:#}");
        warn!(running = %running.display(), error = back, "failed to switch back");
        error = error.context(format!(
            "failed to switch back to `{}`: {back:#}",
            running.display()
        ));
    }
    if let Err(reload) = host.reload().await {
        warn!(error = %format_args!("{reload:#}"), "failed to reload host process");
    }
    Err(error)
}

/// Commits `system` on `host` and reboots into it; when the reboot fails to start, commits the
/// system the profile named before. Returns only on a failure.
async fn reboot(host: &impl Activation, system: &StorePath) -> Result<Infallible> {
    let committed = host.profiled()?;
    info!(%system, "rebooting");
    commit(host, system)
        .await
        .context("failed to commit the system to reboot into")?;
    let Err(error) = host.reboot().await;
    if let Err(back) = commit(host, &committed).await {
        warn!(%committed, error = %format_args!("{back:#}"), "failed to commit back");
    }
    Err(error.context("failed to reboot"))
}

/// Returns whether `host`, running the system at `running`, reaches the system at `system` only
/// by a reboot ([`Layout::reboots`]).
///
/// # Errors
///
/// A layout failing to read, and `system` keeping paths while its persistent root holds an entry
/// no kept path holds, each such entry named.
fn checked(host: &impl Activation, running: &Path, system: &Path) -> Result<bool> {
    let (before, after) = (host.layout(running)?, host.layout(system)?);
    if let Some(persistence) = &after.persistence {
        let unkept = persistence.unkept(host.entries(persistence)?);
        if !unkept.is_empty() {
            bail!(
                "`{}` holds paths the system does not keep: {}; keep each in \
                 `locket.persistence`, or delete it from `{}`",
                persistence.root.display(),
                listed(&unkept),
                persistence.root.display()
            );
        }
    }
    Ok(before.reboots(&after))
}

/// Returns the layout of the system at `system`, as its `configuration.json` states it; a system
/// without the file states none.
///
/// # Errors
///
/// The file failing to read or to parse.
pub(crate) fn layout(system: &Path) -> Result<Layout> {
    let path = system.join(CONFIGURATION);
    let text = match fs_err::read_to_string(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Layout::default());
        }
        read => read?,
    };
    serde_json::from_str(&text)
        .with_context(|| format!("failed to read the layout of `{}`", path.display()))
}

/// Returns each entry below `root` a persistence check reads, as `root` names it below `/`: each
/// home's entries, `var/lib`'s, and `var`'s but `lib` and its [`VOLATILE`] ones, each only where
/// it holds data a reboot loses ([`holds_data`]); a directory that is absent holds none.
///
/// # Errors
///
/// A directory failing to read.
pub(crate) fn entries(root: &Path) -> Result<Vec<PathBuf>> {
    let listed = |directory: &Path| -> Result<Vec<PathBuf>> {
        match fs_err::read_dir(directory) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            read => read?
                .map(|entry| Ok(entry?.path()))
                .collect::<std::io::Result<_>>()
                .map_err(Into::into),
        }
    };
    let mut entries = Vec::new();
    for home in listed(&root.join("home"))? {
        entries.extend(listed(&home)?);
    }
    entries.extend(listed(&root.join("var/lib"))?);
    let var = listed(&root.join("var"))?.into_iter().filter(|entry| {
        let name = entry.file_name().unwrap_or_default();
        name != "lib" && !VOLATILE.iter().any(|volatile| name == *volatile)
    });
    entries.extend(var);
    let mut held = Vec::new();
    for entry in entries {
        if holds_data(&entry)? {
            let below = entry.strip_prefix(root).expect("an entry below the root");
            held.push(Path::new("/").join(below));
        }
    }
    Ok(held)
}

/// Returns whether `path` holds data a reboot loses anywhere in its tree: a file of nonzero
/// length, or a symbolic link, whose target is a name written there, but one into `/nix/store`,
/// which the system's activation writes. A tree of directories and empty files holds none: systemd
/// and NixOS create such paths at boot.
///
/// # Errors
///
/// An entry failing to read.
fn holds_data(path: &Path) -> Result<bool> {
    let metadata = fs_err::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Ok(!fs_err::read_link(path)?.starts_with(StorePath::DIR));
    }
    if metadata.is_dir() {
        for entry in fs_err::read_dir(path)? {
            if holds_data(&entry?.path())? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    Ok(metadata.len() > 0)
}

/// Returns `paths` as a message lists them: each in backticks, separated by commas.
pub(crate) fn listed(paths: &[PathBuf]) -> String {
    let listed: Vec<String> = (paths.iter())
        .map(|path| format!("`{}`", path.display()))
        .collect();
    listed.join(", ")
}

/// Activates `trial`'s system on `host`, reloads the host process, and waits `confirm` for the
/// trial's confirmation. A trial not confirmed in time fails with why the host process has not
/// confirmed it as the cause, where it recorded why.
async fn try_system(
    host: &impl Activation,
    state: &Path,
    trial: &Trial,
    confirm: Duration,
) -> Result<()> {
    let system = PathBuf::from(trial.system.store_path());
    host.activate(&system, "test").await?;
    host.reload().await.context("host process did not serve")?;
    let confirmed = match tokio::time::timeout(confirm, confirmed(state, trial)).await {
        Ok(confirmed) => confirmed,
        Err(_) => {
            let unconfirmed = format!("trial not confirmed within {confirm:?}");
            Err(match trial::reason(state) {
                Ok(Some(reason)) => anyhow!(reason).context(unconfirmed),
                Ok(None) => anyhow!(unconfirmed),
                Err(unread) => unread.context(unconfirmed),
            })
        }
    };
    confirmed.context("system not confirmed in the log")
}

/// Sets `host`'s profile to `system` and installs its boot entry. When the boot entry fails to
/// install, sets the profile back to the system it named.
async fn commit(host: &impl Activation, system: &StorePath) -> Result<()> {
    let committed = host.profiled()?;
    host.set_profile(system).await?;
    let installed = host.activate(&PathBuf::from(system), "boot").await;
    if installed.is_err() {
        host.set_profile(&committed).await?;
    }
    installed
}

/// The switch's transient unit, which converge starts and asks systemd about: the host process's
/// state directory, handed to the unit, and systemd's manager, connected at its first use.
#[derive(Debug, Clone)]
pub(crate) struct Launcher {
    /// The host process's state directory, which holds the trial.
    state: PathBuf,
    /// systemd's manager.
    manager: OnceCell<Manager>,
}

#[cfg(test)]
impl Launcher {
    /// Returns this launcher reaching systemd through `manager`.
    pub(crate) fn with_manager(self, manager: Manager) -> Self {
        Launcher {
            manager: OnceCell::new_with(Some(manager)),
            ..self
        }
    }
}

impl Launcher {
    /// Returns the launcher of the switch whose trial the state directory `state` holds.
    pub(crate) fn new(state: PathBuf) -> Self {
        Launcher {
            state,
            manager: OnceCell::new(),
        }
    }

    /// Returns systemd's manager, connecting to the system bus at the first call.
    async fn manager(&self) -> Result<&Manager> {
        self.manager.get_or_try_init(Manager::system).await
    }

    /// Starts `locket switch <system>` as the switch's transient unit, as `nixos-rebuild` starts
    /// `switch-to-configuration`, and returns once systemd has started it ([`Launcher::run`]).
    /// systemd holds one unit of the name, so a switch under way refuses the next.
    ///
    /// # Errors
    ///
    /// What [`Launcher::run`] returns.
    pub(crate) async fn start(&self, system: &System) -> Result<()> {
        info!(%system, "starting the switch");
        let args = ["switch".to_owned(), system.store_path().to_string()];
        self.run(SWITCH_UNIT, args)
            .await
            .with_context(|| format!("failed to start the switch to `{system}`"))
    }

    /// Starts `locket --version` as the transient unit [`CONFIRM_UNIT`], which prints the
    /// version and exits, through the call that starts a switch ([`Launcher::run`]), and returns
    /// once systemd has started it.
    ///
    /// # Errors
    ///
    /// What [`Launcher::run`] returns.
    pub(crate) async fn version(&self) -> Result<()> {
        self.run(CONFIRM_UNIT, ["--version".to_owned()]).await
    }

    /// Starts this program with `args` as the transient unit `unit`, with this unit's `PATH`,
    /// `LOCALE_ARCHIVE` and `NIXOS_NO_CHECK` and the state directory as its own, ordered before
    /// `locket.service`, so a shutdown stops it after this unit, and returns once its start job is
    /// done.
    ///
    /// # Errors
    ///
    /// systemd refusing the unit or failing to start it, and outlasting [`START`].
    async fn run(&self, unit: &str, args: impl IntoIterator<Item = String>) -> Result<()> {
        let program = std::env::current_exe().context("failed to find the path of this program")?;
        let program = program.into_os_string().into_string().map_err(|program| {
            anyhow!("invalid program path `{}`: not UTF-8", program.display())
        })?;
        let command = std::iter::once(program).chain(args).collect();
        let passed = ["PATH", "LOCALE_ARCHIVE", "NIXOS_NO_CHECK"].into_iter();
        let passed =
            passed.filter_map(|name| Some(format!("{name}={}", std::env::var(name).ok()?)));
        let state = format!("STATE_DIRECTORY={}", self.state.display());
        let environment = passed.chain([state]).collect();
        let manager = self.manager().await?;
        let before = vec![UNIT.to_owned()];
        tokio::time::timeout(START, manager.start(unit, command, environment, before))
            .await
            .with_context(|| format!("timed out starting `{unit}` after {START:?}"))?
    }

    /// Returns whether the switch's transient unit runs ([`ActiveState::is_running`](super::manager::ActiveState::is_running)).
    ///
    /// # Errors
    ///
    /// systemd failing to answer, and outlasting [`START`].
    pub(crate) async fn running(&self) -> Result<bool> {
        let manager = self.manager().await?;
        let state = tokio::time::timeout(START, manager.active_state(SWITCH_UNIT))
            .await
            .with_context(|| {
                format!("timed out reading the state of `{SWITCH_UNIT}` after {START:?}")
            })??;
        Ok(state.is_running())
    }
}

/// Returns once `trial`, as it was recorded unconfirmed, is recorded as confirmed.
///
/// # Errors
///
/// The trial failing to read, and the trial removed or replaced by another.
async fn confirmed(state: &Path, trial: &Trial) -> Result<()> {
    loop {
        match trial::recorded(state)? {
            Some(found) if found == *trial => {}
            Some(found) if found == trial.with(Phase::Confirmed) => return Ok(()),
            Some(_) => bail!("trial of `{}` replaced by another", trial.system),
            None => bail!("trial of `{}` removed", trial.system),
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Runs `command` to its exit within `deadline`, its output the unit's.
async fn run(command: &mut Command, deadline: Duration) -> Result<()> {
    let program = format!("{:?}", command.as_std());
    command.stdin(Stdio::null()).kill_on_drop(true);
    let status = tokio::time::timeout(deadline, command.status())
        .await
        .with_context(|| format!("{program} timed out after {deadline:?}"))?
        .with_context(|| format!("failed to run {program}"))?;
    if !status.success() {
        bail!("{program} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use expect_test::expect;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// The bound a test's switch waits for its confirmation, on paused time.
    const CONFIRM: Duration = Duration::from_secs(2);

    /// Why the host process of [`Restart::Fails`] has not confirmed the trial.
    const REASON: &str = "failed to connect to the nix daemon";

    /// What the host process does to the trial on the first reload: records its confirmation,
    /// leaves it unconfirmed, leaves it unconfirmed and records why ([`REASON`]), removes it, or
    /// records its confirmation and never answers, as when the switch is killed before it
    /// commits.
    #[derive(Debug, Clone, Copy)]
    enum Restart {
        Confirms,
        Starts,
        Fails,
        Removes,
        Kills,
    }

    /// A host whose programs record each call and act as the case needs: the host process on its
    /// first reload as `restart` says, and each activation of `failing`, `<name> <action>`, exits
    /// non-zero, the one of `blocking` first leaving the state directory unwritable.
    struct Host {
        dir: tempfile::TempDir,
        restart: Restart,
        failing: BTreeSet<&'static str>,
        blocking: Option<&'static str>,
        running: StorePath,
        reloaded: AtomicBool,
        /// Each activation, `<name> <action>`, and each `reload`, in order.
        calls: Mutex<Vec<String>>,
        /// The trial the last activation of each system read, by its name.
        read: Mutex<BTreeMap<String, Option<Trial>>>,
        /// The profile's generations, the newest last.
        generations: Mutex<Vec<StorePath>>,
        /// Each system's layout, by its name; a system not named states none.
        layouts: BTreeMap<&'static str, Layout>,
        /// The entries of the persistent root a check reads.
        entries: Vec<PathBuf>,
    }

    /// Returns the store path of the system `name`.
    fn store_path(name: &str) -> StorePath {
        format!("/nix/store/{}-{name}", "0".repeat(32))
            .parse()
            .expect("a store path")
    }

    /// Returns the name of the system at `path`.
    fn name(path: &Path) -> String {
        let file = path.file_name().expect("a store path").to_string_lossy();
        file.split_once('-').expect("a named path").1.to_owned()
    }

    impl Host {
        /// Returns a host whose process acts as `restart` says, whose profile and running system
        /// are `old`, and whose activations of `failing` fail.
        fn new(restart: Restart, failing: &[&'static str]) -> Host {
            let host = Host {
                dir: tempfile::tempdir().expect("a directory"),
                restart,
                failing: failing.iter().copied().collect(),
                blocking: None,
                running: store_path("old"),
                reloaded: AtomicBool::new(false),
                calls: Mutex::default(),
                read: Mutex::default(),
                generations: Mutex::new(vec![store_path("old")]),
                layouts: BTreeMap::new(),
                entries: Vec::new(),
            };
            fs_err::create_dir(host.state()).expect("a state directory");
            host
        }

        fn state(&self) -> PathBuf {
            self.dir.path().join("state")
        }

        /// Replaces the state directory with a file, so no trial records, or puts it back.
        fn block(&self, blocked: bool) {
            let held = self.dir.path().join("held");
            if blocked {
                fs_err::rename(self.state(), &held).expect("the state directory");
                fs_err::write(self.state(), "").expect("a file in its place");
            } else {
                fs_err::remove_file(self.state()).expect("the file");
                fs_err::rename(&held, self.state()).expect("the state directory");
            }
        }

        /// Switches the host to the system `name`.
        async fn switch(&self, name: &str) -> Result<()> {
            let system = nix::test_utils::system(store_path(name));
            let running = PathBuf::from(&self.running);
            switch(self, &self.state(), system, &running, CONFIRM).await
        }

        fn trial(&self) -> Option<Trial> {
            trial::recorded(&self.state()).expect("the trial")
        }

        /// Returns the error the failed trial of the system `name` holds.
        fn failure(&self, name: &str) -> String {
            match self.trial() {
                Some(Trial {
                    system,
                    phase: Phase::Failed(reason),
                }) if *system.store_path() == store_path(name) => reason,
                left => panic!("expected the failed trial of `{name}`, found {left:?}"),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("the calls").clone()
        }

        fn read_by(&self, name: &str) -> Option<Trial> {
            self.read.lock().expect("the reads")[name].clone()
        }

        fn profiled(&self) -> Vec<StorePath> {
            self.generations.lock().expect("the profile").clone()
        }
    }

    impl Activation for Host {
        async fn sync(&self) -> Result<()> {
            Ok(())
        }

        async fn activate(&self, system: &Path, action: &str) -> Result<()> {
            let call = format!("{} {action}", name(system));
            let read = trial::recorded(&self.state()).ok().flatten();
            self.read
                .lock()
                .expect("the reads")
                .insert(name(system), read);
            self.calls.lock().expect("the calls").push(call.clone());
            if self.blocking == Some(call.as_str()) {
                self.block(true);
            }
            if self.failing.contains(call.as_str()) {
                bail!("`{call}` exited with 1");
            }
            Ok(())
        }

        async fn reload(&self) -> Result<()> {
            self.calls
                .lock()
                .expect("the calls")
                .push(String::from("reload"));
            if self.reloaded.swap(true, Ordering::SeqCst) {
                return Ok(());
            }
            let state = self.state();
            let confirm = || {
                let trial = trial::recorded(&state)
                    .expect("the trial")
                    .expect("a trial");
                trial::record(&state, &trial.with(Phase::Confirmed)).expect("the confirmation");
            };
            match self.restart {
                Restart::Confirms => confirm(),
                Restart::Starts => {}
                Restart::Fails => trial::record_reason(&state, REASON).expect("the reason"),
                Restart::Removes => trial::remove(&state).expect("the trial removed"),
                Restart::Kills => {
                    confirm();
                    std::future::pending::<()>().await;
                }
            }
            Ok(())
        }

        fn profiled(&self) -> Result<StorePath> {
            let generations = self.generations.lock().expect("the profile");
            Ok(generations.last().expect("a generation").clone())
        }

        async fn set_profile(&self, system: &StorePath) -> Result<()> {
            self.generations
                .lock()
                .expect("the profile")
                .push(system.clone());
            Ok(())
        }

        fn layout(&self, system: &Path) -> Result<Layout> {
            let layout = self.layouts.get(name(system).as_str());
            Ok(layout.cloned().unwrap_or_default())
        }

        fn entries(&self, _: &Persistence) -> Result<Vec<PathBuf>> {
            Ok(self.entries.clone())
        }

        async fn reboot(&self) -> Result<Infallible> {
            self.calls
                .lock()
                .expect("the calls")
                .push(String::from("reboot"));
            std::future::pending().await
        }
    }

    /// Returns the layout of `mounts`, each a mount point bound from below `/pool`, keeping
    /// `kept` on `/pool` when it holds any.
    fn layout(mounts: &[&str], kept: &[&str]) -> Layout {
        let mounts = mounts.iter().map(|at| {
            let mount = protocol::persistence::Mount {
                what: format!("/pool{at}"),
                kind: String::from("none"),
                options: String::from("bind"),
            };
            ((*at).to_owned(), mount)
        });
        let persistence = (!kept.is_empty()).then(|| Persistence {
            root: PathBuf::from("/pool"),
            kept: kept.iter().map(PathBuf::from).collect(),
        });
        Layout {
            mounts: mounts.collect(),
            persistence,
        }
    }

    // A system that drops a mount of the running one is committed before it is tried, and the
    // host reboots into it: the switch sets the profile, installs the boot entry and reboots,
    // activating nothing in place, and leaves the trial unconfirmed for the process that boots
    // the system; it does not end before the reboot ends it.
    #[tokio::test(start_paused = true)]
    async fn a_dropped_mount_reboots_into_the_committed_system() {
        let host = Host {
            layouts: BTreeMap::from([
                ("old", layout(&["/nix", "/var"], &[])),
                ("new", layout(&["/nix"], &[])),
            ]),
            ..Host::new(Restart::Confirms, &[])
        };
        let ended = tokio::time::timeout(Duration::from_mins(10), host.switch("new")).await;
        assert!(ended.is_err(), "the switch ends at the reboot");
        assert_eq!(host.profiled(), [store_path("old"), store_path("new")]);
        assert_eq!(host.calls(), ["new boot", "reboot"]);
        let new = nix::test_utils::system(store_path("new"));
        assert_eq!(host.trial(), Some(Trial::new(new)));
    }

    // A system that keeps paths is refused while its persistent root holds an entry no kept path
    // holds: nothing of it is activated, and the failure names every such entry.
    #[tokio::test(start_paused = true)]
    async fn an_unkept_entry_refuses_the_switch() {
        let host = Host {
            layouts: BTreeMap::from([
                ("old", layout(&["/nix", "/var"], &[])),
                (
                    "new",
                    layout(&["/nix"], &["/var/lib/nixos", "/home/dyl/code"]),
                ),
            ]),
            entries: [
                "/var/lib/nixos",
                "/var/lib/stalwart",
                "/home/dyl/code",
                "/home/dyl/.cache",
            ]
            .map(PathBuf::from)
            .to_vec(),
            ..Host::new(Restart::Starts, &[])
        };
        let error = host.switch("new").await.expect_err("a refused switch");
        assert_eq!(host.profiled(), [store_path("old")]);
        assert_eq!(host.calls(), ["old test", "reload"]);
        assert_eq!(host.failure("new"), format!("{error:#}"));
        expect!["`/pool` holds paths the system does not keep: `/home/dyl/.cache`, `/var/lib/stalwart`; keep each in `locket.persistence`, or delete it from `/pool`"].assert_eq(&host.failure("new"));
    }

    // A check reads each home's entries, `var/lib`'s, and `var`'s but `lib` and the volatile
    // ones, each as the root names it below `/`, where it holds data: a nonzero file anywhere in
    // its tree, or a link but one into the store. Empty directories and empty files are not
    // named, and an absent directory holds none.
    #[test]
    fn a_check_reads_the_entries_of_homes_and_var_that_hold_data() {
        let root = tempfile::tempdir().expect("a directory");
        for directory in [
            "home/dyl/code/locket/src",
            "home/dyl/.cache/empty",
            "var/lib/nixos",
            "var/lib/machines",
            "var/db",
            "var/log",
            "var/cache",
            "var/tmp",
            "nix/store",
        ] {
            fs_err::create_dir_all(root.path().join(directory)).expect("a directory");
        }
        let write = |path: &str, text: &str| {
            fs_err::write(root.path().join(path), text).expect("a file");
        };
        write("home/dyl/code/locket/src/main.rs", "fn main() {}");
        write("home/dyl/.claude.json", "");
        write("var/lib/logrotate.status", "");
        write("var/.updated", "");
        write("var/log/messages", "booted");
        write("var/cache/index", "cached");
        let link = |target: &str, path: &str| {
            std::os::unix::fs::symlink(target, root.path().join(path)).expect("a link");
        };
        link("/nix/store/0000-profile", "home/dyl/.nix-profile");
        link("/home/dyl/code", "home/dyl/src");
        let mut read = entries(root.path()).expect("the entries");
        read.sort();
        let expected = ["/home/dyl/code", "/home/dyl/src", "/var/log"].map(PathBuf::from);
        assert_eq!(read, expected);
        let empty = tempfile::tempdir().expect("a directory");
        assert_eq!(
            entries(empty.path()).expect("no entries"),
            Vec::<PathBuf>::new()
        );
    }

    // A switch records its trial, tries the system, and once the host process records the trial
    // as confirmed, sets the profile, installs the boot entry and reloads the host process, which
    // finds the confirmed trial of the system its profile names.
    #[tokio::test(start_paused = true)]
    async fn confirmed_switch_commits_the_new_system() {
        let host = Host::new(Restart::Confirms, &[]);
        host.switch("new").await.expect("the switch");
        assert_eq!(host.profiled(), [store_path("old"), store_path("new")]);
        let new = nix::test_utils::system(store_path("new"));
        assert_eq!(host.trial(), Some(Trial::new(new).with(Phase::Confirmed)));
        assert_eq!(host.read_by("new"), host.trial());
        assert_eq!(host.calls(), ["new test", "reload", "new boot", "reload"]);
    }

    // A switch whose trial is not confirmed, because the trial was removed while it waited or
    // the host process never confirmed it within the deadline, commits nothing: the switch
    // records the failure and returns to the system that was running.
    #[tokio::test(start_paused = true)]
    async fn unconfirmed_trial_commits_nothing() {
        for restart in [Restart::Removes, Restart::Starts] {
            let host = Host::new(restart, &[]);
            host.switch("new").await.expect_err("a failed switch");
            assert_eq!(host.profiled(), [store_path("old")]);
            host.failure("new");
            assert_eq!(host.read_by("old"), host.trial());
            assert_eq!(host.calls(), ["new test", "reload", "old test", "reload"]);
        }
    }

    // A switch that ends once the host process confirmed its trial commits nothing and leaves the
    // confirmed trial, which the host process reports as a system the switch did not commit.
    #[tokio::test(start_paused = true)]
    async fn switch_ended_before_its_commit_leaves_the_confirmed_trial() {
        let host = Host::new(Restart::Kills, &[]);
        let ended = tokio::time::timeout(Duration::from_mins(10), host.switch("new")).await;
        assert!(ended.is_err(), "the switch ends at its reload");
        assert_eq!(host.profiled(), [store_path("old")]);
        let new = nix::test_utils::system(store_path("new"));
        assert_eq!(host.trial(), Some(Trial::new(new).with(Phase::Confirmed)));
        assert_eq!(host.calls(), ["new test", "reload"]);
    }

    // A switch whose trial fails to record activates nothing and changes nothing.
    #[tokio::test(start_paused = true)]
    async fn a_trial_that_fails_to_record_activates_nothing() {
        let host = Host::new(Restart::Confirms, &[]);
        host.block(true);
        host.switch("new").await.expect_err("a failed switch");
        assert_eq!(host.profiled(), [store_path("old")]);
        assert!(host.calls().is_empty(), "{:?}", host.calls());
    }

    // A switch whose activation fails activates the system that was running, leaves the profile
    // alone, and records the failure for the restarted host process to report. The failure is
    // recorded by the time the way back's activation runs, which starts the process that reads
    // it.
    #[tokio::test(start_paused = true)]
    async fn failed_switch_returns_to_the_running_system() {
        let host = Host::new(Restart::Starts, &["new test"]);
        host.switch("new").await.expect_err("a failed switch");
        assert_eq!(host.profiled(), [store_path("old")]);
        host.failure("new");
        assert_eq!(host.read_by("old"), host.trial());
        assert_eq!(host.calls(), ["new test", "old test", "reload"]);
    }

    // A failed switch whose failure cannot be recorded, as on a full disk, still activates the
    // system that was running and reloads the host process, and says what it could not record.
    // The trial stays as the switch recorded it, unconfirmed.
    #[tokio::test(start_paused = true)]
    async fn unrecorded_failure_still_returns_to_the_running_system() {
        let host = Host {
            blocking: Some("new test"),
            ..Host::new(Restart::Starts, &["new test"])
        };
        host.switch("new").await.expect_err("a failed switch");
        host.block(false);
        assert_eq!(host.profiled(), [store_path("old")]);
        assert_eq!(host.calls(), ["new test", "old test", "reload"]);
        let new = nix::test_utils::system(store_path("new"));
        assert_eq!(host.trial(), Some(Trial::new(new)));
    }

    // Two failed switches in a row each return to the system the host ran before both, and
    // neither enters the profile.
    #[tokio::test(start_paused = true)]
    async fn two_failed_switches_return_to_the_first_system() {
        let host = Host::new(Restart::Starts, &["one test", "two test"]);
        for system in ["one", "two"] {
            host.switch(system).await.expect_err("a failed switch");
            assert_eq!(host.profiled(), [store_path("old")]);
        }
        host.failure("two");
        assert_eq!(
            host.calls(),
            [
                "one test", "old test", "reload", "two test", "old test", "reload"
            ]
        );
    }

    // A confirmed switch whose boot entry fails to install returns to the system that was
    // running, sets the profile back to it, and records the failure for the host process to
    // report.
    #[tokio::test(start_paused = true)]
    async fn failed_commit_returns_to_the_running_system() {
        let host = Host::new(Restart::Confirms, &["new boot"]);
        host.switch("new").await.expect_err("a failed switch");
        let generations = [store_path("old"), store_path("new"), store_path("old")];
        assert_eq!(host.profiled(), generations);
        host.failure("new");
        assert_eq!(host.read_by("old"), host.trial());
        assert_eq!(
            host.calls(),
            ["new test", "reload", "new boot", "old test", "reload"]
        );
    }

    // A failed switch whose way back fails too leaves the one record of the switch's failure, as
    // the way back's activation read it, and says that the way back failed.
    #[tokio::test(start_paused = true)]
    async fn failed_switch_back_leaves_the_one_record() {
        let host = Host {
            running: store_path("stuck"),
            ..Host::new(Restart::Starts, &["new test", "stuck test"])
        };
        host.switch("new").await.expect_err("a failed switch");
        host.failure("new");
        assert_eq!(host.read_by("stuck"), host.trial());
    }

    // What a failed switch says, in the trial's record for the host process and in the error the
    // switch returns, for each way a switch fails.
    #[tokio::test(start_paused = true)]
    async fn failures_render() {
        let mut rendered = String::new();
        let mut scenario = async |case: &str, host: Host| {
            let error = host.switch("new").await.expect_err("a failed switch");
            rendered.push_str(&format!("{case}\n  error: {error:#}\n"));
            if host.blocking.is_none() {
                rendered.push_str(&format!("  recorded: {}\n", host.failure("new")));
            }
        };
        scenario("a trial removed", Host::new(Restart::Removes, &[])).await;
        scenario(
            "activation fails",
            Host::new(Restart::Starts, &["new test"]),
        )
        .await;
        scenario("never confirmed", Host::new(Restart::Starts, &[])).await;
        scenario(
            "never confirmed, the host process saying why",
            Host::new(Restart::Fails, &[]),
        )
        .await;
        let earlier = Host::new(Restart::Starts, &[]);
        trial::record_reason(&earlier.state(), REASON).expect("an earlier trial's reason");
        scenario("never confirmed, after an earlier trial's reason", earlier).await;
        scenario(
            "boot entry fails",
            Host::new(Restart::Confirms, &["new boot"]),
        )
        .await;
        scenario(
            "the way back fails",
            Host {
                running: store_path("stuck"),
                ..Host::new(Restart::Starts, &["new test", "stuck test"])
            },
        )
        .await;
        scenario(
            "the failure is unrecorded",
            Host {
                blocking: Some("new test"),
                ..Host::new(Restart::Starts, &["new test"])
            },
        )
        .await;
        expect![[r#"
            a trial removed
              error: system not confirmed in the log: trial of `/nix/store/00000000000000000000000000000000-new` removed
              recorded: system not confirmed in the log: trial of `/nix/store/00000000000000000000000000000000-new` removed
            activation fails
              error: `new test` exited with 1
              recorded: `new test` exited with 1
            never confirmed
              error: system not confirmed in the log: trial not confirmed within 2s
              recorded: system not confirmed in the log: trial not confirmed within 2s
            never confirmed, the host process saying why
              error: system not confirmed in the log: trial not confirmed within 2s: failed to connect to the nix daemon
              recorded: system not confirmed in the log: trial not confirmed within 2s: failed to connect to the nix daemon
            never confirmed, after an earlier trial's reason
              error: system not confirmed in the log: trial not confirmed within 2s
              recorded: system not confirmed in the log: trial not confirmed within 2s
            boot entry fails
              error: failed to commit the confirmed system: `new boot` exited with 1
              recorded: failed to commit the confirmed system: `new boot` exited with 1
            the way back fails
              error: failed to switch back to `/nix/store/00000000000000000000000000000000-stuck`: `stuck test` exited with 1: `new test` exited with 1
              recorded: `new test` exited with 1
            the failure is unrecorded
              error: failed to record the failure: Not a directory (os error 20): `new test` exited with 1
        "#]].assert_eq(&rendered);
    }
}
