//! `nixos`: switches a NixOS host to its declared system, with a trial that reverts a switch not
//! confirmed.
//!
//! It watches `locket:declaration@1` and `locket:run@1`. Each round reads the newest declaration,
//! the run of the host's system, the host's newest switch, and what the host runs, and takes the
//! step `switch::next` returns: it installs the system's closure from `blob` through
//! `nix-daemon --stdio`, tries it, confirms it, reverts it, or publishes the switch's outcome. It
//! publishes once a switch is under way and once with its outcome, and does not try a system
//! again once it has one.
//!
//! Its grant `proc` names `nix-daemon`, `readlink`, `sync`, `systemctl`, `systemd-run`,
//! `nix-env` and `/nix/var/nix/profiles/system/bin/switch-to-configuration`, which it runs as
//! root.

mod switch;

use std::time::Duration;

use locket::Client;
use locket::log::Expected;
use locket::nix::Switch;
use nix_store::proc::output;
use nix_store::reconcile::{self, Cursor, Switching};

use crate::switch::{ACTIVATION, CONFIRM, Observed, Step, TRIAL, Unit};

locket::component! {
    "wasi:cli/run" => run,
}

/// The system profile, which names the system the host boots.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs.
const CURRENT: &str = "/run/current-system";

/// The profile's `switch-to-configuration`, which installs its boot entry, and which the trial
/// reverts with.
const BOOT: &str = "/nix/var/nix/profiles/system/bin/switch-to-configuration";

/// The wait before a round reads again a host a unit is changing.
const POLL: Duration = Duration::from_secs(5);

/// Switches the host to the system the newest declaration states, for as long as the component
/// runs.
async fn run() -> Result<(), ()> {
    match reconcile::run("nixos", async |cursor: &mut Cursor| {
        round(&WORLD, cursor).await
    })
    .await {}
}

/// Takes the next step toward the declared system.
async fn round(client: &impl Client, cursor: &mut Cursor) -> nix_store::Result<()> {
    let Some(read) = Switching::read(client, cursor).await? else {
        return cursor.changed(client).await;
    };
    let observed = observe().await?;
    let Switching {
        host,
        declaration,
        run,
        switch,
        ..
    } = &read;
    match switch::next(declaration, host, run.as_ref(), switch.as_ref(), &observed) {
        Step::Wait => cursor.changed(client).await,
        Step::Poll => {
            reconcile::sleep(POLL).await;
            Ok(())
        }
        Step::Try { system, closure } => {
            let mut daemon = nix_store::proc::daemon().await?;
            nix_store::blob::install(client, &mut daemon, &closure).await?;
            let under_way = Switch {
                host: host.clone(),
                system: system.clone(),
                result: None,
            };
            let Ok(offset) = client.publish_if(&under_way, read.expected).await? else {
                return Ok(());
            };
            if let Err(failure) = try_system(&system).await? {
                let failed = Switch {
                    result: Some(Err(failure)),
                    ..under_way
                };
                client.publish_if(&failed, Expected::At(offset)).await?.ok();
            }
            drop(daemon);
            Ok(())
        }
        Step::Confirm { system } => {
            let result = commit(&system, &observed.profile).await?;
            read.publish(
                client,
                &Switch {
                    host: host.clone(),
                    system,
                    result: Some(result),
                },
            )
            .await
        }
        Step::Revert => Ok(revert().await?),
        Step::Publish(switch) => read.publish(client, &switch).await,
    }
}

/// Starts the trial of `system`, whose closure the store holds, and activates it in its unit.
/// Returns once the activation has ended, and inside `Ok` why the trial did not start.
async fn try_system(system: &str) -> locket::Result<Result<(), String>> {
    let (activation, trial) = (format!("{ACTIVATION}.service"), format!("{TRIAL}.service"));
    output("systemctl", &["reset-failed", &activation, &trial]).await?;
    let synced = output("sync", &[]).await?;
    if !synced.success() {
        return Ok(Err(synced.failure("sync")));
    }
    let unit = format!("--unit={TRIAL}");
    let after = format!("--on-active={}", CONFIRM.as_secs());
    let elapse = "--timer-property=RemainAfterElapse=no";
    let started = output(
        "systemd-run",
        &[&unit, &after, elapse, "--collect", BOOT, "test"],
    )
    .await?;
    if !started.success() {
        return Ok(Err(started.failure("trial not started")));
    }
    let unit = format!("--unit={ACTIVATION}");
    let activate = format!("{system}/bin/switch-to-configuration");
    output("systemd-run", &[&unit, "--wait", &activate, "test"]).await?;
    Ok(Ok(()))
}

/// Commits `system`, which the host runs on trial: sets the profile, installs the boot entry,
/// and stops the trial's timer. Where that fails, sets the profile back to `profile` and reverts.
/// Returns the switch's outcome.
async fn commit(system: &str, profile: &str) -> locket::Result<Result<(), String>> {
    let set = output("nix-env", &["--profile", PROFILE, "--set", system]).await?;
    if !set.success() {
        revert().await?;
        return Ok(Err(set.failure("profile not set")));
    }
    let installed = output(BOOT, &["boot"]).await?;
    if !installed.success() {
        output("nix-env", &["--profile", PROFILE, "--set", profile]).await?;
        revert().await?;
        return Ok(Err(installed.failure("boot entry not installed")));
    }
    output("systemctl", &["stop", &format!("{TRIAL}.timer")]).await?;
    Ok(Ok(()))
}

/// Reverts to the system the profile names: starts the trial's service, then stops its timer.
async fn revert() -> locket::Result<()> {
    output("systemctl", &["start", &format!("{TRIAL}.service")]).await?;
    output("systemctl", &["stop", &format!("{TRIAL}.timer")]).await?;
    Ok(())
}

/// Reads what the host runs and boots, and the trial's units.
async fn observe() -> nix_store::Result<Observed> {
    let links = output("readlink", &["-f", CURRENT, PROFILE]).await?;
    let read = String::from_utf8_lossy(&links.stdout);
    let mut lines = read.lines();
    let (Some(current), Some(profile)) = (lines.next(), lines.next()) else {
        return Err(locket::Error::Retry(links.failure("systems unread")).into());
    };
    let timer = format!("{TRIAL}.timer");
    let revert = format!("{TRIAL}.service");
    let activation = format!("{ACTIVATION}.service");
    let property = "--property=Id,ActiveState,Result";
    let shown = output(
        "systemctl",
        &["show", property, &timer, &revert, &activation],
    )
    .await?;
    let mut units = switch::units(&String::from_utf8_lossy(&shown.stdout));
    let mut unit = |name: &str| units.remove(name).unwrap_or(Unit::Inactive);
    Ok(Observed {
        current: current.to_owned(),
        profile: profile.to_owned(),
        timer: unit(&timer),
        revert: unit(&revert),
        activation: unit(&activation),
    })
}
