//! How long a deploy takes, and what it waits for. On the paused clock what the hosts compute takes
//! no time, so all that passes is a wait. Over iroh, in real time, it is what an owner waits for.

use std::time::Duration;

use tokio::time::Instant;

use crate::days::{live, lived, seeds};
use crate::files::{CLOUD, Files, LAPTOP, USER, VM};
use crate::guarantees::{Broken, the_first_two};
use crate::life::{LONG, Life};
use crate::stories::{self, must};
use crate::world::Over;

/// How long a deploy over iroh may take in real time, on a machine that does much else.
const PATIENCE: Duration = Duration::from_secs(60);

/// Deploys the files from the laptop, which must succeed within `limit`, and tells when each thing
/// was reached.
async fn deploys(life: &Life, limit: Duration) -> Result<(), Broken> {
    let began = Instant::now();
    let ended = life.deploy(LAPTOP, limit).await;
    life.tell_since(began).await;
    match ended {
        Some(ended) if ended.code == 0 => Ok(()),
        ended => Err(Broken {
            guarantee: "a_deploy_ends_in_time",
            why: format!("in {limit:?} it ends with {ended:?}"),
        }),
    }
}

/// Writes a note to the app, which must be reached from the internet and keep it within `limit`.
async fn answers(life: &Life, limit: Duration) -> Result<(), Broken> {
    let began = Instant::now();
    let kept = life.until(limit, async || life.note("notes").await.then_some(()));
    let kept = kept.await;
    life.tell(format!("the app is reached after {:.1?}", began.elapsed()));
    kept.ok_or_else(|| Broken {
        guarantee: "an_app_is_reached_soon_after_its_deploy",
        why: format!("it is not in {limit:?}"),
    })
}

/// The bounds are the waits as they are, rounded up, with the twenty seconds that the simulation gives the
/// activation of a system, an app's new code among them, where a NixOS host takes two to nine. The first
/// deploy takes three in a row: the provider starts once the builder's host has switched, makes the
/// database's host, and that one switches.
#[test]
fn a_deploy_waits_no_longer_than_it_must() {
    live(Files::default(), async |life| {
        life.watch();
        deploys(life, Duration::from_secs(70)).await?;
        answers(life, Duration::from_secs(10)).await?;
        life.pass(Duration::from_secs(300)).await;
        life.tell("the vm's configuration changes");
        life.world.edit(|files| files.host(VM).revision = 2).await;
        deploys(life, Duration::from_secs(23)).await?;
        life.pass(Duration::from_secs(300)).await;
        life.tell("the app's code changes");
        let changed = |files: &mut Files| {
            let notes = files.apps.get_mut("notes").expect("the app");
            notes.revision = 2;
        };
        life.world.edit(changed).await;
        deploys(life, Duration::from_secs(23)).await
    });
}

#[test]
fn a_deploy_does_not_wait_for_a_builder_that_refuses_a_derivation() {
    live(Files::default(), async |life| {
        stories::deploys(life, 0).await?;
        life.world
            .edit(|files| files.host(CLOUD).revision = 2)
            .await;
        life.world.record_address(CLOUD, false);
        let ended = life.deploy(LAPTOP, LONG).await;
        let told = ended.as_ref().is_some_and(|ended| {
            ended.code == 1 && ended.err.contains("lacks a signature by a trusted key")
        });
        let guarantee = "a_deploy_says_why_the_builder_refuses_a_derivation";
        must(told, guarantee, &ended)?;
        let runs = life.world.seen(CLOUD).and_then(|seen| seen.runs);
        must(runs == Some(1), "a_refused_deploy_changes_nothing", runs)?;
        life.world.record_address(CLOUD, true);
        stories::deploys(life, 0).await.map(drop)
    });
}

/// Nobody has given the builder what derives its own system.
#[test]
fn a_builder_that_is_installed_with_its_system_builds_nothing() {
    live(Files::default(), async |life| {
        let guarantee = "a_builder_keeps_a_system_that_it_has_without_building_it";
        life.pass(Duration::from_secs(60)).await;
        let early = life.world.keeps_system(VM, VM);
        must(!early, guarantee, "it keeps what it lacks")?;
        life.world.hold_system(VM);
        let keeps = async || life.world.keeps_system(VM, VM).then_some(());
        let kept = life.until(LONG, keeps).await;
        must(kept.is_some(), guarantee, "it waits for a derivation")
    });
}

/// A provider's answer takes as long as Google's do. What the diff takes is a wait for them alone.
#[test]
fn a_diff_asks_the_providers_for_all_that_it_needs_at_once() {
    live(Files::default(), async |life| {
        let names: Vec<String> = (1..=12).map(|number| format!("site-{number}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        life.world
            .edit(|files| stories::github(files, Some(&names)))
            .await;
        stories::deploys(life, 0).await?;
        life.world.answer_in(Duration::from_millis(500));
        let command = &life.world.command;
        let began = Instant::now();
        let diff = command.diff(LAPTOP).await;
        let took = began.elapsed();
        life.tell(format!("the diff takes {took:.1?}"));
        let soon = took < Duration::from_secs(7) && diff.code == 0;
        must(
            soon,
            "a_diff_asks_for_all_that_it_needs_at_once",
            (took, &diff),
        )?;

        life.world.answer_in(LONG);
        let diff = command.diff(LAPTOP).await;
        let silent = "warning: google-cloud on vm cannot say yet all that it would do: no answer\n";
        let means = "its other changes are made without having been shown";
        let says = diff.out.contains(silent) && diff.out.matches(means).count() == 1;
        let guarantee = "a_diff_says_which_controller_does_not_answer";
        must(says, guarantee, &diff)?;
        let named = command.deploy_losing(LAPTOP, &["machine web"]).await;
        let says = named.err.contains("`machine web` cannot be named yet");
        must(named.code == 1 && says, guarantee, &named)
    });
}

#[test]
fn a_host_takes_every_derivation_that_the_builder_keeps_for_it() {
    live(Files::default(), async |life| {
        stories::deploys(life, 0).await?;
        life.world
            .edit(|files| files.host(LAPTOP).revision = 2)
            .await;
        // The builder's own store makes the derivation, so nothing refuses it there.
        life.world.record_address(LAPTOP, false);
        let ended = life.deploy(VM, LONG).await;
        let guarantee = "a_host_takes_every_derivation_that_the_builder_keeps_for_it";
        must(
            ended.as_ref().is_some_and(|ended| ended.code == 0),
            guarantee,
            &ended,
        )
    });
}

#[test]
fn a_locket_lives_over_iroh_in_real_time() {
    let seed = *seeds().first().expect("a seed");
    let lived = lived(seed, Files::default(), Over::Iroh, None, async |life| {
        life.watch();
        deploys(life, 2 * PATIENCE).await?;
        let login = life
            .world
            .command
            .login(USER, LAPTOP, CLOUD, "whoami")
            .await;
        if login.out != format!("{USER}\n") {
            return Err(Broken {
                guarantee: "a_login_runs_as_its_user",
                why: format!("{login:?}"),
            });
        }
        answers(life, PATIENCE).await?;
        life.world.edit(|files| files.host(VM).revision = 2).await;
        deploys(life, PATIENCE).await?;
        the_first_two(life).await
    });
    if let Err(failure) = lived {
        panic!("{failure}");
    }
}
