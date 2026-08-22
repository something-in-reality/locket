//! The machine edge, in two halves. The blocking half realises a closure into
//! /nix/store and switches the system to it, running in its own process,
//! called by genesis before the runtime exists and by the `belmont-nixos
//! switch` subcommand otherwise. The async half ([`Switch`]) launches that
//! subcommand as a transient systemd unit and reads its outcome back by
//! observation.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use protocol::StorePath;

/// How long a switch may run before systemd fails it as `timeout`.
///
/// Generous for a whole system pulled over a slow wire, finite for a hung one,
/// which the retry tick then re-derives.
///
/// A switch is realise, profile, activate.
const SWITCH_DEADLINE: Duration = Duration::from_hours(1);

/// How many journal lines are carried into a Failed detail.
const JOURNAL_TAIL: u32 = 15;

/// The longest detail a Failed carries. The journal's newest end wins.
const DETAIL_MAX: usize = 2000;

/// Every transient switch unit matches this. It is what a clear addresses.
const UNIT_GLOB: &str = "belmont-switch-*.service";

/// The system profile: the commit point of a converge.
///
/// [`set_profile`] writes it and [`crate::genesis`] reads its absence as "this
/// machine has never owned a generation", so the two must be the same path. A
/// write and a read that disagree either make genesis due on every boot (a full
/// `switch-to-configuration boot` before the mesh binds) or never due (store
/// paths never enter the nix db, and every Deploy publishes Failed forever).
pub(crate) const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The `LoadState` of a name the manager holds no unit under.
///
/// Every other answer is a unit in hand, whatever state it is in.
const NOT_FOUND: &str = "not-found";

/// Realises the closure, records the generation and activates. Every deploy
/// takes the same steps.
///
/// This is the body of the `belmont-nixos switch` subcommand, so the daemon
/// that launched the unit is free to die under the activation it asked for.
///
/// The argument is a parsed store path, so the binary this runs is one nix's
/// own grammar names and the path it comes from cannot be anything else.
///
/// The generation's secrets are not opened here. Activation restarts this
/// host's daemon whenever the sealed placements move, and the daemon opens
/// them as it starts, which is also what a boot into an unchanged generation
/// needs ([`crate::secrets`]).
pub(crate) fn apply(toplevel: &StorePath) -> Result<()> {
    let toplevel = PathBuf::from(toplevel);
    realise(&toplevel)?;
    set_profile(&toplevel)?;
    switch_to(&toplevel, false)
}

/// Registers a shipped closure with nix: `nix-store --load-db`, fed the
/// registration the pool carries.
///
/// Additive: paths already registered stay registered, so replaying it costs
/// nothing.
pub(crate) fn register(registration: File) -> Result<()> {
    run(
        Command::new("nix-store")
            .arg("--load-db")
            .stdin(Stdio::from(registration)),
        "nix-store --load-db",
    )
}

/// Ensures `toplevel` is present in the local store, substituting when it is
/// not.
///
/// nix queries its substituters for the fetch, and the first is this daemon's
/// own loopback cache, which reads through the mesh.
fn realise(toplevel: &Path) -> Result<()> {
    if toplevel.exists() {
        return Ok(());
    }
    run(
        Command::new("nix-store").arg("--realise").arg(toplevel),
        "realising the closure",
    )
}

/// Records the generation.
///
/// The system profile is what makes a closure this machine's own: boot entries
/// render from it, and its presence is the mark genesis reads.
pub(crate) fn set_profile(toplevel: &Path) -> Result<()> {
    run(
        Command::new("nix-env")
            .args(["--profile", PROFILE, "--set"])
            .arg(toplevel),
        "setting the system profile",
    )
}

/// Switches into the configuration.
///
/// `install_bootloader` is genesis's ask, NixOS's own switch for an ESP that
/// has never held the loader; every later switch updates what genesis
/// installed. Safe to run before any generation exists: systemd-boot's
/// auto-entries still reach the removable-path UKI.
pub(crate) fn switch_to(toplevel: &Path, install_bootloader: bool) -> Result<()> {
    let mut cmd = Command::new(toplevel.join("bin/switch-to-configuration"));
    cmd.arg("switch");
    if install_bootloader {
        cmd.env("NIXOS_INSTALL_BOOTLOADER", "1");
    }
    run(&mut cmd, "switch-to-configuration")
}

/// Runs to completion with output inherited, bailing on a nonzero exit. The
/// journal is where a switch logs.
fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}

/// One read of the switch units: the observable state of the transient
/// attempt, from which a pass derives what to publish and whether to act.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SwitchStatus {
    // The three observations a pass derives from, each read from the same
    // `list-units` answer.
    /// A switch unit is running, so the system is mid-mutation.
    ///
    /// The pass returns without acting and the next pass reads the outcome.
    pub running: bool,
    /// The asked closure's attempt failed: the unit result and journal
    /// tail, carried in a Failed.
    pub failed: Option<String>,
    /// Any switch unit is loaded at all, failed instances included, whoever
    /// they belonged to.
    ///
    /// A converged pass clears these, because a lingering failed unit turns
    /// every later activation's exit code to 4.
    pub loaded: bool,
}

/// The machine as a pass observes and drives it.
///
/// The generation on the disk, one read of the switch attempt for a closure,
/// the clearing of dead attempts, the start of one.
///
/// [`Systemd`] is the real one; a pass test substitutes its own.
pub(crate) trait Switch: Send + Sync {
    /// Returns the generation the machine is running.
    ///
    /// `None` when the question cannot be answered, and when what it is
    /// running is no store path.
    fn current(&self) -> Option<StorePath>;

    /// Returns one read of the switch attempt for `closure`.
    fn status(&self, closure: &StorePath) -> impl Future<Output = Result<SwitchStatus>> + Send;

    /// Clears every dead switch attempt from the manager's memory.
    fn clear(&self) -> impl Future<Output = Result<()>> + Send;

    /// Starts the switch to `closure`.
    fn start(&self, closure: &StorePath) -> impl Future<Output = Result<()>> + Send;
}

/// The real machine: the /run symlink, and systemctl, systemd-run and
/// journalctl driven asynchronously so no pass blocks the runtime on a
/// subprocess.
///
/// PID 1 owns the transient unit, so switch-to-configuration stopping this
/// daemon mid-activation, which is what deploying the daemon means, leaves the
/// switch running to completion. The systemd contract underneath, verified
/// against
/// v258 on the pinned nixpkgs: a transient service without `--collect` stays
/// loaded in `failed` state, its `Result`/`ExecMainStatus` and journal
/// readable until `reset-failed` unloads it; a unit that succeeds unloads
/// itself, so success is read from the disk (`current == deployed`), never
/// from the unit; a loaded name refuses `systemd-run` reuse, so every start
/// clears first; `RuntimeMaxSec` fails a hung switch as `timeout`, and needs
/// `Type=exec` because oneshot ignores it; a name's `LoadState` is the
/// manager's record of whether a unit exists under it, so a refusal is read from
/// the name rather than from `systemd-run`'s message; switch-to-configuration
/// touches only units whose fragments live under /etc/systemd/system, so the
/// transient unit survives the activation it performs; and a lingering
/// failed unit turns every later activation's exit code to 4, which is why a
/// converged pass clears failed instances too.
#[derive(Debug)]
pub(crate) struct Systemd;

impl Switch for Systemd {
    /// Returns the generation the machine is running, by observation. `None`
    /// when the question cannot be answered.
    fn current(&self) -> Option<StorePath> {
        StorePath::try_from(std::fs::read_link("/run/current-system").ok()?.as_path()).ok()
    }

    /// Returns one read of the switch attempt for `closure`.
    ///
    /// One `list-units` over the switch glob decides everything cheap; the
    /// asked unit failing is the one case that reads deeper, taking its result
    /// and journal tail before any clear destroys them. Every loaded unit that
    /// has not failed reads as running: `--no-block` leaves the just-enqueued
    /// unit `inactive` with a pending job for a moment, and a pass landing in
    /// that window returns without acting.
    async fn status(&self, closure: &StorePath) -> Result<SwitchStatus> {
        let listing = systemctl(&["list-units", UNIT_GLOB, "--all", "--plain", "--no-legend"])
            .await
            .context("listing the switch units")?;
        let units = parse_units(&listing);
        let mine = unit_name(closure);
        let mut status = SwitchStatus {
            loaded: !units.is_empty(),
            ..SwitchStatus::default()
        };
        for (unit, active) in &units {
            if active != "failed" {
                status.running = true;
            }
            if *unit == mine && active == "failed" {
                status.failed = Some(failure_detail(unit).await);
            }
        }
        Ok(status)
    }

    /// Clears every dead switch attempt from the manager's memory.
    ///
    /// The glob matches in-memory units only and matching nothing is silent
    /// success, so the clear is idempotent; a running unit is untouched by
    /// `reset-failed`.
    async fn clear(&self) -> Result<()> {
        systemctl(&["reset-failed", UNIT_GLOB])
            .await
            .context("clearing the switch units")?;
        Ok(())
    }

    /// Clears, then hands the switch to PID 1.
    ///
    /// This binary's own `switch` subcommand as a transient unit the daemon
    /// does not parent, named for the closure so the restarted daemon finds the
    /// attempt it left.
    ///
    /// A unit already loaded under that name is an attempt already in hand,
    /// and so a success: the pass and the enqueue can race by a moment.
    async fn start(&self, closure: &StorePath) -> Result<()> {
        self.clear().await?;
        let unit = unit_name(closure);
        let exe = std::env::current_exe().context("resolving this daemon's own binary")?;
        let mut cmd = tokio::process::Command::new("systemd-run");
        cmd.args([
            format!("--unit={unit}"),
            format!("--description=belmont switch to {closure}"),
            "--no-block".into(),
            "--quiet".into(),
            "--property=Type=exec".into(),
            format!("--property=RuntimeMaxSec={}", SWITCH_DEADLINE.as_secs()),
            // The safety line under the normal death: activation stops this
            // daemon before it starts the new one, and a switch killed in
            // that window by the runtime deadline or the OOM killer would
            // otherwise leave the host daemonless with nothing to retry.
            // Runs however the unit ends; starting a running daemon is a
            // no-op.
            "--property=ExecStopPost=systemctl start belmont-nixos.service".into(),
        ]);
        // The unit inherits this daemon's PATH: nix for the realise, and the
        // toplevel's own switch-to-configuration by absolute path.
        if let Some(path) = std::env::var_os("PATH") {
            let mut setenv = std::ffi::OsString::from("--setenv=PATH=");
            setenv.push(path);
            cmd.arg(setenv);
        }
        cmd.arg(exe).arg("switch").arg(closure.to_string());
        let output = cmd
            .output()
            .await
            .context("running systemd-run for the switch")?;
        if !output.status.success() {
            // A name already loaded is an attempt already in hand, because the
            // pass and the enqueue race by a moment. The manager's `LoadState`
            // for the name settles which refusal this is, where systemd-run
            // offers prose alone.
            let shown = systemctl(&["show", &unit, "--property=LoadState"])
                .await
                .unwrap_or_default();
            if !loaded(&shown) {
                bail!(
                    "systemd-run refused the switch unit: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
        Ok(())
    }
}

/// Returns one systemctl invocation's stdout, nonzero exits refused by name.
async fn systemctl(args: &[&str]) -> Result<String> {
    let output = tokio::process::Command::new("systemctl")
        .args(args)
        .output()
        .await
        .with_context(|| format!("running systemctl {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "systemctl {} exited with {}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Returns the failed unit's diagnostics: its result properties and the
/// journal's tail from the newest invocation.
///
/// Best-effort by design: a machine that cannot read them still reports the
/// failure itself.
async fn failure_detail(unit: &str) -> String {
    let shown = systemctl(&[
        "show",
        unit,
        "--property=Result,ExecMainStatus,ExecMainCode",
    ])
    .await
    .unwrap_or_default();
    let properties = parse_show(&shown);
    let result = properties.get("Result").map_or("unknown", |s| s.as_str());
    let status = properties.get("ExecMainStatus").map_or("?", |s| s.as_str());
    let journal = tokio::process::Command::new("journalctl")
        .args([
            "-u",
            unit,
            "--invocation=0",
            "-n",
            &JOURNAL_TAIL.to_string(),
            "--no-pager",
            "-o",
            "cat",
        ])
        .output()
        .await
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_default();
    truncate_detail(&format!(
        "{unit}: result={result} status={status}; journal: {journal}"
    ))
}

/// Returns whether a `systemctl show --property=LoadState` reports a unit
/// the manager holds.
///
/// Asking is free of consequence: a name never loaded answers [`NOT_FOUND`],
/// and the stub that answer leaves behind is pristine, so `systemd-run` still
/// takes the name afterwards. A systemctl that answered nothing at all claims
/// nothing.
fn loaded(shown: &str) -> bool {
    parse_show(shown)
        .get("LoadState")
        .is_some_and(|state| state != NOT_FOUND)
}

/// Returns the unit a closure's switch runs as, named by the store hash, so
/// a restarted daemon finds the attempt its predecessor left, and two
/// closures' attempts can never be confused for one another.
fn unit_name(closure: &StorePath) -> String {
    format!("belmont-switch-{}.service", closure.digest())
}

/// Returns `list-units --plain --no-legend` rows as (unit, active).
///
/// The columns are UNIT LOAD ACTIVE SUB…, whitespace-split, stable whether or
/// not the job column appears behind them.
fn parse_units(listing: &str) -> Vec<(String, String)> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let unit = fields.next()?;
            let _load = fields.next()?;
            let active = fields.next()?;
            Some((unit.to_owned(), active.to_owned()))
        })
        .collect()
}

/// Returns `systemctl show` output read as one `Key=Value` per line.
fn parse_show(shown: &str) -> BTreeMap<String, String> {
    shown
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// Caps a detail at [`DETAIL_MAX`], keeping the newest end.
///
/// The journal's last lines are where a failure names itself.
fn truncate_detail(detail: &str) -> String {
    let over = detail.len().saturating_sub(DETAIL_MAX);
    if over == 0 {
        return detail.to_owned();
    }
    let mut start = over;
    while !detail.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &detail[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    // The store hash is stable across the daemon's death, distinct across
    // closures, and valid as a unit name. A closure is a parsed store path, so
    // the digest is thirty-two nixbase32 characters and the name is total.
    #[test]
    fn unit_is_named_by_the_store_hash() {
        let closure: StorePath =
            "/nix/store/pp8rjcdv7d9mm9nwlnyxayi8r250i5iy-nixos-system-dev-3-25.11"
                .parse()
                .expect("a store path");
        assert_eq!(
            unit_name(&closure),
            "belmont-switch-pp8rjcdv7d9mm9nwlnyxayi8r250i5iy.service"
        );
    }

    // The parse reads the first three columns and survives the job column
    // appearing behind them.
    #[test]
    fn list_units_rows_parse_to_unit_and_active() {
        let listing = "belmont-switch-aaa.service loaded failed failed belmont switch to /nix/store/aaa-x\n\
                       belmont-switch-bbb.service loaded active running start belmont switch to /nix/store/bbb-x\n";
        assert_eq!(
            parse_units(listing),
            [
                ("belmont-switch-aaa.service".into(), "failed".into()),
                ("belmont-switch-bbb.service".into(), "active".into()),
            ]
        );
        assert_eq!(parse_units(""), []);
    }

    // The enqueue race is read from the manager rather than from prose. A name
    // it holds, in whatever state, is an existing attempt; a name it has never
    // heard of is not. A systemctl that could not answer claims nothing, so the
    // refusal surfaces.
    #[test]
    fn existing_unit_is_read_from_the_load_state() {
        assert!(loaded("LoadState=loaded\n"));
        assert!(loaded("LoadState=masked\n"));
        assert!(!loaded(&format!("LoadState={NOT_FOUND}\n")));
        assert!(!loaded(""));
    }

    #[test]
    fn show_output_parses_to_properties() {
        let shown = "Result=exit-code\nExecMainStatus=1\nExecMainCode=1\n";
        let properties = parse_show(shown);
        assert_eq!(properties["Result"], "exit-code");
        assert_eq!(properties["ExecMainStatus"], "1");
    }

    // The newest end is where the failure names itself, and the cut lands on a
    // character boundary.
    #[test]
    fn detail_keeps_its_newest_end() {
        let long = format!("{}THE END", "α".repeat(DETAIL_MAX));
        let cut = truncate_detail(&long);
        assert!(cut.len() <= DETAIL_MAX + '…'.len_utf8());
        assert!(cut.ends_with("THE END"));
        assert!(cut.starts_with('…'));
        assert_eq!(truncate_detail("short"), "short");
    }
}
