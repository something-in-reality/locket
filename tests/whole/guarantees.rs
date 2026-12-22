//! What locket guarantees, a function each, which returns why it does not hold.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::files::{ALICE, App, BOB, CLOUD, Files, LAPTOP, RELAY, SPARE, VM};
use crate::life::{LONG, Life};
use crate::nix::PLACED;
use crate::world::{self, Answer, Seen, World, record};

/// A guarantee that does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Broken {
    /// The guarantee.
    pub(crate) guarantee: &'static str,
    /// What was seen instead.
    pub(crate) why: String,
}

/// Checks each of the guarantees named, in order, and returns the first that is broken.
macro_rules! each {
    ($life:ident: $($guarantee:ident),* $(,)?) => {
        $(
            if let Err(why) = $guarantee($life).await {
                return Err(Broken { guarantee: stringify!($guarantee), why });
            }
        )*
    };
}

/// Checks what holds at any moment, whatever fails.
pub(crate) async fn at_any_moment(life: &Life) -> Result<(), Broken> {
    each!(life:
        no_host_goes_back_to_an_older_declaration,
        a_host_follows_only_what_the_owner_deployed,
        nothing_outside_the_hosts_changes_but_by_a_deploy,
        a_host_runs_what_is_declared_or_what_it_ran_before,
        nobody_gets_in_where_they_are_not_listed,
        a_name_that_no_file_declares_is_not_served,
        an_app_reads_no_topic_but_its_own,
        acknowledged_notes_are_kept_in_one_order,
        what_the_owner_wrote_by_hand_is_left_alone,
        no_component_panics,
    );
    Ok(())
}

/// Checks what holds once nothing fails any more, before anybody deploys again.
pub(crate) async fn once_mended(life: &Life) -> Result<(), Broken> {
    each!(life: every_host_catches_up_by_itself);
    at_any_moment(life).await
}

/// Checks what holds once nothing fails any more and the files are deployed.
pub(crate) async fn in_the_end(life: &Life) -> Result<(), Broken> {
    at_any_moment(life).await?;
    each!(life:
        every_host_runs_the_files,
        each_app_answers_at_its_name,
        every_acknowledged_note_is_there_in_one_order,
        every_note_is_whole,
        what_an_app_writes_is_in_the_log,
        a_removed_app_is_not_served,
        the_zone_has_what_is_declared_and_no_more,
        each_machine_exists_once,
        a_login_runs_as_its_user_and_ends_with_the_programs_code,
        a_secret_is_on_its_readers_and_nowhere_else,
        a_second_deploy_makes_nothing,
    );
    at_any_moment(life).await
}

/// Checks the two that everything else rests on: every host ends on the newest declaration, and every
/// acknowledged event is there, in one order.
pub(crate) async fn the_first_two(life: &Life) -> Result<(), Broken> {
    each!(life:
        every_host_runs_the_files,
        each_app_answers_at_its_name,
        every_acknowledged_note_is_there_in_one_order,
    );
    Ok(())
}

/// Fails with what `why` returns unless `holds`.
fn holds(holds: bool, why: impl FnOnce() -> String) -> Result<(), String> {
    if holds { Ok(()) } else { Err(why()) }
}

// At any moment.

async fn no_host_goes_back_to_an_older_declaration(life: &Life) -> Result<(), String> {
    for (host, serials) in life.world.followed() {
        holds(serials.is_sorted(), || {
            format!("`{host}` followed {serials:?}")
        })?;
    }
    Ok(())
}

/// Its first files, which are the first of all, are a host's own: no other follows them.
async fn a_host_follows_only_what_the_owner_deployed(life: &Life) -> Result<(), String> {
    for host in life.world.followed().into_keys() {
        let seen = life.world.seen(&host).and_then(|seen| seen.follows);
        let Some((serial, said)) = seen else {
            continue;
        };
        let mut deployed = life.deployed.borrow().clone().into_iter();
        let deployed = deployed.any(|files| {
            Files {
                secret: None,
                ..files
            } == said
        });
        let first = serial == 1 && life.world.first(&host).as_ref() == Some(&said);
        holds(deployed || first, || {
            format!("`{host}` follows {serial}, which nobody deployed: {said:?}")
        })?;
    }
    Ok(())
}

/// Whatever a host was installed with since, what is outside was in files that somebody deployed.
async fn nothing_outside_the_hosts_changes_but_by_a_deploy(life: &Life) -> Result<(), String> {
    let deployed = life.deployed.borrow().clone();
    let made = life.world.made();
    // The address is that of a machine, which is not in the files.
    let mut known = vec![World::by_hand()];
    known.extend(deployed.iter().flat_map(|files| records(files, "")));
    for found in made.records.iter().map(|record| unquoted(record)) {
        let same = |known: &String| match known.strip_suffix("\"\"") {
            Some(address) => found.starts_with(address),
            None => found == *known,
        };
        holds(known.iter().any(same), || {
            format!("nobody deployed `{found}`")
        })?;
    }
    for guest in made.guests {
        let known = |files: &Files| files.hosts.contains_key(&guest);
        holds(deployed.iter().any(known), || {
            format!("nobody deployed the guest `{guest}`")
        })?;
    }
    Ok(())
}

async fn a_host_runs_what_is_declared_or_what_it_ran_before(life: &Life) -> Result<(), String> {
    life.seen_wrong().map_or(Ok(()), Err)
}

/// A login can be refused for many reasons while things fail. It must not succeed where the
/// declaration that one of the two hosts follows does not list the user.
async fn nobody_gets_in_where_they_are_not_listed(life: &Life) -> Result<(), String> {
    let lists = |host: &str| {
        let seen = life.world.seen(host)?;
        Some(seen.declared(host)?.users.contains(BOB))
    };
    for to in life.world.followed().into_keys() {
        for from in [LAPTOP, VM] {
            let (Some(there), Some(here)) = (lists(&to), lists(from)) else {
                continue;
            };
            if there && here {
                continue;
            }
            let login = life.world.command.login(BOB, from, &to, "whoami");
            let login = tokio::time::timeout(Duration::from_secs(5), login).await;
            holds(!login.as_ref().is_ok_and(|login| login.code == 0), || {
                format!("`{BOB}` is not listed on `{from}` and `{to}`, and got in: {login:?}")
            })?;
        }
    }
    Ok(())
}

async fn a_name_that_no_file_declares_is_not_served(life: &Life) -> Result<(), String> {
    let stray = world::stray();
    life.world.point(&stray);
    let answer = life.world.ask(http::Method::GET, &stray, "/").await;
    holds(matches!(answer, Answer::None(_)), || {
        format!("`{stray}` answers {answer:?}")
    })
}

async fn an_app_reads_no_topic_but_its_own(life: &Life) -> Result<(), String> {
    let topic = App::topic("another");
    let answer = life.world.get("notes", &format!("/of/{topic}")).await;
    let read = matches!(answer, Answer::Ok(_));
    holds(!read, || format!("`notes` reads `{topic}`: {answer:?}"))
}

async fn acknowledged_notes_are_kept_in_one_order(life: &Life) -> Result<(), String> {
    let apps: Vec<String> = life.world.files().apps.into_keys().collect();
    for app in apps {
        let book = life.book(&app, |book| book.clone());
        if let Some(shown) = life.world.notes(&app).await
            && let Some(why) = book.contradicts(&shown)
        {
            return Err(format!("`{app}`: {why}"));
        }
    }
    Ok(())
}

async fn what_the_owner_wrote_by_hand_is_left_alone(life: &Life) -> Result<(), String> {
    let records = life.world.made().records;
    let kept = records.contains(&World::by_hand());
    holds(kept, || {
        format!("{} is not among {records:?}", World::by_hand())
    })
}

async fn no_component_panics(life: &Life) -> Result<(), String> {
    let mut log = life.world.log().into_iter();
    log.find(|line| line.contains("panicked at") || line.contains("wasm trap"))
        .map_or(Ok(()), Err)
}

// Once nothing fails any more.

/// Every host that is on follows the same declaration, that no other is newer than.
async fn every_host_catches_up_by_itself(life: &Life) -> Result<(), String> {
    let behind = || {
        let hosts = life.world.followed().into_keys();
        let hosts = hosts.filter_map(|host| Some((life.world.seen(&host)?, host)));
        let hosts: Vec<(Seen, String)> = hosts.collect();
        let seen = hosts.iter().map(|(seen, _)| seen);
        let newest = seen.max_by_key(|seen| seen.serial())?;
        let behind = hosts
            .iter()
            .find(|(seen, host)| newest.declared(host).is_some() && seen.follows != newest.follows);
        behind.map(|(seen, host)| format!("`{host}` is {seen:?}, behind {newest:?}"))
    };
    let caught_up = async || behind().is_none().then_some(());
    life.until(LONG, caught_up).await;
    behind().map_or(Ok(()), Err)
}

// In the end.

async fn every_host_runs_the_files(life: &Life) -> Result<(), String> {
    let files = life.world.files();
    let wrong = async || {
        let newest = life.world.seen(CLOUD).and_then(|seen| seen.serial());
        files.hosts.iter().find_map(|(host, declared)| {
            let seen = life.world.seen(host);
            let right = seen.as_ref().is_some_and(|seen| {
                seen.serial() == newest
                    && seen.runs == Some(declared.revision)
                    && seen.declared(host) == Some(declared)
            });
            (!right).then(|| format!("`{host}` is to run {declared:?} at {newest:?}: {seen:?}"))
        })
    };
    let right = async || wrong().await.is_none().then_some(());
    match life.until(LONG, right).await {
        Some(()) => Ok(()),
        None => Err(wrong().await.unwrap_or_default()),
    }
}

async fn each_app_answers_at_its_name(life: &Life) -> Result<(), String> {
    for (app, declared) in life.world.files().apps {
        let mut last = Answer::None(String::new());
        let answers = life.until(LONG, async || {
            last = life.world.get(&app, "/").await;
            let begins = format!("release {}\n", declared.revision);
            matches!(&last, Answer::Ok(shown) if shown.starts_with(&begins)).then_some(())
        });
        let answers = answers.await;
        holds(answers.is_some(), || {
            format!(
                "`{app}` does not answer as revision {}: {last:?}",
                declared.revision
            )
        })?;
        life.until(LONG, async || life.note(&app).await.then_some(()))
            .await
            .ok_or_else(|| format!("`{app}` takes no note"))?;
    }
    Ok(())
}

/// Each app has acknowledged a note by now, and shows them all.
async fn every_acknowledged_note_is_there_in_one_order(life: &Life) -> Result<(), String> {
    for app in life.world.files().apps.into_keys() {
        let book = life.book(&app, |book| book.clone());
        let shown = life.world.notes(&app).await;
        let shown = shown.ok_or_else(|| format!("`{app}` does not show its notes"))?;
        holds(!book.acknowledged.is_empty(), || {
            format!("`{app}` has acknowledged no note")
        })?;
        book.contradicts(&shown).map_or(Ok(()), Err)?;
    }
    Ok(())
}

async fn every_note_is_whole(life: &Life) -> Result<(), String> {
    for app in life.world.files().apps.into_keys() {
        let (listed, whole) = (
            life.world.get(&app, "/").await,
            life.world.get(&app, "/files").await,
        );
        let answered = matches!(listed, Answer::Ok(_)) && listed == whole;
        holds(answered, || {
            format!("`{app}` lists {listed:?}, of which are whole {whole:?}")
        })?;
    }
    Ok(())
}

/// `no_component_panics` reads the same log.
async fn what_an_app_writes_is_in_the_log(life: &Life) -> Result<(), String> {
    let log = life.world.log();
    for (app, declared) in life.world.files().apps {
        let kept = life.book(&app, |book| book.acknowledged.last().cloned());
        let (_, note) = kept.ok_or_else(|| format!("`{app}` has acknowledged no note"))?;
        let line = format!("{app}@{}: kept {note}", declared.host);
        holds(log.contains(&line), || {
            format!("`{line}` is not in the log")
        })?;
    }
    Ok(())
}

async fn a_removed_app_is_not_served(life: &Life) -> Result<(), String> {
    let files = life.world.files();
    let known: Vec<String> = life.books.borrow().keys().cloned().collect();
    for app in known.iter().filter(|app| !files.apps.contains_key(*app)) {
        life.world.point(&App::hostname(app));
        let answer = life.world.get(app, "/").await;
        let served = !matches!(answer, Answer::None(_));
        holds(!served, || {
            format!("`{app}` is removed, and answers {answer:?}")
        })?;
    }
    Ok(())
}

/// Returns the records that `files` declare, where the cloud has `address`.
fn records(files: &Files, address: &str) -> Vec<String> {
    let names = files.apps.keys().map(|app| App::hostname(app));
    let names = names.chain(files.backups.then(|| RELAY.to_owned()));
    let ports: BTreeSet<String> = files.ports.keys().map(|(name, _)| name.clone()).collect();
    let addresses = names.chain(ports).map(|name| record("A", &name, address));
    let texts = files.records.iter();
    let texts = texts.map(|(name, text)| record("TXT", name, text));
    addresses.chain(texts).collect()
}

/// Returns `record` without the quotes in which Cloudflare keeps a text.
fn unquoted(record: &str) -> String {
    record.replace("\\\"", "")
}

async fn the_zone_has_what_is_declared_and_no_more(life: &Life) -> Result<(), String> {
    let mut declared = records(&life.world.files(), &life.world.address());
    declared.push(World::by_hand());
    declared.sort();
    let mut found = Vec::new();
    let right = async || {
        let made = life.world.made().records;
        found = made.iter().map(|record| unquoted(record)).collect();
        found.sort();
        (found == declared).then_some(())
    };
    match life.until(LONG, right).await {
        Some(()) => Ok(()),
        None => Err(format!(
            "the zone has {found:?}, and {declared:?} are declared"
        )),
    }
}

async fn each_machine_exists_once(life: &Life) -> Result<(), String> {
    let made = life.world.made();
    let instances = made.machines.iter();
    let instances = instances.filter(|thing| thing.starts_with("instances "));
    let instances: Vec<&String> = instances.collect();
    holds(instances.len() == 1, || {
        format!("one machine is declared in the cloud, and there are {instances:?}")
    })?;
    let hosts = life.world.files().hosts;
    let declared: Vec<String> = hosts.into_keys().filter(|host| host == SPARE).collect();
    holds(made.guests == declared, || {
        format!(
            "the guests {declared:?} are declared, and there are {:?}",
            made.guests
        )
    })
}

async fn a_login_runs_as_its_user_and_ends_with_the_programs_code(
    life: &Life,
) -> Result<(), String> {
    let files = life.world.files();
    for user in [ALICE, BOB] {
        let listed = |host: &str| files.hosts[host].users.contains(user);
        for from in [LAPTOP, VM].into_iter().filter(|from| listed(from)) {
            for to in files.hosts.keys().filter(|to| listed(to)) {
                let who = life.world.command.login(user, from, to, "whoami").await;
                let right = who.code == 0 && who.out == format!("{user}\n");
                holds(right, || {
                    format!("`whoami` of `{user}` from `{from}` on `{to}`: {who:?}")
                })?;
                let seven = life.world.command.login(user, from, to, "exit 7").await;
                let right = seven.code == 7;
                holds(right, || {
                    format!("`exit 7` of `{user}` from `{from}` on `{to}`: {seven:?}")
                })?;
            }
        }
    }
    Ok(())
}

async fn a_secret_is_on_its_readers_and_nowhere_else(life: &Life) -> Result<(), String> {
    let files = life.world.files();
    for (host, declared) in &files.hosts {
        let expected = files.secret.clone();
        let expected = expected.filter(|_| declared.users.contains(BOB));
        let placed = life.world.file(host, &format!("/run/secrets/{PLACED}"));
        holds(placed == expected, || {
            format!("`{host}` has the secret {placed:?}, and is to have {expected:?}")
        })?;
    }
    Ok(())
}

async fn a_second_deploy_makes_nothing(life: &Life) -> Result<(), String> {
    let newest = || life.world.seen(LAPTOP).and_then(|seen| seen.serial());
    let (before, serial) = (life.world.made(), newest());
    let ended = life.deploy(LAPTOP, LONG).await;
    holds(ended.as_ref().is_some_and(|ended| ended.code == 0), || {
        format!("a deploy that changes nothing ends with {ended:?}")
    })?;
    life.pass(Duration::from_secs(5 * 60)).await;
    let (after, again) = (life.world.made(), newest());
    holds(serial == again, || {
        format!("a deploy that changes nothing makes a declaration: {again:?} after {serial:?}")
    })?;
    holds(before == after, || {
        format!("a deploy that changes nothing: {before:?} became {after:?}")
    })
}
