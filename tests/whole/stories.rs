//! Whole lives of one thing, written out.

use std::time::Duration;

use tokio::time::Instant;

use crate::command::Command;
use crate::days::live;
use crate::files::{ALICE, App, BOB, CLOUD, Files, Host, LAPTOP, SPARE, VM};
use crate::guarantees::{Broken, at_any_moment, in_the_end, made, once_mended, shown};
use crate::life::{LONG, Life};
use crate::nix::SECRET;
use crate::ports;

/// A day.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The time in which the proxy of a host that starts serves it: it tries a port that is held again
/// after a minute.
const SOON: Duration = Duration::from_secs(2 * 60);

/// The characters of a line of `locket log` that say when it happened.
const TIME: usize = "Jan 01 00:00:00 ".len();

/// Deploys the files from the laptop, which must end with `code`.
pub(crate) async fn deploys(life: &Life, code: u8) -> Result<(), Broken> {
    let ended = life.deploy(LAPTOP, LONG).await;
    let ended = ended.ok_or_else(|| Broken {
        guarantee: "a_deploy_ends_as_the_hosts_do",
        why: format!("it does not end in {LONG:?}"),
    })?;
    let (ends, out, err) = (ended.code, ended.out, ended.err);
    if ends == code {
        return Ok(());
    }
    Err(Broken {
        guarantee: "a_deploy_ends_as_the_hosts_do",
        why: format!("it ends with {ends}, not {code}, and says:\n{out}{err}"),
    })
}

/// Writes `notes` notes to `app`, which must acknowledge each.
async fn writes(life: &Life, app: &str, notes: usize) -> Result<(), Broken> {
    for _ in 0..notes {
        let written = life.until(LONG, async || life.note(app).await.then_some(()));
        if written.await.is_none() {
            let last = life.world.get(app, "/").await;
            return Err(Broken {
                guarantee: "an_app_takes_notes",
                why: format!("`{app}` takes no note in {LONG:?}, and shows {last:?}"),
            });
        }
    }
    Ok(())
}

#[test]
fn a_new_locket() {
    live(Files::new(), async |life| {
        at_any_moment(life).await?;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_deploy_first_shows_what_it_changes() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        life.world.edit(|files| files.host(VM).revision = 2).await;
        let ended = life.deploy(LAPTOP, LONG).await;
        let out = ended.map(|ended| ended.out).unwrap_or_default();
        match out.contains("system-vm-2") {
            true => Ok(()),
            false => Err(Broken {
                guarantee: "a_deploy_first_shows_what_it_changes",
                why: out,
            }),
        }
    });
}

#[test]
fn a_host_switches_more_often_in_one_boot_than_its_menu_has_entries() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        // The vm restarts for the first, which boots another Linux, and for none after it.
        for revision in [4, 5, 6, 7, 5, 6, 7] {
            let change = |files: &mut Files| files.host(VM).revision = revision;
            life.world.edit(change).await;
            deploys(life, 0).await?;
        }
        life.tell("the vm restarts, into the last of them");
        life.world.stop(VM).await;
        life.world.start(VM).await;
        in_the_end(life).await
    });
}

#[test]
fn a_guest_an_app_and_a_name_come_and_go() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let arrive = |files: &mut Files| {
            files.hosts.insert(SPARE.to_owned(), Host::new());
            let (revision, host) = (1, SPARE.to_owned());
            files
                .apps
                .insert("diary".to_owned(), App { revision, host });
            let text = "v=spf1 -all".to_owned();
            files.records.insert("mail.example.org".to_owned(), text);
            files.secret = Some("a secret".to_owned());
        };
        life.world.edit(arrive).await;
        deploys(life, 0).await?;
        in_the_end(life).await?;
        writes(life, "diary", 3).await?;
        life.tell("the app moves, and its notes do not");
        life.world
            .edit(|files| files.apps.get_mut("diary").expect("it is there").host = VM.to_owned())
            .await;
        deploys(life, 0).await?;
        in_the_end(life).await?;
        life.tell("all of it goes");
        life.world.edit(|files| *files = Files::new()).await;
        let diff = life.world.command.diff(LAPTOP).await;
        for gone in [
            "- hypervisor laptop: machine spare, and everything on its disk",
            "- cloudflare example.org: record mail.example.org TXT",
            "- cloudflare example.org: record diary.example.org A",
        ] {
            assert!(
                diff.out.lines().any(|line| line == gone),
                "{gone}: {diff:?}"
            );
        }
        deploys(life, 0).await?;
        in_the_end(life).await?;
        life.tell("the guest comes back");
        life.world
            .edit(|files| _ = files.hosts.insert(SPARE.to_owned(), Host::new()))
            .await;
        let diff = life.world.command.diff(LAPTOP).await;
        let new = |line: &str| line.starts_with("+ ") && line.contains("machine spare");
        assert!(diff.code == 0, "the diff: {diff:?}");
        assert!(diff.out.lines().any(new), "the guest is new: {diff:?}");
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_machine_without_the_lockets_key_shows_a_new_host_and_does_not_deploy_it() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let arrives = |files: &mut Files| drop(files.hosts.insert(SPARE.to_owned(), Host::new()));
        life.world.edit(arrives).await;
        let command = Command {
            key: life.world.command.files.join("no-key"),
            ..life.world.command.clone()
        };
        let (diff, deployed) = (command.diff(LAPTOP).await, command.deploy(LAPTOP).await);
        assert_eq!((diff.code, deployed.code), (0, 1), "{diff:?} {deployed:?}");
        assert_eq!(diff.out, deployed.out, "both show the same");
        let new = "hypervisor laptop: machine spare, ";
        let new = shown(&diff.out)
            .into_iter()
            .any(|said| said.starts_with(new));
        assert!(new, "the guest is new: {diff:?}");
        let serial = life.world.seen(LAPTOP).and_then(|seen| seen.serial());
        assert_eq!(serial, Some(2), "it is not deployed");
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn the_power_goes_again_as_a_host_starts() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let runs = || life.world.seen(VM).and_then(|seen| seen.runs);
        assert_eq!(runs(), Some(1));
        life.tell(
            "the vm loses its power, and again before anything has confirmed that it started",
        );
        for _ in 0..2 {
            life.world.stop(VM).await;
            life.world.start(VM).await;
        }
        assert_eq!(runs(), Some(0), "it falls back, or this shows nothing");
        let again = async || (runs() == Some(1)).then_some(());
        let again = life.until(LONG, again).await;
        again.ok_or_else(|| Broken {
            guarantee: "a_host_that_fell_back_goes_on_by_itself",
            why: format!("the vm is {:?}", life.world.seen(VM)),
        })?;
        at_any_moment(life).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_host_that_loses_its_disk() {
    live(Files::new(), async |life| {
        life.world
            .edit(|files| files.secret = Some("a secret".to_owned()))
            .await;
        deploys(life, 0).await?;
        for host in [VM, LAPTOP, CLOUD] {
            life.tell(format!(
                "{host} loses its disk while the files have changes that nobody deployed"
            ));
            let edit = |files: &mut Files| {
                let text = format!("of {host}");
                files.records.insert("mail.example.org".to_owned(), text);
                files.hosts.insert(SPARE.to_owned(), Host::new());
            };
            life.world.edit(edit).await;
            life.lose(host).await;
            at_any_moment(life).await?;
            life.pass(Duration::from_secs(60 * 60)).await;
            at_any_moment(life).await?;
            deploys(life, 0).await?;
            in_the_end(life).await?;
        }
        Ok(())
    });
}

#[test]
fn a_machine_that_is_made_again_joins_by_itself() {
    live(Files::new(), async |life| {
        life.world
            .edit(|files| _ = files.hosts.insert(SPARE.to_owned(), Host::new()))
            .await;
        deploys(life, 0).await?;
        life.tell("the spare gives up a configuration that does not start there");
        life.world.break_activation(SPARE, true);
        life.world
            .edit(|files| files.host(SPARE).revision = 2)
            .await;
        deploys(life, 1).await?;
        life.world.break_activation(SPARE, false);
        let runs = || life.world.seen(SPARE).and_then(|seen| seen.runs);
        life.pass(LONG).await;
        assert_eq!(runs(), Some(1), "it does not try again what it gave up");
        life.tell("the spare loses its disk, and is made again from its image");
        life.lose(SPARE).await;
        once_mended(life).await?;
        in_the_end(life).await?;
        assert_eq!(runs(), Some(2), "a new disk remembers nothing given up");
        Ok(())
    });
}

#[test]
fn a_bad_deploy_is_undone() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let good = life.world.files();
        let runs = |host: &str| life.world.seen(host).map(|seen| seen.runs);
        for host in [VM, CLOUD, LAPTOP] {
            life.tell(format!("a configuration of {host} does not build"));
            life.world.break_build(host, 2);
            life.world.edit(|files| files.host(host).revision = 2).await;
            deploys(life, 1).await?;
            assert_eq!(runs(host), Some(Some(1)), "`{host}` runs what it ran");
            at_any_moment(life).await?;
            life.world.edit(|files| *files = good.clone()).await;
            deploys(life, 0).await?;
            in_the_end(life).await?;

            life.tell(format!("a configuration of {host} does not start"));
            life.world.break_activation(host, true);
            life.world.edit(|files| files.host(host).revision = 3).await;
            deploys(life, 1).await?;
            assert_eq!(runs(host), Some(Some(1)), "`{host}` runs what it ran");
            at_any_moment(life).await?;
            life.world.break_activation(host, false);
            life.world.edit(|files| *files = good.clone()).await;
            deploys(life, 0).await?;
            in_the_end(life).await?;

            life.tell(format!("the configuration of {host} is repaired"));
            life.world.edit(|files| files.host(host).revision = 3).await;
            deploys(life, 0).await?;
            assert_eq!(runs(host), Some(Some(3)), "`{host}` runs what was deployed");
            in_the_end(life).await?;
            life.world.edit(|files| *files = good.clone()).await;
            deploys(life, 0).await?;
        }
        Ok(())
    });
}

#[test]
fn a_host_that_is_cut_off_as_it_switches() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let runs = async |revision| {
            let seen = life.world.seen(VM).and_then(|seen| seen.runs);
            (seen == Some(revision)).then_some(())
        };
        let broken = |why: &str| Broken {
            guarantee: "a_host_keeps_a_system_only_once_another_host_has_answered",
            why: why.to_owned(),
        };
        // The second is switched to in place, and the fourth has another Linux kernel.
        for (before, after) in [(1, 2), (2, 4)] {
            life.world
                .edit(|files| files.host(VM).revision = after)
                .await;
            life.tell("the vm is cut off");
            for other in [LAPTOP, CLOUD] {
                life.world.split(VM, other);
            }
            life.deploy(VM, Duration::ZERO).await;
            let tried = life.until(LONG, async || runs(after).await).await;
            tried.ok_or_else(|| broken("the vm does not try its system"))?;
            life.tell("the vm runs its new system");
            let undone = life.until(LONG, async || runs(before).await).await;
            undone.ok_or_else(|| broken("the vm keeps its new system"))?;
            life.tell("the vm runs its old system again");
            for other in [LAPTOP, CLOUD] {
                life.world.heal(VM, other);
            }
            let again = Duration::from_secs(30 * 60);
            let again = life.until(again, async || runs(after).await).await;
            if again.is_some() {
                return Err(broken("the vm tries again a system that it gave up"));
            }
            at_any_moment(life).await?;
            life.settle().await;
            deploys(life, 0).await?;
            in_the_end(life).await?;
        }
        Ok(())
    });
}

#[test]
fn a_system_that_is_tried_is_not_said_to_be_settled() {
    live(Files::new(), async |life| {
        // Cut off from the builder, the cloud can only try a system that it has run before.
        for revision in [1, 4, 1] {
            life.world
                .edit(|files| files.host(CLOUD).revision = revision)
                .await;
            deploys(life, 0).await?;
        }
        life.tell("the cloud is cut off, and boots another Linux kernel");
        for other in [LAPTOP, VM] {
            life.world.split(CLOUD, other);
        }
        let runs = async |revision| {
            let seen = life.world.seen(CLOUD).and_then(|seen| seen.runs);
            (seen == Some(revision)).then_some(())
        };
        let broken = |why: String| Broken {
            guarantee: "a_system_is_settled_once_another_host_has_answered",
            why,
        };
        life.world
            .edit(|files| files.host(CLOUD).revision = 4)
            .await;
        life.deploy(CLOUD, Duration::ZERO).await;
        let tried = life.until(LONG, async || runs(4).await).await;
        tried.ok_or_else(|| broken("the cloud does not try its system".to_owned()))?;
        life.pass(Duration::from_secs(60)).await;
        // The database is the cloud's own, so it has what the cloud says of itself meanwhile.
        let events = life.world.events().await.into_iter();
        let mut system = events.filter(|(_, event)| event.contains("/nixos/cloud/system is "));
        let says = system
            .next_back()
            .map(|(_, event)| event)
            .unwrap_or_default();
        if runs(4).await.is_none() || !says.ends_with(" is being made") {
            return Err(broken(format!("the cloud says {says:?}")));
        }
        let undone = life.until(LONG, async || runs(1).await).await;
        undone.ok_or_else(|| broken("the cloud keeps its new system".to_owned()))?;
        for other in [LAPTOP, VM] {
            life.world.heal(CLOUD, other);
        }
        life.settle().await;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_host_that_restarts_alone_keeps_its_system() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        life.tell("the vm changes while the laptop is off");
        life.world.stop(LAPTOP).await;
        life.world.edit(|files| files.host(VM).revision = 2).await;
        let ended = life.deploy(VM, LONG).await;
        let told = ended.as_ref().is_some_and(|ended| {
            ended.code == 75 && ended.out.contains("laptop does not run it yet")
        });
        if !told {
            return Err(Broken {
                guarantee: "a_deploy_says_which_host_does_not_run_it_yet",
                why: format!("{ended:?}"),
            });
        }
        life.tell("the vm restarts while no other host is on");
        for host in [LAPTOP, CLOUD, VM] {
            life.world.stop(host).await;
        }
        life.world.start(VM).await;
        life.pass(LONG).await;
        at_any_moment(life).await?;
        life.tell("the others are turned on");
        for host in [LAPTOP, CLOUD] {
            life.world.start(host).await;
        }
        once_mended(life).await?;
        in_the_end(life).await
    });
}

/// Lives until the cloud has lost its disk and has the backup, which lacks three notes and a deploy.
async fn restores(life: &Life) -> Result<(), Broken> {
    deploys(life, 0).await?;
    writes(life, "notes", 5).await?;
    life.tell("the database is backed up");
    life.back_up().await;
    writes(life, "notes", 3).await?;
    life.world.edit(|files| files.host(VM).revision = 2).await;
    deploys(life, 0).await?;
    life.tell("the cloud loses its disk, and the backup is restored");
    assert!(life.restore().await, "there is a backup");
    at_any_moment(life).await
}

#[test]
fn a_backup_is_restored() {
    live(Files::new(), async |life| {
        restores(life).await?;
        writes(life, "notes", 2).await?;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_change_is_deployed_as_soon_as_a_backup_is_restored() {
    live(Files::new(), async |life| {
        restores(life).await?;
        life.world.edit(|files| files.host(VM).revision = 3).await;
        deploys(life, 0).await?;
        writes(life, "notes", 2).await?;
        in_the_end(life).await
    });
}

#[test]
fn the_databases_host_is_away_for_a_day() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        writes(life, "notes", 2).await?;
        life.tell("the cloud is turned off");
        life.world.stop(CLOUD).await;
        let login = life.world.command.login(ALICE, LAPTOP, VM, "whoami").await;
        assert_eq!(
            login.out,
            format!("{ALICE}\n"),
            "a login needs no database: {login:?}"
        );
        life.pass(DAY).await;
        at_any_moment(life).await?;
        life.tell("the cloud is turned on");
        life.world.start(CLOUD).await;
        once_mended(life).await?;
        life.world.edit(|files| files.host(VM).revision = 2).await;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

/// Sends mail, which must arrive in [`SOON`].
async fn mail_arrives(life: &Life) -> Result<(), Broken> {
    ports::leads(life, ports::SMTP, SOON).await
}

#[test]
fn the_database_does_not_open_and_mail_arrives() {
    live(ports::files(CLOUD), async |life| {
        ports::serve(life, CLOUD);
        deploys(life, 0).await?;
        in_the_end(life).await?;
        mail_arrives(life).await?;
        let made = life.world.made().certificates;
        life.tell("the cloud is turned off and on, and its database does not open");
        life.world.unopened(true).await;
        mail_arrives(life).await?;
        life.pass(DAY).await;
        at_any_moment(life).await?;
        mail_arrives(life).await?;
        assert_eq!(
            life.world.made().certificates,
            made,
            "no name is ordered again whose certificate the database may have"
        );
        life.tell("the database's events are there again");
        life.world.unopened(false).await;
        once_mended(life).await?;
        writes(life, "notes", 2).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_user_leaves() {
    live(Files::new(), async |life| {
        life.world
            .edit(|files| files.secret = Some("a secret".to_owned()))
            .await;
        deploys(life, 0).await?;
        in_the_end(life).await?;
        life.tell("the secret's file is copied to another path, where it does not open");
        let command = &life.world.command;
        let (from, to) = (
            command.files.join(SECRET),
            "users/alice/secrets/token.secret",
        );
        let copy = command.files.join(to);
        std::fs::create_dir_all(copy.parent().expect("a directory")).expect("a directory");
        std::fs::copy(from, &copy).expect("a copy");
        let read = command.read(ALICE, LAPTOP, to).await;
        std::fs::remove_file(copy).expect("the copy is there");
        let helps = format!("run `locket seal {to} --from <OLD>`");
        assert_eq!((read.code, read.out.as_str()), (1, ""));
        assert!(read.err.contains(&helps), "{read:?}");
        life.tell("bob leaves the vm");
        life.world
            .edit(|files| _ = files.host(VM).users.remove(BOB))
            .await;
        deploys(life, 0).await?;
        in_the_end(life).await?;
        let login = life.world.command.login(BOB, LAPTOP, VM, "whoami").await;
        match login.code == 0 {
            false => Ok(()),
            true => Err(Broken {
                guarantee: "nobody_gets_in_where_they_are_not_listed",
                why: format!("{login:?}"),
            }),
        }
    });
}

#[test]
fn a_service_fails_and_runs_again_and_a_user_mistypes() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let units = async || {
            let log = life.world.command.log(LAPTOP).await.out;
            let units = log.lines().filter(|line| line.contains(".service"));
            let told = units.map(|line| line[TIME..].trim_start().to_owned());
            told.collect::<Vec<_>>()
        };
        life.tell("alice mistypes a command, and a service of the vm fails");
        let typed = life.world.command.login(ALICE, LAPTOP, VM, "whoam").await;
        assert_eq!(typed.code, 127, "{typed:?}");
        life.world.fail_unit(VM, "mail.service");
        life.pass(SOON).await;
        let failed = "error: `mail.service` on vm failed: exit-code";
        assert_eq!(units().await, [failed]);
        life.tell("the service starts and fails again, over and over");
        for _ in 0..3 {
            life.world.start_unit(VM, "mail.service", true);
            life.world.fail_unit(VM, "mail.service");
            life.pass(Duration::from_secs(50)).await;
        }
        let told = units().await;
        assert!(told.iter().all(|line| line.starts_with(failed)), "{told:?}");
        life.tell("its next start is skipped, as a file that it reads is not there");
        life.world.start_unit(VM, "mail.service", false);
        life.pass(SOON).await;
        assert_eq!(units().await, told);
        life.tell("it starts, and stays up");
        life.world.start_unit(VM, "mail.service", true);
        life.pass(DAY).await;
        let told = [told, vec!["Recovered `mail.service` on vm".to_owned()]].concat();
        assert_eq!(units().await, told);
        life.world.fail_unit(VM, "mail.service");
        life.pass(SOON).await;
        assert_eq!(units().await, [told, vec![failed.to_owned()]].concat());
        Ok(())
    });
}

#[test]
fn a_declaration_that_the_owner_did_not_sign_or_has_replaced() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        life.world.edit(|files| files.host(VM).revision = 2).await;
        deploys(life, 0).await?;
        for host in [LAPTOP, VM, CLOUD] {
            life.world.replay(host);
            life.world.forge(host);
            life.pass(Duration::from_secs(60)).await;
            at_any_moment(life).await?;
        }
        life.tell("what the vm has stored of its declaration is damaged");
        life.world.damage_declaration(VM).await;
        once_mended(life).await?;
        in_the_end(life).await
    });
}

#[test]
fn the_hosts_do_what_the_diff_shows_and_a_deploy_prints_the_same() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        in_the_end(life).await?;
        life.world
            .edit(|files| {
                files.host(VM).revision = 2;
                let text = "v=spf1 -all".to_owned();
                files.records.insert("mail.example.org".to_owned(), text);
            })
            .await;
        let before = life.world.made();
        let diff = life.world.command.diff(LAPTOP).await;
        assert_eq!(diff.code, 0, "the diff: {diff:?}");
        assert_eq!(life.world.made(), before, "a diff makes nothing");
        let changes = diff
            .out
            .lines()
            .filter(|line| line.contains("example.org: "));
        let [change] = changes.collect::<Vec<_>>()[..] else {
            panic!("one record changes: {diff:?}");
        };
        assert!(change.contains("record mail.example.org TXT"), "{change}");
        assert!(
            diff.out.contains("system-vm-2"),
            "the vm switches: {diff:?}"
        );
        let deployed = life.deploy(LAPTOP, LONG).await.expect("the deploy ends");
        assert!(deployed.out.starts_with(&diff.out), "{diff:?} {deployed:?}");
        in_the_end(life).await?;
        let mut records = life.world.made().records;
        records.retain(|record| !before.records.contains(record));
        assert_eq!(records.len(), 1, "one record is made: {records:?}");
        let made = life.world.made();
        let new = (
            made.builds - before.builds,
            made.activations - before.activations,
        );
        assert_eq!(new, (1, 1), "one system is built, and one host switches");
        Ok(())
    });
}

#[test]
fn a_change_that_a_vendor_refuses_fails_in_the_diff() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        life.tell("someone else's alias is at the name of an app to come");
        life.world.alias(&App::hostname("diary"), true);
        let (revision, host) = (1, VM.to_owned());
        let diary = App { revision, host };
        life.world
            .edit(|files| drop(files.apps.insert("diary".to_owned(), diary)))
            .await;
        let before = life.world.made().records;
        let diff = life.world.command.diff(LAPTOP).await;
        let deployed = life.deploy(LAPTOP, LONG).await.expect("the deploy ends");
        for ran in [&diff, &deployed] {
            let why = "`record diary.example.org CNAME` is not this locket's";
            assert_eq!(ran.code, 1, "{ran:?}");
            assert!(ran.out.contains(why), "{ran:?}");
        }
        assert_eq!(life.world.made().records, before, "nothing is made there");
        life.tell("the alias goes, and the same files are deployed again");
        life.world.alias(&App::hostname("diary"), false);
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_deploy_while_the_databases_host_is_down() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        life.tell("the cloud is turned off");
        life.world.stop(CLOUD).await;
        life.world.edit(|files| files.host(VM).revision = 2).await;
        let asked = Instant::now();
        let diff = life.world.command.diff(LAPTOP).await;
        assert!(
            asked.elapsed() < Duration::from_secs(30),
            "nobody waits longer"
        );
        assert_eq!(diff.code, 0, "it shows what is known: {diff:?}");
        for said in [
            "~ nixos vm: system, ",
            "note: nixos on cloud cannot say yet all that it would do: ",
            "note: cloudflare on vm cannot say yet all that it would do: ",
            "warning: this lacks what was refused before and which hosts lag",
        ] {
            let says = diff.out.lines().any(|line| line.starts_with(said));
            assert!(says, "{said}: {diff:?}");
        }
        let ended = life.deploy(LAPTOP, Duration::from_secs(5 * 60)).await;
        assert_eq!(ended, None, "it waits for the cloud");
        let serial = |host: &str| life.world.seen(host).and_then(|seen| seen.serial());
        assert_eq!([LAPTOP, VM].map(serial), [Some(3), Some(3)]);
        let runs = life.world.seen(VM).and_then(|seen| seen.runs);
        assert_eq!(runs, Some(2), "the vm needs no database to switch");
        life.tell("the cloud is turned on");
        life.world.start(CLOUD).await;
        life.settle().await;
        assert_eq!(serial(CLOUD), Some(3));
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_deploy_while_the_builder_is_off() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        life.tell("the vm, which builds, is turned off");
        life.world.stop(VM).await;
        let change = |files: &mut Files| files.host(CLOUD).revision = 2;
        life.world.edit(change).await;
        let ended = life.deploy(LAPTOP, Duration::from_secs(25 * 60)).await;
        let ended = ended.expect("it ends without the builder");
        assert_eq!(ended.code, 75, "{ended:?}");
        let told = "vm never got what it has to build; run `locket deploy` again once it answers";
        assert!(ended.out.contains(told), "{ended:?}");
        life.pass(3 * LONG).await;
        let runs = life.world.seen(CLOUD).and_then(|seen| seen.runs);
        assert_eq!(runs, Some(1), "nobody built its system");
        life.tell("the vm is turned on");
        life.world.start(VM).await;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn two_deploys_at_once_on_hosts_that_do_not_reach_each_other() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        let world = &life.world;
        life.tell("nobody reaches the laptop, and each side deploys files of its own");
        let apart = [VM, CLOUD];
        for host in apart {
            world.split(LAPTOP, host);
        }
        world.edit(|files| files.host(LAPTOP).revision = 2).await;
        let read = world.evaluations();
        let first = world.command.deploy(LAPTOP);
        let second = async {
            let evaluated = async || (world.evaluations() > read).then_some(());
            let evaluated = life.until(LONG, evaluated).await;
            evaluated.expect("the laptop's deploy reads the files");
            let other = |files: &mut Files| {
                *files = Files::new();
                files.host(VM).revision = 3;
            };
            world.edit(other).await;
            world.command.deploy(VM).await
        };
        let follows = |host: &str| world.seen(host).and_then(|seen| seen.follows);
        let healed = async {
            let signed = async || {
                let [laptop, vm] = [LAPTOP, VM].map(follows);
                let third = |of: &Option<(u64, Files)>| matches!(of, Some((3, _)));
                (third(&laptop) && third(&vm)).then(|| assert_ne!(laptop, vm))
            };
            let signed = life.until(LONG, signed).await;
            signed.expect("each side signs its own");
            life.tell("the laptop is reached again");
            for host in apart {
                world.heal(LAPTOP, host);
            }
        };
        let (first, second, ()) = futures::join!(first, second, healed);
        let (won, lost) = match first.code {
            0 => (first, second),
            _ => (second, first),
        };
        assert_eq!([won.code, lost.code], [0, 1], "one wins: {won:?} {lost:?}");
        assert!(
            lost.out.contains("was overtaken by"),
            "and one is told: {lost:?}"
        );
        let [laptop, vm, cloud] = [LAPTOP, VM, CLOUD].map(follows);
        assert!(laptop == vm && vm == cloud, "every host ends on one");
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_guest_that_a_person_made_is_configured_and_never_deleted_or_started() {
    live(Files::new(), async |life| {
        deploys(life, 0).await?;
        life.tell("a person makes two guests, and declares one");
        let hypervisor = life.world.hypervisor();
        for guest in [SPARE, "mine"] {
            let made = hypervisor.make(guest, "sound = { input = false }\n");
            made.expect("the guest's files are written");
        }
        life.world
            .edit(|files| _ = files.hosts.insert(SPARE.to_owned(), Host::new()))
            .await;
        let diff = life.world.command.diff(LAPTOP).await;
        let configured = |line: &str| line.starts_with("~ hypervisor laptop: machine spare, ");
        assert!(diff.out.lines().any(configured), "it is there: {diff:?}");
        let configured = || life.world.hypervisor().guests()[SPARE].contains("memory = ");
        life.deploy(LAPTOP, LONG).await;
        assert!(configured(), "the deploy writes its file");
        life.pass(LONG).await;
        let guests = hypervisor.guests();
        assert!(
            guests[SPARE].starts_with("sound = { input = false }\n"),
            "{guests:?}"
        );
        assert_eq!(guests["mine"], "sound = { input = false }\n");
        assert_eq!(life.world.seen(SPARE), None, "nobody starts it");
        life.tell("it is not declared any more");
        life.world
            .edit(|files| drop(files.hosts.remove(SPARE)))
            .await;
        let diff = life.world.command.diff(LAPTOP).await;
        assert!(!diff.out.contains("machine spare"), "it stays: {diff:?}");
        life.deploy(LAPTOP, LONG).await;
        life.pass(LONG).await;
        assert_eq!(hypervisor.guests(), guests, "both stay as they are");
        Ok(())
    });
}

#[test]
fn nothing_outside_the_hosts_changes_until_a_deploy_has_shown_it() {
    live(Files::new(), async |life| {
        let arrive = |files: &mut Files| {
            let text = "v=spf1 -all".to_owned();
            files.records.insert("mail.example.org".to_owned(), text);
        };
        life.world.edit(arrive).await;
        deploys(life, 0).await?;
        in_the_end(life).await?;
        let outside = || {
            let made = life.world.made();
            (made.records, made.machines, made.guests, made.writes)
        };
        let before = outside();
        life.tell("every host is installed again, from files without the record");
        life.world.edit(|files| *files = Files::new()).await;
        life.begin_again().await;
        life.pass(Duration::from_secs(60 * 60)).await;
        let serial = |host: &str| life.world.seen(host).and_then(|seen| seen.serial());
        assert_eq!([LAPTOP, VM, CLOUD].map(serial), [Some(1); 3]);
        assert_eq!(outside(), before, "nothing changes from first files");
        let diff = life.world.command.diff(LAPTOP).await;
        assert_eq!(diff.code, 0, "the diff: {diff:?}");
        let gone = |line: &str| line == "- cloudflare example.org: record mail.example.org TXT";
        assert!(diff.out.lines().any(gone), "the record goes: {diff:?}");
        assert_eq!(outside(), before, "nothing changes from a diff");
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_diff_shows_what_the_deploy_makes_and_nothing_else() {
    fn spf(text: &str) -> (String, String) {
        ("mail.example.org".to_owned(), text.to_owned())
    }
    let mut files = Files {
        records: [spf("v=spf1 -all")].into(),
        backups: true,
        ..Files::new()
    };
    files.hosts.insert(SPARE.to_owned(), Host::new());
    live(files, async |life| {
        deploys(life, 0).await?;
        in_the_end(life).await?;
        let edits: [fn(&mut Files); 2] = [
            |files| files.host(VM).revision = 2,
            |files| {
                files.records.extend([spf("v=spf1 ~all")]);
                files.secret = Some("a secret".to_owned());
            },
        ];
        // The system is built, and switched to. The record changes, and each of four hosts has the secret.
        for (edit, changes) in edits.into_iter().zip([2, 5]) {
            life.world.edit(edit).await;
            let diff = life.world.command.diff(LAPTOP).await;
            assert_eq!(diff.code, 0, "the diff: {diff:?}");
            deploys(life, 0).await?;
            in_the_end(life).await?;
            let shown = shown(&diff.out);
            let made = made(life, &shown).await;
            assert_eq!(shown, made, "what is shown is what is made: {diff:?}");
            assert_eq!(shown.len(), changes, "{shown:?}");
        }
        Ok(())
    });
}

/// A token lasts an hour, and `locketd` restarts more often than it writes the token again.
#[test]
fn a_host_can_write_its_backups_at_any_time() {
    let files = Files {
        backups: true,
        ..Files::new()
    };
    live(files, async |life| {
        deploys(life, 0).await?;
        in_the_end(life).await?;
        let admitted = || life.world.backs_up_as(CLOUD);
        let writer = Some("component:nixos@cloud".to_owned());
        let first = async || (admitted() == writer).then_some(());
        let first = life.until(LONG, first).await;
        life.tell("the cloud can write to its bucket");
        for _ in 0..3 {
            life.pass(Duration::from_secs(25 * 60)).await;
            life.world.restart(CLOUD).await;
        }
        life.pass(Duration::from_secs(60)).await;
        match first.is_some() && admitted() == writer {
            true => Ok(()),
            false => Err(Broken {
                guarantee: "a_host_can_write_its_backups_at_any_time",
                why: format!("first {first:?}, and then Google admits {:?}", admitted()),
            }),
        }
    });
}
