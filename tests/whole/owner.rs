//! What the owner alone decides, and can always do.

use std::time::Duration;

use crate::days::live;
use crate::files::{ALICE, CLOUD, Files, LAPTOP, VM};
use crate::guarantees::{Broken, in_the_end, once_mended};
use crate::life::LONG;
use crate::stories::deploys;
use crate::world::Answer;

/// What the command asks before it deploys.
const QUESTION: &str = "deploy these changes?";

/// For how many milliseconds each deploy that is interrupted goes on once it has read the files.
const MOMENTS: [u64; 6] = [0, 20, 200, 900, 2500, 8000];

/// Returns that `guarantee` is broken, because of `why`.
fn broken(guarantee: &'static str, why: impl Into<String>) -> Broken {
    let why = why.into();
    Broken { guarantee, why }
}

#[test]
fn nothing_changes_before_the_owner_says_yes() {
    let guarantee = "nothing_changes_before_the_owner_says_yes";
    live(Files::new(), async |life| {
        // The first deploy makes a machine and records, and the second changes them.
        for revision in [1, 2] {
            let change = |files: &mut Files| {
                files.host(VM).revision = revision;
                let text = format!("revision {revision}");
                files.records.insert("mail.example.org".to_owned(), text);
            };
            life.world.edit(change).await;
            life.pass(Duration::from_secs(10 * 60)).await;
            let now = || (life.world.made(), life.world.followed());
            let before = now();
            let command = &life.world.command;
            let unasked = command.deploy_unasked(LAPTOP).await;
            if unasked.code == 0 || !unasked.err.contains("--yes") {
                return Err(broken(guarantee, format!("nobody is asked: {unasked:?}")));
            }
            for answer in ["", "n", "maybe"] {
                let (deployed, shown) = command.deploy_answered(LAPTOP, answer).await;
                if deployed || !shown.contains(QUESTION) {
                    return Err(broken(guarantee, format!("after `{answer}`: {shown}")));
                }
            }
            life.pass(Duration::from_secs(10 * 60)).await;
            let after = now();
            if after != before {
                return Err(broken(guarantee, format!("{before:?} became {after:?}")));
            }
            life.tell("the owner says yes");
            life.deployed.borrow_mut().push(life.world.files());
            let (deployed, shown) = command.deploy_answered(LAPTOP, "y").await;
            if !deployed {
                return Err(broken("a_deploy_ends_as_the_hosts_do", shown));
            }
            in_the_end(life).await?;
        }
        Ok(())
    });
}

#[test]
fn a_deploy_that_is_interrupted_is_finished_by_the_next() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        for (revision, moment) in (2..).zip(MOMENTS) {
            let change = |files: &mut Files| {
                files.host(VM).revision = revision;
                files.host(LAPTOP).revision = revision;
                files.apps.get_mut("notes").expect("it is there").revision = revision;
            };
            life.world.edit(change).await;
            life.deploy(LAPTOP, Duration::ZERO).await;
            tokio::time::sleep(Duration::from_millis(moment)).await;
            life.interrupt(LAPTOP);
            deploys(life, 0).await?;
        }
        in_the_end(life).await
    });
}

#[test]
fn first_files_that_differ_from_what_runs_are_said_to() {
    let guarantee = "first_files_that_differ_from_what_runs_are_said_to";
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        for differ in [false, true] {
            let (_, written) = life.world.first_files(VM).await;
            if written
                .err
                .contains("the files differ from what this machine runs")
                != differ
            {
                return Err(broken(guarantee, format!("{differ}: {written:?}")));
            }
            life.world.edit(|files| files.host(VM).revision = 2).await;
        }
        Ok(())
    });
}

#[test]
fn the_lockets_key_opens_every_host_whatever_it_runs() {
    let guarantee = "the_lockets_key_opens_every_host_whatever_it_runs";
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let opens = async |host: &str| {
            let ran = life.world.command.recover(LAPTOP, host, "whoami").await;
            match (ran.code, ran.out.as_str()) {
                (0, "root\n") => Ok(()),
                _ => Err(broken(guarantee, format!("`{host}`: {ran:?}"))),
            }
        };
        for host in [LAPTOP, VM, CLOUD] {
            opens(host).await?;
        }
        life.tell("the vm loses its disk, and nobody can tell it what to be");
        life.world.stop(CLOUD).await;
        life.world.split(LAPTOP, VM);
        life.blank(VM).await;
        life.pass(Duration::from_secs(60)).await;
        let follows = life.world.seen(VM).and_then(|seen| seen.follows);
        assert_eq!(follows, None, "the vm has no declaration");
        opens(VM).await?;
        let login = life.world.command.login(ALICE, LAPTOP, VM, "whoami").await;
        if login.code == 0 {
            return Err(broken(
                "nobody_gets_in_where_they_are_not_listed",
                login.out,
            ));
        }
        life.tell("the others are there again");
        life.world.heal(LAPTOP, VM);
        life.world.start(CLOUD).await;
        once_mended(life).await?;
        // The vm builds, and is given what it builds by whoever deploys.
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_later_version_of_locket_is_installed_by_this_one() {
    let guarantee = "a_later_version_of_locket_is_installed_by_this_one";
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let all = |files: &mut Files| {
            for host in files.hosts.values_mut() {
                host.revision = 2;
            }
        };
        life.world.edit(all).await;
        deploys(life, 0).await?;
        life.tell("a later version, whose declaration no host reads, is deployed");
        life.world.hand_a_later_versions(LAPTOP, 1);
        let seen = || [LAPTOP, VM, CLOUD].map(|host| (host, life.world.seen(host)));
        let installed = async || {
            let mut runs = seen().into_iter();
            let all = runs.all(|(_, seen)| seen.is_some_and(|seen| seen.runs == Some(1)));
            all.then_some(())
        };
        if life.until(LONG, installed).await.is_none() {
            return Err(broken(guarantee, format!("the hosts are {:?}", seen())));
        }
        life.pass(Duration::from_secs(5 * 60)).await;
        let answer = life.world.get("notes", "/").await;
        if !matches!(answer, Answer::Ok(_)) {
            return Err(broken(guarantee, format!("the app is gone: {answer:?}")));
        }
        Ok(())
    });
}
