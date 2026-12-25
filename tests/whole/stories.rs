//! Stories: what may happen to a locket in which nothing else is wrong. Each begins where every host
//! runs the files, and ends so. A day has each once.

use std::fmt::Debug;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::LocalBoxFuture;
use serde_json::{Map, json};
use simulation::providers::Provider as _;
use simulation::providers::github::{Access, OWNER, StandIn};
use tokio::time::Instant;

use crate::command::Ran;
use crate::files::{App, CLOUD, Files, HOSTS, LAPTOP, SPARE, USER, VM, ZONE};
use crate::guarantees::{Broken, once_mended};
use crate::life::{LONG, Life};
use crate::nix::{self, PASSWORD};
use crate::ports;
use crate::world::{Answer, REPOSITORY};

pub(crate) type Story = (&'static str, for<'a> fn(&'a Life) -> Told<'a>);

type Told<'a> = LocalBoxFuture<'a, Result<(), Broken>>;

/// The stories of each half of a day. Those of the second need what the first deploys.
pub(crate) const STORIES: [&[Story]; 2] = [
    &[
        ("the owner is asked", |life| asked(life).boxed_local()),
        ("the vm is cut off as it switches", |life| {
            cut_off(life).boxed_local()
        }),
        ("a host is off as others are deployed", |life| {
            away(life).boxed_local()
        }),
        ("a person makes a guest", |life| guest(life).boxed_local()),
        ("a service of the vm fails", |life| {
            service(life).boxed_local()
        }),
    ],
    &[
        ("the vm switches often, and restarts", |life| {
            often(life).boxed_local()
        }),
        (
            "a person activates a system of the vm, whose ESP is full",
            |life| uninstalled(life).boxed_local(),
        ),
        (
            "a machine, repositories and members are taken out",
            |life| lost(life).boxed_local(),
        ),
        ("a host is to restart", |life| restarted(life).boxed_local()),
        ("a configuration is bad", |life| bad(life).boxed_local()),
        ("two deploys are made at once", |life| {
            both(life).boxed_local()
        }),
        ("nobody can tell the vm what to be", |life| {
            blank(life).boxed_local()
        }),
        ("the database does not open", |life| {
            unopened(life).boxed_local()
        }),
    ],
];

/// The time in which a host says what it sees, and its proxy serves after a start.
const SOON: Duration = Duration::from_secs(2 * 60);

/// The time in which a controller looks twice for what drifted.
const LOOKS: Duration = Duration::from_secs(31 * 60);

/// Returns that `guarantee` is broken by what was `seen`, unless it `holds`.
pub(crate) fn must(holds: bool, guarantee: &'static str, seen: impl Debug) -> Result<(), Broken> {
    let why = format!("{seen:?}");
    match holds {
        true => Ok(()),
        false => Err(Broken { guarantee, why }),
    }
}

/// Deploys the files from the laptop, which must end with `code`. Returns what the command printed.
pub(crate) async fn deploys(life: &Life, code: u8) -> Result<String, Broken> {
    let ended = life.deploy(LAPTOP, LONG).await;
    let right = ended.as_ref().is_some_and(|ended| ended.code == code);
    must(right, "a_deploy_ends_as_the_hosts_do", (code, &ended))?;
    Ok(ended.map(|ended| ended.out).unwrap_or_default())
}

/// Returns the revision that `host` runs.
fn runs(life: &Life, host: &str) -> Option<u32> {
    life.world.seen(host).and_then(|seen| seen.runs)
}

/// Lets time pass until `host` runs `revision`, for `limit`. Returns whether it does.
async fn comes_to(life: &Life, host: &str, revision: Option<u32>, limit: Duration) -> bool {
    let there = async || (runs(life, host) == revision).then_some(());
    life.until(limit, there).await.is_some()
}

/// Gives `host` another configuration, which boots the Linux kernel that it runs, or `another`. Returns
/// what it ran before, and its revision.
async fn revise(life: &Life, host: &str, another: bool) -> (Option<u32>, Option<u32>) {
    let (before, broken) = (runs(life, host), life.world.broken());
    let next = |now: u32| match another {
        true => (now / 4 + 1) * 4,
        false => (now / 4 * 4 + (now + 1) % 4).max(1),
    };
    let mut revision = next(before.unwrap_or_default());
    while broken.contains(&(host.to_owned(), revision)) {
        revision = next(revision);
    }
    let edit = |files: &mut Files| files.host(host).revision = revision;
    life.world.edit(edit).await;
    (before, Some(revision))
}

/// Gives `host` a configuration that was never built, and does not build. Returns what it runs.
async fn spoil(life: &Life, host: &str) -> Option<u32> {
    let used = |files: &Files| files.hosts.get(host).map(|host| host.revision);
    let deployed = life.deployed.borrow().iter().filter_map(used).max();
    let last = deployed.max(used(&life.world.files())).unwrap_or_default();
    let revision = (last / 4 + 1) * 4;
    life.world.break_build(host, revision);
    let edit = |files: &mut Files| files.host(host).revision = revision;
    life.world.edit(edit).await;
    runs(life, host)
}

/// Cuts the network between `host` and every other, or heals it.
fn alone(life: &Life, host: &str, alone: bool) {
    for other in HOSTS.into_iter().filter(|other| *other != host) {
        match alone {
            true => life.world.split(host, other),
            false => life.world.heal(host, other),
        }
    }
}

/// The owner is shown the changes, and nothing is made before they say yes.
async fn asked(life: &Life) -> Result<(), Broken> {
    let guarantee = "nothing_changes_before_the_owner_says_yes";
    let command = &life.world.command;
    life.pass(LONG).await;
    revise(life, VM, false).await;
    let text = |files: &mut Files| {
        let name = format!("asked.{ZONE}");
        files.records.insert(name, "a text".to_owned())
    };
    life.world.edit(|files| drop(text(files))).await;
    let now = || (life.world.made(), life.world.followed());
    let before = now();
    let unasked = command.deploy_unasked(LAPTOP).await;
    let says = unasked.code != 0 && unasked.err.contains("--yes");
    must(says, guarantee, unasked)?;
    for answer in ["", "n", "maybe"] {
        let (deployed, shown) = command.deploy_answered(LAPTOP, answer).await;
        let asks = shown.contains("deploy these changes?");
        must(asks && !deployed, guarantee, (answer, shown))?;
    }
    let (_, first) = life.world.first_files(VM).await;
    let says = (first.err).contains("the files differ from what this machine runs");
    must(
        says,
        "first_files_that_differ_from_what_runs_are_said_to",
        first,
    )?;
    life.pass(SOON).await;
    must(before == now(), guarantee, (before, now()))?;
    life.deployed.borrow_mut().push(life.world.files());
    let (deployed, shown) = command.deploy_answered(LAPTOP, "y").await;
    must(deployed, "a_deploy_ends_as_the_hosts_do", shown)
}

/// Whoever deploys is told which host restarts, and names it if it is the one that they work on.
async fn restarted(life: &Life) -> Result<(), Broken> {
    let guarantee = "a_host_restarts_only_once_that_is_said";
    let command = &life.world.command;
    revise(life, VM, true).await;
    life.world.edit(|files| files.large = !files.large).await;
    let restarts = [
        format!("warning: {VM} restarts: its kernel changes\n"),
        format!("warning: {CLOUD} restarts: its machine type changes\n"),
    ];
    let named = "--losing \"system vm\"";
    let (there, elsewhere) = (command.diff(VM).await, command.diff(LAPTOP).await);
    let said = [&there, &elsewhere].map(|diff| restarts.iter().all(|it| diff.out.contains(it)));
    let asked = [&there, &elsewhere].map(|diff| diff.out.contains(named));
    let right = said == [true, true] && asked == [true, false];
    must(right, guarantee, (there, elsewhere))?;
    alone(life, VM, true);
    let away = command.diff(LAPTOP).await;
    alone(life, VM, false);
    let may = away.out.contains(&format!("warning: {VM} may restart: "));
    must(may, guarantee, away)?;
    let boots = || [VM, CLOUD].map(|host| life.world.seen(host).map(|seen| seen.boots));
    let before = boots();
    let unnamed = command.deploy_losing(VM, &[]).await;
    life.pass(SOON).await;
    let refused = unnamed.code == 1 && unnamed.err.contains(named) && boots() == before;
    must(refused, guarantee, unnamed)?;
    life.deployed.borrow_mut().push(life.world.files());
    let deployed = command.deploy_losing(LAPTOP, &[]).await;
    let mut booted = boots().into_iter().zip(before);
    let booted = booted.all(|(now, before)| now > before);
    must(deployed.code == 0 && booted, guarantee, deployed)
}

/// What cannot be made again goes only once the owner names each: a machine with its disk, a repository, and
/// the rest of the repositories. One that the owner made by hand stays.
async fn lost(life: &Life) -> Result<(), Broken> {
    let guarantee = "what_cannot_be_made_again_goes_only_once_it_is_named";
    let command = &life.world.command;
    let there = || {
        let made = life.world.made();
        let mut machines = made.instances().into_iter().chain(made.guests);
        let machine = machines.any(|machine| machine == SPARE);
        (machine, made.repositories)
    };
    let has = |machine: bool, repositories: &[&str]| {
        let repositories = repositories.iter().map(|name| format!("repository {name}"));
        (machine, repositories.collect::<Vec<_>>())
    };
    let add = |files: &mut Files| {
        files.hosts.entry(SPARE.to_owned()).or_default();
        github(files, Some(&["docs", "site"]));
    };
    life.world.edit(add).await;
    deploys(life, 0).await?;
    let all = has(true, &[REPOSITORY, "docs", "site"]);
    must(there() == all, "a_deploy_ends_as_the_hosts_do", there())?;
    let remove = |files: &mut Files| {
        files.hosts.remove(SPARE);
        github(files, Some(&["site"]));
    };
    life.world.edit(remove).await;
    let diff = command.diff(LAPTOP).await;
    let named = |resource: &str| diff.out.contains(&format!("--losing \"{resource}\""));
    let options = diff.out.matches("--losing \"").count();
    let all_named = options == 2 && named("machine spare") && named("repository docs");
    must(all_named && diff.code == 1, guarantee, &diff)?;
    let docs = "repository docs";
    let key = "laptop/hypervisor/laptop/machine spare";
    for unnamed in [&[][..], &[docs], &[SPARE, docs], &[key, docs]] {
        let ran = command.deploy_losing(LAPTOP, unnamed).await;
        let shown = ran.err.contains("`machine spare`");
        must(ran.code == 1 && shown, guarantee, (unnamed, ran))?;
    }
    let (deployed, shown) = command.deploy_answered(LAPTOP, "y").await;
    let asks = shown.contains("to lose ");
    must(asks && !deployed, guarantee, shown)?;
    life.pass(SOON).await;
    must(there() == all, guarantee, there())?;
    deploys(life, 0).await?;
    let left = has(false, &[REPOSITORY, "site"]);
    must(there() == left, guarantee, there())?;
    taken_out(life).await?;
    renamed(life).await?;
    archived(life).await?;
    must(there() == left, guarantee, there())?;
    life.world.edit(|files| github(files, Some(&[]))).await;
    let ran = command.deploy_losing(LAPTOP, &[]).await;
    let shown = ran.err.contains("`repository site`");
    must(ran.code == 1 && shown, guarantee, ran)?;
    deploys(life, 0).await?;
    let left = has(false, &[REPOSITORY]);
    must(there() == left, guarantee, there())?;
    members(life).await?;
    life.world.edit(|files| github(files, None)).await;
    deploys(life, 0).await.map(drop)
}

/// Gives the files an owner on GitHub who has `repositories`, or none.
pub(crate) fn github(files: &mut Files, repositories: Option<&[&str]>) {
    let owner = repositories.map(|names| {
        let repositories = names.iter().map(|name| {
            let fields = json!({ "archived": false });
            (format!("repository {name}"), fields)
        });
        json!({ OWNER: repositories.collect::<Map<_, _>>() })
    });
    match owner {
        Some(owner) => files.accounts.insert("github".to_owned(), owner),
        None => files.accounts.remove("github"),
    };
}

/// The files name all the members of an organization, and one that they lack is removed only by name.
async fn members(life: &Life) -> Result<(), Broken> {
    let guarantee = "whoever_the_files_do_not_name_is_removed_by_name";
    let command = &life.world.command;
    let owner = || life.world.stand_ins().github.lock().owner().clone();
    let named = |files: &mut Files, members: serde_json::Value| {
        let account = json!({ OWNER: { "members": members } });
        drop(files.accounts.insert("github".to_owned(), account));
    };
    {
        let mut provider = life.world.stand_ins().github.lock();
        let members = &mut provider.owner().members;
        members.extend(["user", "guest"].map(|login| (login.to_owned(), "admin".to_owned())));
    }
    let all = json!({ "User": "admin", "guest": "member", "new": "member" });
    life.world.edit(|files| named(files, all)).await;
    deploys(life, 0).await?;
    let expected = [("guest", "member"), ("user", "admin")];
    let expected = expected.map(|(login, role)| (login.to_owned(), role.to_owned()));
    let invited = owner().invitations.contains_key("new");
    must(
        owner().members == expected.into() && invited,
        guarantee,
        owner(),
    )?;
    let one = json!({ "user": "admin" });
    life.world.edit(|files| named(files, one)).await;
    let ran = command.deploy_losing(LAPTOP, &[]).await;
    let shown = ran.err.contains("--losing \"members\"") && owner().members.len() == 2;
    must(ran.code == 1 && shown, guarantee, ran)?;
    deploys(life, 0).await?;
    let left = owner();
    let alone = left.members.keys().eq(["user"]) && left.invitations.is_empty();
    must(alone, guarantee, left)
}

/// The account on GitHub is taken out, which loses nothing: what was made there stays, and is named. The
/// account is put back, and nothing is made twice.
async fn taken_out(life: &Life) -> Result<(), Broken> {
    let guarantee = "an_account_that_is_taken_out_is_left_as_it_is";
    let command = &life.world.command;
    let provider = || life.world.stand_ins().github.lock();
    let written = provider().writes().len();
    life.world.edit(|files| github(files, None)).await;
    let site = format!("github {}: repository site as it is", OWNER);
    let diff = command.diff(LAPTOP).await;
    let shown = diff.out.contains(&format!("this leaves {site}"));
    let token = "the token of `github` stays valid until it is revoked there";
    must(
        diff.code == 0 && shown && diff.out.contains(token),
        guarantee,
        &diff,
    )?;
    let ran = command.deploy_losing(LAPTOP, &[]).await;
    must(ran.code == 0, guarantee, ran)?;
    let asked = provider().requests().len();
    life.pass(LOOKS).await;
    let more = provider().requests().len() - asked;
    must(
        more == 0,
        "a_provider_without_an_account_is_asked_nothing",
        more,
    )?;
    life.world
        .edit(|files| github(files, Some(&["site"])))
        .await;
    deploys(life, 0).await?;
    let more = provider().writes().len() - written;
    must(more == 0, guarantee, more)
}

/// A repository that was renamed on GitHub is not made again by the name that it had, while the others of
/// its owner are made. It is the locket's again once the files have the name that it has.
async fn renamed(life: &Life) -> Result<(), Broken> {
    let guarantee = "a_repository_that_was_renamed_is_not_made_again";
    let provider = || life.world.stand_ins().github.lock();
    let has = |names: &[&str]| {
        let names = names.iter().map(|name| format!("repository {name}"));
        life.world.made().repositories == names.collect::<Vec<_>>()
    };
    provider().owner().rename("site", "page");
    let both = |files: &mut Files| github(files, Some(&["docs", "site"]));
    life.world.edit(both).await;
    let ran = life.world.command.deploy_losing(LAPTOP, &[]).await;
    let why = format!("it was renamed to `{OWNER}/page` on GitHub: name it so in the files");
    must(ran.code == 1 && ran.out.contains(&why), guarantee, ran)?;
    must(
        has(&[REPOSITORY, "docs", "page"]),
        guarantee,
        life.world.made(),
    )?;
    let named = async |name: &'static str| {
        life.world.edit(|files| github(files, Some(&[name]))).await;
        deploys(life, 0).await?;
        must(has(&[REPOSITORY, name]), guarantee, life.world.made())
    };
    named("page").await?;
    provider().owner().rename("page", "site");
    named("site").await
}

/// A repository that the files have archived is not opened by a token that cannot read its mark. One that may
/// read it and not write it opens the repository once for a deploy, and archives it again, also where it was
/// left open. It gets the mark once the token may write it.
async fn archived(life: &Life) -> Result<(), Broken> {
    let guarantee = "a_repository_whose_mark_is_refused_stays_archived";
    let provider = || life.world.stand_ins().github.lock();
    let is = |archived: bool, marked: bool| {
        let mut provider = provider();
        let owner = provider.owner();
        let has = owner.repositories["old"]["archived"] == json!(archived);
        must(
            has && owner.mark("old").is_some() == marked,
            guarantee,
            owner,
        )
    };
    let opened = |times: usize| {
        let opened = provider().opened;
        must(opened == times, guarantee, ("opened", opened))
    };
    provider().owner().add("old", true);
    provider().variables = Access::None;
    let add = |files: &mut Files| {
        github(files, Some(&["old", "site"]));
        let account = files.accounts.get_mut("github").expect("the account");
        account[OWNER]["repository old"] = json!({ "archived": true });
    };
    life.world.edit(add).await;
    let ended = life.deploy(LAPTOP, SOON).await;
    must(ended.is_none(), guarantee, &ended)?;
    is(true, false)?;
    opened(0)?;

    provider().variables = Access::Read;
    let ended = life.ended(LAPTOP, LONG).await;
    let why = "the variable `LOCKET` of `old`";
    let right = |ended: &Ran| ended.code == 1 && ended.out.contains(why);
    must(ended.as_ref().is_some_and(right), guarantee, &ended)?;
    is(true, false)?;
    let open = |provider: &mut StandIn| {
        let old = provider.owner().repositories.get_mut("old");
        old.expect("the repository")["archived"] = json!(false);
    };
    open(&mut provider());
    life.pass(LOOKS).await;
    is(true, false)?;
    opened(1)?;

    provider().variables = Access::Write;
    deploys(life, 0).await?;
    is(true, true)?;
    opened(2)?;
    life.world
        .edit(|files| github(files, Some(&["site"])))
        .await;
    deploys(life, 0).await.map(drop)
}

/// The vm keeps a system only once another host has answered it, and does not try it again. An app of the vm's comes
/// and goes back with it.
async fn cut_off(life: &Life) -> Result<(), Broken> {
    const VISITS: &str = "visits";
    let visits = |revision| {
        let hosts = vec![VM.to_owned()];
        move |files: &mut Files| {
            drop(files.apps.insert(
                VISITS.to_owned(),
                App {
                    revision,
                    hosts,
                    ..App::default()
                },
            ))
        }
    };
    life.world.edit(visits(1)).await;
    deploys(life, 0).await?;
    for (kept, another) in (1..).zip([false, true]) {
        let guarantee = "a_host_keeps_a_system_only_once_another_host_has_answered";
        life.world.edit(visits(kept + 1)).await;
        let (before, after) = revise(life, VM, another).await;
        alone(life, VM, true);
        life.deploy(VM, Duration::ZERO).await;
        let tries = comes_to(life, VM, after, LONG).await;
        must(tries, guarantee, ("it does not try", after))?;
        let undone = comes_to(life, VM, before, LONG).await;
        must(undone, guarantee, ("it keeps", after))?;
        alone(life, VM, false);
        let again = comes_to(life, VM, after, LONG).await;
        must(!again, guarantee, ("it tries again", after))?;
        life.settle().await;
        let went_back = async || {
            let shown = life.world.notes(VISITS).await?;
            (shown.revision == kept).then_some(())
        };
        let went_back = life.until(SOON, went_back).await.is_some();
        must(went_back, "an_app_goes_back_with_its_hosts_system", kept)?;
        deploys(life, 0).await?;
    }
    life.world
        .edit(|files| drop(files.apps.remove(VISITS)))
        .await;
    deploys(life, 0).await?;
    away_as_it_switches(life).await
}

/// The network of the laptop goes away as it switches. It goes back once its time is over, or as it starts again.
async fn away_as_it_switches(life: &Life) -> Result<(), Broken> {
    let guarantee = "a_mac_goes_back_from_a_system_that_no_other_host_answers";
    for restarts in [false, true] {
        let (before, after) = revise(life, LAPTOP, false).await;
        life.deploy(LAPTOP, Duration::ZERO).await;
        let activates = async || life.world.activates(LAPTOP).then_some(());
        let activates = life.until(LONG, activates).await.is_some();
        must(activates, guarantee, "it does not switch")?;
        alone(life, LAPTOP, true);
        let tries = comes_to(life, LAPTOP, after, SOON).await;
        must(tries, guarantee, ("it does not try", after))?;
        let limit = if restarts {
            life.world.stop(LAPTOP).await;
            life.world.start(LAPTOP).await;
            SOON
        } else {
            LONG
        };
        let undone = comes_to(life, LAPTOP, before, limit).await;
        must(undone, guarantee, ("it keeps", after))?;
        alone(life, LAPTOP, false);
        let again = comes_to(life, LAPTOP, after, LONG).await;
        must(!again, guarantee, ("it tries again", after))?;
        life.settle().await;
        deploys(life, 0).await?;
        must(runs(life, LAPTOP) == after, guarantee, runs(life, LAPTOP))?;
    }
    Ok(())
}

/// A deploy waits for no host that is off, and says which. The host catches up by itself, but for what
/// the builder never got.
async fn away(life: &Life) -> Result<(), Broken> {
    for host in [CLOUD, LAPTOP, VM] {
        let guarantee = "a_deploy_says_which_host_does_not_run_it_yet";
        life.tell(format!("{host} is turned off"));
        life.world.stop(host).await;
        let other = if host == VM { CLOUD } else { VM };
        let from = if host == LAPTOP { VM } else { LAPTOP };
        let (before, after) = revise(life, other, false).await;
        let asked = Instant::now();
        let diff = life.world.command.diff(from).await;
        let soon = asked.elapsed() < Duration::from_secs(30);
        must(soon && diff.code == 0, "a_diff_waits_for_no_host", &diff)?;
        let lacks = "warning: this lacks what was refused before, which hosts lag and which have no new backup";
        let says = diff.out.contains(lacks) == (host == CLOUD);
        must(says, "a_diff_says_what_it_lacks", &diff)?;
        let ended = life.deploy(from, LONG).await;
        let said = match host {
            VM => "vm never got what it has to build; run `locket deploy` again once it answers"
                .to_owned(),
            _ => format!("{host} does not run it yet"),
        };
        let says = |ended: &Ran| ended.code == 75 && ended.out.contains(&said);
        must(ended.as_ref().is_some_and(says), guarantee, &ended)?;
        let waits = "warning: vm does not have what it builds yet, and is given it again: ";
        let says = |ended: &Ran| ended.out.contains(waits) == (host == VM);
        let guarantee = "a_deploy_says_why_the_builder_is_given_the_derivations_again";
        must(ended.as_ref().is_some_and(says), guarantee, &ended)?;
        let expected = if host == VM { before } else { after };
        let found = runs(life, other);
        must(
            found == expected,
            "a_host_needs_no_other_to_switch",
            (other, found),
        )?;
        life.world.start(host).await;
        once_mended(life).await?;
        deploys(life, 0).await?;
    }
    Ok(())
}

/// A guest that a person made is never changed, also where the files name it.
async fn guest(life: &Life) -> Result<(), Broken> {
    if life.world.files().abroad {
        return Ok(());
    }
    let guarantee = "a_guest_that_a_person_made_is_theirs";
    let hypervisor = life.world.hypervisor();
    let sound = "sound = { input = false }\n";
    hypervisor.write(SPARE, Some(sound)).expect("it is made");
    let edit = |files: &mut Files| {
        drop(
            files
                .hosts
                .insert(SPARE.to_owned(), crate::files::Host::default()),
        )
    };
    life.world.edit(edit).await;
    let diff = life.world.command.diff(LAPTOP).await;
    let refused = diff.out.contains("machine spare") && diff.out.contains("is not this locket's");
    must(refused && diff.code == 1, guarantee, diff)?;
    life.deploy(LAPTOP, LONG).await;
    life.pass(LONG).await;
    let config = || hypervisor.guests().remove(SPARE).unwrap_or_default();
    let kept = config() == sound && !life.world.runs(SPARE);
    must(kept, guarantee, config())?;
    life.world
        .edit(|files| drop(files.hosts.remove(SPARE)))
        .await;
    deploys(life, 0).await?;
    life.pass(LONG).await;
    must(config() == sound, guarantee, config())?;
    hypervisor.write(SPARE, None).expect("they delete it");
    Ok(())
}

/// The log says once that a service fails, and once that it runs again. What the service wrote is there without
/// the secret that is in it.
async fn service(life: &Life) -> Result<(), Broken> {
    let guarantee = "the_log_says_which_service_fails_and_that_it_runs_again";
    let (world, unit) = (&life.world, "mail.service");
    let failed = "error: `mail.service` on vm failed: exit-code";
    let said = async || {
        let log = world.command.log(LAPTOP).await.out;
        let mut lines = log.lines().rev();
        let last = lines.find(|line| line.contains(unit));
        last.unwrap_or_default().to_owned()
    };
    // A program that a person runs is a unit too, and none of the host's.
    let typed = world.command.login(USER, LAPTOP, VM, "whoam").await;
    must(
        typed.code == 127,
        "a_login_ends_with_the_programs_code",
        typed,
    )?;
    let password = world.file(VM, &format!("/run/secrets/{PASSWORD}"));
    let password = password.expect("the vm has the password of its backup");
    let password = password.trim();
    for _ in 0..3 {
        world.start_unit(VM, unit, true);
        world.fail_unit(VM, unit, &format!("no login with `{password}`"));
        life.pass(Duration::from_secs(50)).await;
    }
    // Its next start is skipped, as a file that it reads is not there.
    world.start_unit(VM, unit, false);
    life.pass(SOON).await;
    // A failure within a minute of another is counted with it.
    must(said().await.contains(failed), guarantee, said().await)?;
    let log = world.command.log(LAPTOP).await.out;
    let wrote = log.contains("\n    no login with `***`\n");
    must(wrote, guarantee, log)?;
    let secret = !world.records(password).await;
    must(secret, "the_log_has_no_secret_that_a_service_wrote", unit)?;
    world.start_unit(VM, unit, true);
    life.pass(LONG).await;
    let runs = said().await.ends_with("Recovered `mail.service` on vm");
    must(runs, guarantee, said().await)
}

/// The vm switches more often in one boot than its menu has entries, and starts with the last. Its
/// power goes again before that is confirmed: it falls back, and goes on by itself. The next time a deploy
/// comes first, whose system does not start: the vm runs what it fell back to.
async fn often(life: &Life) -> Result<(), Broken> {
    for _ in 0..6 {
        revise(life, VM, false).await;
        deploys(life, 0).await?;
    }
    let last = runs(life, VM);
    for refuses in [false, true] {
        for (start, keeps) in [(1, true), (2, false)] {
            life.world.stop(VM).await;
            life.world.start(VM).await;
            let found = runs(life, VM);
            let guarantee = "a_host_starts_with_the_system_that_it_keeps";
            must((found == last) == keeps, guarantee, (start, found, last))?;
        }
        let begins = if refuses {
            revise(life, VM, false).await;
            life.world.break_activation(VM, true);
            deploys(life, 1).await?;
            life.world.break_activation(VM, false);
            "~ ".to_owned()
        } else {
            format!("warning: {VM} does not run it yet: ")
        };
        let mut diff = None;
        let says = async || {
            let mut found = life.world.files();
            found.host(VM).revision = runs(life, VM)?;
            let (runs, _) = nix::system(&found, VM);
            let line = format!("{begins}nixos {VM}: system, runs {runs} -> ");
            let shown = diff.insert(life.world.command.diff(LAPTOP).await);
            shown.out.contains(&line).then_some(())
        };
        let says = life.until(SOON, says).await.is_some();
        must(says, "a_diff_says_what_a_host_runs_instead", &diff)?;
        if refuses {
            let found = runs(life, VM);
            must(
                found != last,
                "a_host_runs_what_it_ran_until_another_system_does",
                found,
            )?;
        } else {
            let again = comes_to(life, VM, last, LONG).await;
            let guarantee = "a_host_that_fell_back_goes_on_by_itself";
            must(again, guarantee, runs(life, VM))?;
            // It keeps the system once its boot entry is written.
            life.pass(SOON).await;
        }
    }
    revise(life, VM, false).await;
    deploys(life, 0).await.map(drop)
}

/// The vm waits with its switch until an activation that a person began has ended. Then its boot entry cannot be
/// written: it runs the new system, and restarts into the old one, until a deploy after that is mended.
async fn uninstalled(life: &Life) -> Result<(), Broken> {
    let guarantee = "a_host_waits_for_an_activation_that_a_person_began";
    life.world.activate_by_hand(VM, true);
    let (before, after) = revise(life, VM, false).await;
    life.deploy(LAPTOP, Duration::ZERO).await;
    // Longer than a switch may take to be confirmed.
    life.pass(Duration::from_secs(15 * 60)).await;
    must(runs(life, VM) == before, guarantee, runs(life, VM))?;
    life.world.activate_by_hand(VM, false);
    let ended = life.ended(LAPTOP, LONG).await;
    let right = ended.as_ref().is_some_and(|ended| ended.code == 0);
    must(right && runs(life, VM) == after, guarantee, ended)?;

    let guarantee = "a_host_whose_boot_entry_cannot_be_written_runs_the_new_system";
    let (before, after) = revise(life, VM, false).await;
    life.world.fill_boot(VM, true);
    let said = deploys(life, 75).await?;
    let why = "the host runs the new system, but a restart starts the old one until the boot entry of the new \
               is written: ";
    must(
        said.contains(why) && said.contains("No space left on device"),
        guarantee,
        said,
    )?;
    must(runs(life, VM) == after, guarantee, runs(life, VM))?;
    life.world.stop(VM).await;
    life.world.start(VM).await;
    must(runs(life, VM) == before, guarantee, runs(life, VM))?;
    // It is giving the new system up, for the deploy before.
    deploys(life, 75).await?;
    must(runs(life, VM) == after, guarantee, runs(life, VM))?;
    life.world.fill_boot(VM, false);
    let said = deploys(life, 0).await?;
    let guarantee = "what_failed_is_tried_at_once_by_another_deploy_of_the_same_files";
    must(
        said.contains("note: the files are those of deploy") && said.contains(" failed before"),
        guarantee,
        said,
    )
}

/// A configuration that does not build or start is refused, and its host runs what it ran. It is not
/// tried again, also where `locketd` restarts, but by a host whose disk is new.
async fn bad(life: &Life) -> Result<(), Broken> {
    for host in [LAPTOP, CLOUD, VM] {
        let guarantee = "a_host_runs_what_it_ran_until_another_system_does";
        let good = life.world.files();
        let before = spoil(life, host).await;
        deploys(life, 1).await?;
        let found = runs(life, host);
        must(found == before, guarantee, (host, before, found))?;
        let (_, after) = revise(life, host, false).await;
        life.world.break_activation(host, true);
        deploys(life, 1).await?;
        life.world.break_activation(host, false);
        life.world.restart(host).await;
        let again = comes_to(life, host, after, LONG).await;
        must(!again, guarantee, (host, before, runs(life, host)))?;
        // The builder's store would lack what the other hosts copy from it, until a deploy.
        if host == CLOUD {
            life.lose(host).await;
            let joins = comes_to(life, host, after, LONG).await;
            must(
                joins,
                "a_new_disk_remembers_nothing_given_up",
                (host, after),
            )?;
        } else {
            life.world.edit(|files| *files = good).await;
        }
        deploys(life, 0).await?;
    }
    Ok(())
}

/// The laptop is reached by no other as it deploys, and the vm deploys other files. One is told.
async fn both(life: &Life) -> Result<(), Broken> {
    let guarantee = "of_two_deploys_at_once_one_wins_and_the_other_is_told";
    let serial = |host| life.world.seen(host).and_then(|seen| seen.serial());
    let before = serial(LAPTOP);
    alone(life, LAPTOP, true);
    let (undone, _) = revise(life, LAPTOP, false).await;
    life.deploy(LAPTOP, Duration::ZERO).await;
    let undo = |files: &mut Files| files.host(LAPTOP).revision = undone.unwrap_or(1);
    life.world.edit(undo).await;
    revise(life, VM, false).await;
    life.deploy(VM, Duration::ZERO).await;
    let signed = async || {
        [LAPTOP, VM]
            .iter()
            .all(|host| serial(host) > before)
            .then_some(())
    };
    let signed = life.until(LONG, signed).await;
    must(signed.is_some(), guarantee, "each side signs its own")?;
    alone(life, LAPTOP, false);
    let mut ended = Vec::new();
    for host in [LAPTOP, VM] {
        ended.push(life.ended(host, LONG).await);
    }
    let code = |code: u8| ended.iter().flatten().find(|ended| ended.code == code);
    let told = code(1).is_some_and(|lost| lost.out.contains("was overtaken by"));
    must(told && code(0).is_some(), guarantee, &ended)?;
    let follows = HOSTS.map(|host| life.world.seen(host).and_then(|seen| seen.follows));
    let mut follows = follows.iter().flatten();
    let first = follows.next();
    must(
        follows.all(|it| Some(it) == first),
        guarantee,
        "every host ends on one",
    )?;
    deploys(life, 0).await?;
    Ok(())
}

/// A host with an empty disk that reaches no other opens for the locket's key alone. What is damaged of
/// a declaration is as good as gone.
async fn blank(life: &Life) -> Result<(), Broken> {
    let command = &life.world.command;
    life.world.stop(CLOUD).await;
    alone(life, VM, true);
    life.blank(VM).await;
    life.pass(SOON).await;
    let follows = life.world.seen(VM).and_then(|seen| seen.follows);
    must(
        follows.is_none(),
        "a_host_follows_only_what_the_owner_deployed",
        follows,
    )?;
    let root = command.recover(LAPTOP, VM, "whoami").await;
    must(
        root.out == "root\n",
        "the_lockets_key_opens_every_host_whatever_it_runs",
        root,
    )?;
    let user = command.login(USER, LAPTOP, VM, "whoami").await;
    must(
        user.code != 0,
        "nobody_gets_in_where_they_are_not_listed",
        user,
    )?;
    alone(life, VM, false);
    life.world.start(CLOUD).await;
    once_mended(life).await?;
    life.world.damage_declaration(VM).await;
    once_mended(life).await?;
    // The vm builds, and is given what it builds by whoever deploys.
    deploys(life, 0).await?;
    Ok(())
}

/// The proxies of the database's host and of an app's start without the database, and serve what they
/// served. They order no name again whose certificate may be there.
async fn unopened(life: &Life) -> Result<(), Broken> {
    let mail = !life.world.files().ports.is_empty();
    let made = || life.world.made().certificates;
    let before = made();
    life.world.unopened(true).await;
    life.world.restart(VM).await;
    let site = async || match life.world.get("notes", "/grown").await {
        Answer::Ok(_) => Some(()),
        Answer::Refused(..) | Answer::None(_) => None,
    };
    let site = life.until(SOON, site).await;
    must(site.is_some(), "an_app_is_served_without_the_database", "")?;
    if mail {
        ports::leads(life, ports::SMTP, SOON).await?;
    }
    life.pass(LONG).await;
    must(before == made(), "a_name_is_ordered_once", (before, made()))?;
    life.world.unopened(false).await;
    once_mended(life).await?;
    let kept = life.until(LONG, async || life.note("notes").await.then_some(()));
    must(kept.await.is_some(), "an_app_takes_notes", "it takes none")
}
