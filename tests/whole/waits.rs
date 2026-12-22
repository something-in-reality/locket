//! How long a deploy takes, and what it waits for. On the paused clock what the hosts compute takes
//! no time, so all that passes is a wait. Over iroh, in real time, it is what an owner waits for.

use std::time::Duration;

use tokio::time::Instant;

use crate::days::{live, lived, seeds};
use crate::files::{ALICE, CLOUD, Files, LAPTOP, VM};
use crate::guarantees::{Broken, the_first_two};
use crate::life::Life;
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

#[test]
fn a_deploy_waits_no_longer_than_it_must() {
    live(Files::new(), async |life| {
        life.watch();
        deploys(life, Duration::from_secs(90)).await?;
        life.pass(Duration::from_secs(300)).await;
        life.tell("the vm's configuration changes");
        life.world.edit(|files| files.host(VM).revision = 2).await;
        deploys(life, Duration::from_secs(30)).await?;
        life.pass(Duration::from_secs(300)).await;
        life.tell("the app's code changes");
        let changed = |files: &mut Files| {
            let notes = files.apps.get_mut("notes").expect("the app");
            notes.revision = 2;
        };
        life.world.edit(changed).await;
        deploys(life, Duration::from_secs(30)).await
    });
}

#[test]
fn a_locket_lives_over_iroh_in_real_time() {
    let seed = *seeds().first().expect("a seed");
    let lived = lived(seed, Files::new(), Over::Iroh, async |life| {
        life.watch();
        deploys(life, 2 * PATIENCE).await?;
        let login = life
            .world
            .command
            .login(ALICE, LAPTOP, CLOUD, "whoami")
            .await;
        if login.out != format!("{ALICE}\n") {
            return Err(Broken {
                guarantee: "a_login_runs_as_its_user",
                why: format!("{login:?}"),
            });
        }
        let kept = life.until(PATIENCE, async || life.note("notes").await.then_some(()));
        if kept.await.is_none() {
            return Err(Broken {
                guarantee: "an_app_takes_notes",
                why: format!("none in {PATIENCE:?}"),
            });
        }
        life.world.edit(|files| files.host(VM).revision = 2).await;
        deploys(life, PATIENCE).await?;
        the_first_two(life).await
    });
    if let Err(failure) = lived {
        panic!("{failure}");
    }
}
