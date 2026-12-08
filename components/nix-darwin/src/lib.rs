//! `nix-darwin`: switches a Mac to its declared system.
//!
//! It watches `locket:declaration@1` and `locket:run@1`. Each round reads the newest declaration,
//! the run of the host's system, the host's newest switch, and the system the Mac runs, and takes
//! the step `switch::next` returns: it installs the system's closure from `blob` through
//! `nix-daemon --stdio` and activates it as `darwin-rebuild switch` does, or publishes the
//! switch's outcome. It publishes once a switch is under way and once with its outcome, and does
//! not try a system again once it has one.
//!
//! Its grant `proc` names `nix-daemon`, `readlink`, `nix-env` and
//! `/nix/var/nix/profiles/system/activate`, which it runs as root.

mod switch;

use locket::Client;
use locket::log::Expected;
use locket::nix::Switch;
use nix_store::proc::output;
use nix_store::reconcile::{self, Cursor, Switching};

use crate::switch::Step;

locket::component! {
    "wasi:cli/run" => run,
}

/// The system profile, which names the system the Mac activates.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the Mac runs.
const CURRENT: &str = "/run/current-system";

/// The profile's activation script.
const ACTIVATE: &str = "/nix/var/nix/profiles/system/activate";

/// Switches the Mac to the system the newest declaration states, for as long as the component
/// runs.
async fn run() -> Result<(), ()> {
    match reconcile::run("nix-darwin", async |cursor: &mut Cursor| {
        round(&WORLD, cursor).await
    })
    .await {}
}

/// Takes the next step toward the declared system.
async fn round(client: &impl Client, cursor: &mut Cursor) -> nix_store::Result<()> {
    let Some(read) = Switching::read(client, cursor).await? else {
        return cursor.changed(client).await;
    };
    let current = output("readlink", &["-f", CURRENT]).await?;
    let current = String::from_utf8_lossy(&current.stdout);
    let Switching {
        host,
        declaration,
        run,
        switch,
        ..
    } = &read;
    match switch::next(
        declaration,
        host,
        run.as_ref(),
        switch.as_ref(),
        current.trim_end(),
    ) {
        Step::Wait => cursor.changed(client).await,
        Step::Switch { system, closure } => {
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
            let result = activate(&system).await?;
            drop(daemon);
            let switched = Switch {
                result: Some(result),
                ..under_way
            };
            client
                .publish_if(&switched, Expected::At(offset))
                .await?
                .ok();
            Ok(())
        }
        Step::Publish(switch) => read.publish(client, &switch).await,
    }
}

/// Sets the profile to `system`, whose closure the store holds, and runs its activation.
/// Returns the switch's outcome.
async fn activate(system: &str) -> locket::Result<Result<(), String>> {
    let set = output("nix-env", &["--profile", PROFILE, "--set", system]).await?;
    if !set.success() {
        return Ok(Err(set.failure("profile not set")));
    }
    let activated = output(ACTIVATE, &[]).await?;
    if !activated.success() {
        return Ok(Err(activated.failure("activation failed")));
    }
    Ok(Ok(()))
}
