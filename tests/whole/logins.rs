//! What a login passes on, and what ends one.

use std::time::Duration;

use crate::days::live;
use crate::files::{CLOUD, Files, LAPTOP, OTHER_USER, USER, VM};
use crate::guarantees::Broken;
use crate::life::{LONG, Life};
use crate::stories::{deploys, must};

/// The time in which the program of a login that has ended ends too.
const SOON: Duration = Duration::from_secs(1);

const GUARANTEE: &str = "a_login_lasts_as_long_as_its_terminal_and_the_declaration_let_it";

/// Waits until so many logins are open.
async fn open(life: &Life, logins: usize, limit: Duration) -> Result<(), Broken> {
    let there = async || (life.world.logins() == logins).then_some(());
    let there = life.until(limit, there).await;
    must(there.is_some(), GUARANTEE, life.world.logins())
}

#[test]
fn a_login_ends_with_its_terminal_its_user_or_its_host() {
    live(Files::default(), async |life| {
        let command = &life.world.command;
        deploys(life, 0).await?;
        life.tell("a person closes the terminal of a login");
        let closed = tokio::time::timeout(2 * SOON, command.stay(USER, LAPTOP, VM));
        let (closed, opened) = futures::join!(closed, open(life, 1, SOON));
        opened?;
        must(closed.is_err(), GUARANTEE, closed)?;
        open(life, 0, SOON).await?;

        life.tell("a deploy no longer lists the other user on the vm");
        let deployed = async {
            open(life, 2, SOON).await?;
            let edit = |files: &mut Files| {
                files.host(VM).users.remove(OTHER_USER);
            };
            life.world.edit(edit).await;
            deploys(life, 0).await?;
            open(life, 1, SOON).await
        };
        let theirs = command.stay(OTHER_USER, LAPTOP, VM);
        let mine = command.stay(USER, LAPTOP, VM);
        let mine = tokio::time::timeout(LONG, mine);
        let (deployed, theirs) = tokio::select! {
            both = async { futures::join!(deployed, theirs) } => both,
            mine = mine => return must(false, GUARANTEE, mine),
        };
        deployed?;
        must(theirs.err.contains("lost `vm`"), GUARANTEE, theirs)?;
        open(life, 0, SOON).await?;

        life.tell("a deploy no longer has the laptop, which stays on");
        let deployed = async {
            open(life, 1, SOON).await?;
            life.world
                .edit(|files| drop(files.hosts.remove(LAPTOP)))
                .await;
            let ended = life.deploy(VM, LONG).await;
            must(
                ended.as_ref().is_some_and(|it| it.code == 0),
                GUARANTEE,
                ended,
            )?;
            open(life, 0, SOON).await
        };
        let (deployed, lost) = futures::join!(deployed, command.stay(USER, LAPTOP, CLOUD));
        deployed?;
        must(lost.err.contains("lost `cloud`"), GUARANTEE, lost)?;
        must(life.world.runs(LAPTOP), GUARANTEE, "the laptop is off")
    });
}

#[test]
fn a_program_reads_the_end_of_its_input_and_goes_on() {
    live(Files::default(), async |life| {
        let guarantee = "a_program_reads_the_end_of_its_input_and_goes_on";
        deploys(life, 0).await?;
        for (from, to) in [(LAPTOP, VM), (VM, LAPTOP), (VM, VM)] {
            for input in ["x", ""] {
                let words = ["run", to, "cat; echo done"];
                let ran = life.world.command.run(USER, from, &words, input);
                let ran = tokio::time::timeout(SOON, ran).await;
                let whole = ran.as_ref().is_ok_and(|ran| {
                    ran.code == 0 && ran.out == format!("{input}done\n") && ran.err.is_empty()
                });
                must(whole, guarantee, (from, to, input, ran))?;
            }
        }
        Ok(())
    });
}

#[test]
fn a_program_whose_input_is_cut_short_is_ended_and_the_command_says_so() {
    live(Files::default(), async |life| {
        let guarantee = "a_program_whose_input_is_cut_short_is_ended_and_the_command_says_so";
        deploys(life, 0).await?;
        for (from, to) in [(LAPTOP, VM), (VM, LAPTOP), (VM, VM)] {
            let ran = (life.world.command).cut(from, to, "cat; echo done", "half");
            let ran = tokio::time::timeout(SOON, ran).await;
            let told = ran.as_ref().is_ok_and(|ran| {
                let said = "the input was cut short: the disk is gone";
                ran.code != 0 && !ran.out.contains("done") && ran.err.contains(said)
            });
            must(told, guarantee, (from, to, ran))?;
            open(life, 0, SOON).await?;
        }
        Ok(())
    });
}
