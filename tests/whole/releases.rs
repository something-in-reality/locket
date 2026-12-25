//! One release of locket installs the next: the hosts run the one before, and the files lock this
//! one.
//!
//! The hosts begin with the components of the release before, whose directory `LOCKET_BEFORE` is.
//! Without it, two releases have the same components, and differ in their number alone. What runs the
//! components is this release's kernel in both.

use std::path::PathBuf;
use std::time::Duration;

use crate::days::{lived, with_each_seed};
use crate::files::{CLOUD, Files, HOSTS, Host, LAPTOP, SPARE, VM};
use crate::guarantees::{Broken, as_shown, in_the_end, once_mended, the_first_two};
use crate::life::{LONG, Life};
use crate::nix::{NEXT, RELEASED};
use crate::stories::{deploys, must};
use crate::world::Over;

/// Lives `story` for each seed on hosts that run the release before.
fn before(story: impl AsyncFn(&Life) -> Result<(), Broken> + Sync) {
    before_with(&Files::default(), story);
}

/// Lives `story` for each seed on hosts that run the release before, which has deployed `files`.
fn before_with(files: &Files, story: impl AsyncFn(&Life) -> Result<(), Broken> + Sync) {
    let before = std::env::var_os("LOCKET_BEFORE").map(PathBuf::from);
    with_each_seed(|seed| {
        let story = async |life: &Life| {
            life.tell("the files are deployed by the release before");
            deploys(life, 0).await?;
            the_first_two(life).await?;
            story(life).await
        };
        lived(seed, files.clone(), Over::Memory, before.as_deref(), story)
    });
}

/// Locks the next release of locket in `files`, which makes every host another system.
fn next(files: &mut Files) {
    for host in files.hosts.values_mut() {
        host.revision += NEXT * RELEASED;
    }
}

/// Checks what holds in the end on the release that the files lock.
async fn runs_the_next(life: &Life) -> Result<(), Broken> {
    once_mended(life).await?;
    as_shown(life).await?;
    in_the_end(life).await
}

#[test]
fn a_release_installs_the_next() {
    before(async |life| {
        let certificates = life.world.made().certificates;
        life.world.edit(next).await;
        deploys(life, 0).await?;
        let ordered = life.world.made().certificates - certificates;
        if ordered > 0 {
            return Err(Broken {
                guarantee: "a_certificate_is_kept",
                why: format!("{ordered} are ordered again"),
            });
        }
        runs_the_next(life).await
    });
}

/// A provider makes only what is written for its own version, so it cannot say what it would do. What switches a host
/// reads what any release writes.
#[test]
fn a_diff_of_an_upgrade_says_why_a_host_restarts_and_names_the_providers_in_one_line() {
    before(async |life| {
        let upgrades = |files: &mut Files| {
            next(files);
            files.host(VM).revision += 4;
        };
        life.world.edit(upgrades).await;
        let diff = life.world.command.diff(LAPTOP).await;
        let says = |text: &str| diff.out.matches(text).count() == 1;
        let restarts = says(&format!("warning: {VM} restarts: its kernel changes\n"));
        let providers = says("and says so once it runs: cloudflare on vm, google-cloud on vm\n");
        let right = diff.code == 0 && restarts && providers;
        must(right, "a_release_is_deployed_with_a_diff", &diff)
    });
}

#[test]
fn a_guest_that_the_release_before_made_stays_as_it_is_and_is_the_lockets() {
    let mut files = Files::default();
    files.hosts.insert(SPARE.to_owned(), Host::default());
    before_with(&files, async |life| {
        let guests = || life.world.hypervisor().guests();
        let made = guests();
        assert!(made.contains_key(SPARE), "the guest is made: {made:?}");
        life.world.edit(next).await;
        let diff = life.world.command.diff(LAPTOP).await;
        assert!(!diff.out.contains("machine spare"), "no change: {diff:?}");
        deploys(life, 0).await?;
        runs_the_next(life).await?;
        assert_eq!(guests(), made, "nothing is written");
        life.tell("the guest is not declared any more");
        life.world
            .edit(|files| drop(files.hosts.remove(SPARE)))
            .await;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_host_that_is_away_as_the_next_release_is_installed_follows() {
    for away in [VM, CLOUD] {
        before(async |life| {
            life.world.edit(next).await;
            life.world.stop(away).await;
            life.deploy(LAPTOP, Duration::from_secs(5 * 60)).await;
            life.pass(LONG).await;
            life.world.start(away).await;
            life.settle().await;
            if away == VM {
                // What it builds comes to it from the command.
                deploys(life, 0).await?;
            }
            runs_the_next(life).await
        });
    }
}

#[test]
fn the_power_goes_as_the_next_release_is_installed() {
    for host in [LAPTOP, VM, CLOUD] {
        before(async |life| {
            life.world.edit(next).await;
            let moment = Duration::from_secs(1 << (2 * (life.world.seed % 4)));
            life.deploy(VM, moment).await;
            life.world.cut_power(host, 40).await;
            life.pass(Duration::from_secs(5 * 60)).await;
            life.world.start(host).await;
            life.settle().await;
            life.pass(LONG).await;
            // What it was switching to may be what brought it down.
            let given_up = format!(" {host}: system: host restarted while it switched");
            if life.world.command.log(LAPTOP).await.out.contains(&given_up) {
                deploys(life, 0).await?;
            }
            runs_the_next(life).await
        });
    }
}

#[test]
fn a_host_that_fails_to_switch_to_the_next_release_goes_on_with_the_one_before() {
    for host in [LAPTOP, VM, CLOUD] {
        before(async |life| {
            life.world.edit(next).await;
            life.world.break_activation(host, true);
            deploys(life, 1).await?;
            life.pass(LONG).await;
            let seen = life.world.seen(host).and_then(|seen| seen.runs);
            if seen != Some(1) {
                return Err(Broken {
                    guarantee: "a_bad_deploy_is_undone",
                    why: format!("`{host}` runs {seen:?}"),
                });
            }
            life.world.break_activation(host, false);
            life.world
                .edit(|files| files.host(host).revision += 1)
                .await;
            deploys(life, 0).await?;
            runs_the_next(life).await
        });
    }
}

#[test]
fn a_host_installs_what_a_later_release_declares_and_deletes_nothing_for_what_it_does_not_know() {
    before(async |life| {
        let first = life.world.seen(LAPTOP).and_then(|seen| seen.serial());
        let first = first.expect("the laptop runs a declaration");
        let runs = |host| life.world.seen(host).and_then(|seen| seen.runs);
        let before = HOSTS.map(runs);
        life.world
            .edit(|files| {
                for host in files.hosts.values_mut() {
                    host.revision += 1;
                }
            })
            .await;
        deploys(life, 0).await?;
        life.settle().await;
        let made = || {
            let made = life.world.made();
            let made = (made.records, made.machines, made.repositories);
            (made, life.world.hypervisor().guests())
        };
        let there = made();
        life.world.declare_later(first).await;
        life.pass(LONG).await;
        must(
            made() == there,
            "nothing_is_deleted_because_it_is_missing",
            made(),
        )?;
        let now = HOSTS.map(runs);
        must(
            now == before,
            "a_host_installs_what_a_later_release_declares",
            (now, before),
        )?;
        let diff = life.world.command.diff(LAPTOP).await;
        let says = diff.err.contains("which this release does not know")
            || diff.out.contains("which this release does not know");
        must(says, "a_diff_says_what_it_does_not_know", diff)?;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}
