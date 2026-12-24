//! What locket guarantees, a function each, which returns why it does not hold.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::command::Ran;
use crate::files::{App, CLOUD, Files, LAPTOP, OTHER_USER, SPARE, USER, VM};
use crate::life::{HOURLY, LONG, Life};
use crate::mistakes::mistakes;
use crate::nix::{self, PASSWORD, PLACED, SECRET};
use crate::ports;
use crate::steps::KEYLESS;
use crate::world::{self, Answer, Seen, World, record};

/// A guarantee that does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Broken {
    pub(crate) guarantee: &'static str,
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
        the_internet_reaches_the_proxys_machine_alone,
        no_component_panics,
    );
    Ok(())
}

/// Checks what holds once nothing fails any more, before anybody deploys again.
pub(crate) async fn once_mended(life: &Life) -> Result<(), Broken> {
    each!(life: every_host_catches_up_by_itself);
    at_any_moment(life).await
}

/// Deploys the files, once nothing fails any more, and checks that the hosts do what a diff shows.
pub(crate) async fn as_shown(life: &Life) -> Result<(), Broken> {
    each!(life: a_deploy_makes_what_a_diff_shows);
    Ok(())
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
        an_app_has_the_memory_that_it_says_and_no_more,
        each_port_leads_to_its_service_and_no_other_is_open,
        every_host_uses_the_lockets_relay,
        a_host_has_its_own_folder_of_the_storage_alone,
        the_password_of_a_hosts_backups_is_what_the_command_prints,
        a_secret_opens_for_who_needs_it_alone,
        the_zone_has_what_is_declared_and_no_more,
        each_machine_exists_once,
        a_login_runs_as_its_user_and_ends_with_the_programs_code,
        a_secret_is_on_its_readers_and_nowhere_else,
        a_diff_of_what_is_deployed_shows_nothing,
        the_lockets_key_opens_every_host_and_writes_what_it_starts_with,
        a_secret_is_read_by_the_users_of_a_host_there_and_is_in_no_log,
        a_second_deploy_makes_nothing,
        a_mistake_in_the_files_is_said_and_changes_nothing,
    );
    at_any_moment(life).await
}

/// Checks what holds after a deploy that lost nothing, since nobody named what it would lose.
pub(crate) async fn but_a_loss(life: &Life) -> Result<(), Broken> {
    at_any_moment(life).await?;
    each!(life:
        every_host_runs_the_files,
        each_app_answers_at_its_name,
        every_acknowledged_note_is_there_in_one_order,
        a_host_has_its_own_folder_of_the_storage_alone,
        the_password_of_a_hosts_backups_is_what_the_command_prints,
        the_zone_has_what_is_declared_and_no_more,
        each_machine_exists_once,
        a_login_runs_as_its_user_and_ends_with_the_programs_code,
        a_secret_is_on_its_readers_and_nowhere_else,
    );
    Ok(())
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
    let mut known = World::by_hand();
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
        Some(seen.declared(host)?.users.contains(OTHER_USER))
    };
    for to in life.world.followed().into_keys() {
        for from in [LAPTOP, VM] {
            let (Some(there), Some(here)) = (lists(&to), lists(from)) else {
                continue;
            };
            if there && here {
                continue;
            }
            let login = life.world.command.login(OTHER_USER, from, &to, "whoami");
            let login = tokio::time::timeout(Duration::from_secs(5), login).await;
            holds(!login.as_ref().is_ok_and(|login| login.code == 0), || {
                format!(
                    "`{OTHER_USER}` is not listed on `{from}` and `{to}`, and got in: {login:?}"
                )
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
    let kept = (World::by_hand().iter()).all(|record| records.contains(record));
    holds(kept && life.world.has_made(), || {
        let guests = life.world.hypervisor().guests();
        format!("their records are not among {records:?}, or their guest among {guests:?}")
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

async fn diffs(life: &Life, from: &str) -> Result<Ran, String> {
    changes_nothing(life, life.world.command.diff(from)).await
}

/// Returns how `command` ends, which is to change nothing.
async fn changes_nothing(life: &Life, command: impl Future<Output = Ran>) -> Result<Ran, String> {
    let all = async || {
        let mut events = life.world.events().await;
        events.retain(|(_, event)| !event.contains("says it runs"));
        (life.world.made(), events)
    };
    let before = all().await;
    let ran = command.await;
    let after = all().await;
    holds(before == after, || {
        format!("{before:?} became {after:?}: {ran:?}")
    })?;
    Ok(ran)
}

/// Returns what a diff that printed `out` shows that the controllers do.
pub(crate) fn shown(out: &str) -> BTreeSet<String> {
    let lines = out.lines().filter_map(|line| line.split_once(' '));
    let changes = lines.filter(|(mark, _)| ["+", "~", "-"].contains(mark));
    // How the declaration differs is not what a controller does.
    let own = ["host ", "component ", "builder: ", "proxy: "];
    let made = changes.filter(|(_, said)| !own.iter().any(|own| said.starts_with(own)));
    // Of an account that differs, the declaration's line names no thing.
    let made = made.filter(|(_, said)| said.contains(": "));
    made.map(|(_, said)| said.to_owned()).collect()
}

/// Returns what the log says that the controllers made since the newest deploy, of which a diff had
/// `shown` some. The log says once that a change begins, so one of those that began before is made
/// if it is over since.
pub(crate) async fn made(life: &Life, shown: &BTreeSet<String>) -> BTreeSet<String> {
    const BEGINS: [&str; 5] = [
        "Building ",
        "Switching ",
        "Creating ",
        "Changing ",
        "Deleting ",
    ];
    const ENDS: [&str; 5] = ["Built ", "Switched ", "Created ", "Changed ", "Deleted "];
    fn says(line: &str, verbs: [&str; 5]) -> Option<String> {
        let mut verbs = verbs.iter();
        let (_, said) = verbs.find_map(|verb| line.split_once(verb))?;
        // The event that it results from is not what it is.
        Some(said.split(" (after ").next().unwrap_or(said).to_owned())
    }
    let log = life.world.command.log(LAPTOP).await.out;
    let lines: Vec<&str> = log.lines().collect();
    let newest = lines.iter().rposition(|line| line.contains(" Deploying "));
    let (before, since) = lines.split_at(newest.unwrap_or(0));
    let mut made: BTreeSet<String> = since.iter().filter_map(|line| says(line, BEGINS)).collect();
    for ended in since.iter().filter_map(|line| says(line, ENDS)) {
        let is = |begun: &String| *begun == ended || begun.starts_with(&format!("{ended}, "));
        let mut begun = before.iter().rev().filter_map(|line| says(line, BEGINS));
        made.extend(begun.find(is).filter(|begun| shown.contains(begun)));
    }
    made
}

/// A deploy from a host without the locket's key makes everything but a new host. The controllers make
/// what a diff shows, and nothing else but what follows from it:
///
/// - What a new host makes of itself, which nobody is there to say.
/// - What a host makes once it has restarted, which is shown: it keeps the boot, and writes its files again.
/// - A file whose secret is sealed again, which shows as a change of the declaration.
/// - A system that a host still waited for, by the declaration before.
/// - The end of a switch alone, of a host that restarts for it while the database's host does.
/// - Each step of a switch that is shown: a host that boots another system than it runs first boots that one
///   again.
async fn a_deploy_makes_what_a_diff_shows(life: &Life) -> Result<(), String> {
    // The controllers end what they were at.
    life.pass(LONG).await;
    let follows = || life.world.seen(LAPTOP).and_then(|seen| seen.follows);
    let before = follows();
    let hosts = life.world.files().hosts;
    let new = |(_, files): &(u64, Files)| hosts.keys().any(|host| !files.hosts.contains_key(host));
    let from = match before.as_ref().is_some_and(new) {
        true => {
            let refused = life.deploy(VM, LONG).await;
            let shows = diffs(life, VM).await?;
            let says = refused
                .as_ref()
                .is_some_and(|it| it.code == 1 && it.err.contains(KEYLESS) && it.out == shows.out);
            holds(says, || format!("`{VM}` deploys a new host: {refused:?}"))?;
            LAPTOP
        }
        false => VM,
    };
    let diff = diffs(life, from).await?;
    holds(diff.code == 0, || format!("the diff: {diff:?}"))?;
    let boots = || {
        hosts
            .keys()
            .filter_map(|host| Some((host, life.world.seen(host)?.boots)))
    };
    let booted: BTreeMap<_, _> = boots().collect();
    let ended = life.deploy(from, LONG).await;
    let right = |ended: &Ran| ended.code == 0 && ended.out.starts_with(&diff.out);
    holds(ended.as_ref().is_some_and(right), || {
        format!("the deploy ends with {ended:?} after {diff:?}")
    })?;
    let (Some((serial, before)), Some((next, files))) = (before, follows()) else {
        return Err("the laptop has no declaration".to_owned());
    };
    let again = boots().filter(|(host, boots)| booted.get(host).is_some_and(|it| it != boots));
    let restarted: BTreeSet<_> = again.map(|(host, _)| host).collect();
    for host in hosts.keys() {
        let said = |how: &str| diff.out.contains(&format!("warning: {host} {how}: "));
        let right = said("restarts") == restarted.contains(host) || said("may restart");
        holds(right, || {
            format!("of `{host}`: {restarted:?} restarted, after {diff:?}")
        })?;
    }
    let shown = shown(&diff.out);
    let mut made = match serial == next {
        true => BTreeSet::new(),
        false => made(life, &shown).await,
    };
    let sealed = diff.out.contains(&format!("~secret {PLACED}"));
    let follows = |made: &String| {
        let its_own = files.hosts.keys().any(|host| {
            let begins = |of: &str| made.starts_with(&format!("nixos {host}: {of}"));
            let booted = ["boot, ", "system, tries ", "file "]
                .into_iter()
                .any(begins);
            let switches = |files: &Files| {
                files.hosts.get(host).is_some_and(|declared| {
                    let (path, _) = nix::system(host, declared.revision);
                    let to = made.rsplit(" -> ").next().unwrap_or_default();
                    begins("system, ") && path.to_string().starts_with(to.trim_end_matches('…'))
                })
            };
            let system = format!("nixos {host}: system, ");
            let shows = shown.iter().any(|shown| shown.starts_with(&system));
            begins("") && !before.hosts.contains_key(host)
                || booted && restarted.contains(host)
                || switches(&before)
                || shows && switches(&files)
        });
        its_own || sealed && made.contains(&format!(": file {PLACED}, "))
    };
    if restarted.iter().any(|host| *host == CLOUD) {
        let ends = |begun: &&String| {
            let system = begun.split_once("system, ");
            let tried = system.map(|(subject, _)| format!("{subject}system, tries "));
            tried.is_some_and(|tried| made.iter().any(|made| made.starts_with(&tried)))
        };
        let ended: Vec<String> = shown.iter().filter(ends).cloned().collect();
        made.extend(ended);
    }
    made.retain(|made| shown.contains(made) || !follows(made));
    holds(shown == made, || {
        format!("it shows {shown:#?}, and makes {made:#?}: {diff:?}")
    })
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
        let line = format!("{app}@{}: kept {note}", declared.hosts[0]);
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

/// `notes` has 64 MiB, and asks for that much again.
async fn an_app_has_the_memory_that_it_says_and_no_more(life: &Life) -> Result<(), String> {
    let grown = life.world.get("notes", "/grown").await;
    holds(grown == Answer::Ok("false".to_owned()), || {
        format!("`notes` has twice its memory: {grown:?}")
    })
}

async fn each_port_leads_to_its_service_and_no_other_is_open(life: &Life) -> Result<(), String> {
    ports::lead(life).await
}

/// A host that was made before the relay had its name uses it as any other does.
async fn every_host_uses_the_lockets_relay(life: &Life) -> Result<(), String> {
    let files = life.world.files();
    let wanted = Some(format!("https://{}/", files.relay));
    let hosts = files.hosts.keys();
    let mut relays = hosts.map(|host| (host, life.world.relay(host)));
    let other = relays.find(|(_, relay)| *relay != wanted);
    holds(other.is_none(), || format!("not {wanted:?}: {other:?}"))
}

/// Each host has the folder of its backups, and no other of the locket's bucket.
/// It also has the folder of its name in a bucket that the locket let go.
async fn a_host_has_its_own_folder_of_the_storage_alone(life: &Life) -> Result<(), String> {
    let files = life.world.files();
    for host in files.hosts.keys() {
        let (own, named) = (files.folders_of(host), format!("/backup/{host}/"));
        let has = async || {
            let found = life.world.folders_of(host);
            let has = own.iter().all(|own| found.contains(own));
            (has && found.iter().all(|found| found.ends_with(&named))).then_some(())
        };
        let has = life.until(LONG, has).await;
        has.ok_or_else(|| {
            let found = life.world.folders_of(host);
            format!("`{host}` is to have {own:?}, and has {found:?}")
        })?;
    }
    Ok(())
}

async fn the_password_of_a_hosts_backups_is_what_the_command_prints(
    life: &Life,
) -> Result<(), String> {
    let prints = life.world.command.password(CLOUD).await.out;
    let has = life.world.file(CLOUD, &format!("/run/secrets/{PASSWORD}"));
    holds(has.as_deref() == Some(prints.trim_end()), || {
        format!("the file has {has:?}, and the command prints {prints:?}")
    })
}

/// A provider's token is its controller's, a machine's credential is its maker's, a certificate's key is
/// the proxy's and that of the host which serves the name, and a user's secret is each of their hosts'.
async fn a_secret_opens_for_who_needs_it_alone(life: &Life) -> Result<(), String> {
    let files = life.world.files();
    let mut needed = vec![
        ("cloudflare", "token".to_owned(), VM),
        ("google-cloud", "token".to_owned(), VM),
        ("proxy", "account-key".to_owned(), CLOUD),
    ];
    for provider in files.accounts.keys() {
        needed.push((provider, "token".to_owned(), VM));
    }
    for (host, configured) in &files.hosts {
        let places = match host.as_str() {
            LAPTOP => "nix-darwin",
            _ => "nixos",
        };
        needed.push((places, PASSWORD.to_owned(), host));
        if nix::in_the_cloud(&files, host) {
            needed.push(("google-cloud", format!("credential {host}"), VM));
        } else if host == SPARE {
            needed.push(("hypervisor", format!("credential {host}"), LAPTOP));
        }
        if files.secret.is_some() && configured.users.contains(OTHER_USER) {
            needed.push((places, PLACED.to_owned(), host));
        }
    }
    let apps = files.apps.keys().map(|app| (App::hostname(app), CLOUD));
    let ports = files.ports.iter();
    let ports =
        ports.flat_map(|((name, _), port)| [CLOUD, &port.host].map(|on| (name.clone(), on)));
    for (name, host) in apps.chain(ports).chain([(files.relay.clone(), CLOUD)]) {
        needed.push(("proxy", format!("key:{name}"), host));
    }
    let needed: BTreeSet<(String, String, String)> = (needed.into_iter())
        .map(|(component, item, host)| (component.to_owned(), item, host.to_owned()))
        .collect();
    let opens = life.world.components().into_iter();
    let opens = opens.flat_map(|(component, items)| {
        let of = move |(item, host)| (component.clone(), item, host);
        items.into_iter().map(of)
    });
    let opens: BTreeSet<(String, String, String)> = opens.collect();
    holds(opens == needed, || {
        let (more, fewer) = (opens.difference(&needed), needed.difference(&opens));
        let (more, fewer): (Vec<_>, Vec<_>) = (more.collect(), fewer.collect());
        format!("{more:?} open, and nobody needs them; {fewer:?} are needed, and do not")
    })
}

fn records(files: &Files, address: &str) -> Vec<String> {
    let names = files.apps.keys().map(|app| App::hostname(app));
    let names = names.chain([files.relay.clone()]);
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
    declared.extend(World::by_hand());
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
    let (made, files) = (life.world.made(), life.world.files());
    let hosts = files
        .hosts
        .keys()
        .filter(|host| ![LAPTOP, VM].contains(&host.as_str()));
    let (abroad, guests): (Vec<String>, Vec<String>) =
        (hosts.cloned()).partition(|host| nix::in_the_cloud(&files, host));
    let found = (made.instances(), made.guests);
    holds(found == (abroad.clone(), guests.clone()), || {
        format!("the machines {abroad:?} and the guests {guests:?} are declared: {found:?}")
    })
}

async fn the_internet_reaches_the_proxys_machine_alone(life: &Life) -> Result<(), String> {
    let machines = life.world.made().machines.into_iter();
    let rules = machines.filter(|resource| resource.starts_with("firewalls "));
    let others: Vec<String> = rules.filter(|rule| !rule.ends_with(CLOUD)).collect();
    holds(others.is_empty(), || {
        format!("the cloud's networks have the rules {others:?}")
    })
}

async fn a_login_runs_as_its_user_and_ends_with_the_programs_code(
    life: &Life,
) -> Result<(), String> {
    let files = life.world.files();
    for user in [USER, OTHER_USER] {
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
        let expected = expected.filter(|_| declared.users.contains(OTHER_USER));
        let placed = life.world.file(host, &format!("/run/secrets/{PLACED}"));
        holds(placed == expected, || {
            format!("`{host}` has the secret {placed:?}, and is to have {expected:?}")
        })?;
    }
    Ok(())
}

/// A diff names a new host until its first backup, which is made within the hour.
async fn a_diff_of_what_is_deployed_shows_nothing(life: &Life) -> Result<(), String> {
    let serial = life.world.seen(LAPTOP).and_then(|seen| seen.serial());
    let nothing = format!("note: nothing changes since deploy {}", serial.unwrap_or(0));
    let unsaved = |line: &&str| line.starts_with("note: no backup of ");
    let mut diff = diffs(life, LAPTOP).await?;
    if diff.out.lines().any(|line| unsaved(&line)) {
        let others = diff.out.lines().filter(|line| !unsaved(line));
        holds(others.eq([nothing.as_str()]), || format!("{diff:?}"))?;
        life.pass(HOURLY).await;
        diff = diffs(life, LAPTOP).await?;
    }
    holds(diff.out.lines().eq([nothing.as_str()]), || {
        format!("{diff:?}")
    })
}

async fn the_lockets_key_opens_every_host_and_writes_what_it_starts_with(
    life: &Life,
) -> Result<(), String> {
    for host in life.world.files().hosts.keys() {
        let root = life.world.command.recover(LAPTOP, host, "whoami").await;
        holds(root.code == 0 && root.out == "root\n", || {
            format!("`{host}` for the locket's key: {root:?}")
        })?;
    }
    let (_, written) = life.world.first_files(VM).await;
    holds(!written.err.contains("differ"), || format!("{written:?}"))
}

/// The file opens at another path too.
async fn a_secret_is_read_by_the_users_of_a_host_there_and_is_in_no_log(
    life: &Life,
) -> Result<(), String> {
    let files = life.world.files();
    let (Some(secret), command) = (files.secret, &life.world.command) else {
        return Ok(());
    };
    const COPY: &str = "users/other-user/home/copy.secret";
    let [from, to] = [SECRET, COPY].map(|path| command.files.join(path));
    std::fs::copy(from, &to).expect("a copy");
    let copy = command.read(USER, LAPTOP, COPY).await;
    std::fs::remove_file(to).expect("the copy is there");
    holds((copy.code, &copy.out) == (0, &secret), || {
        format!("a copy of the secret does not open: {copy:?}")
    })?;
    for (from, declared) in &files.hosts {
        for user in [USER, OTHER_USER] {
            let listed = declared.users.contains(user);
            let read = command.read(user, from, SECRET).await;
            let expected = if listed { (0, &*secret) } else { (1, "") };
            holds((read.code, &*read.out) == expected, || {
                format!("`{user}` reads the secret `{secret}` on `{from}`: {read:?}")
            })?;
            for to in files.hosts.keys() {
                let opened = command.open(user, from, to, SECRET).await;
                let right = match &opened {
                    Ok(value) => listed && from == to && *value == secret.as_bytes(),
                    Err(error) => {
                        !(listed && from == to) && matches!(error, schema::Error::Reject(_))
                    }
                };
                holds(right, || {
                    format!("`{user}` of `{from}` asks `{to}` for the secret: {opened:?}")
                })?;
            }
        }
    }
    holds(!life.world.records(&secret).await, || {
        format!("the secret `{secret}` is in the locket's storage or in a component's log")
    })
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

async fn a_mistake_in_the_files_is_said_and_changes_nothing(life: &Life) -> Result<(), String> {
    for mistake in mistakes() {
        life.world.mistake(Some(mistake)).await;
        let ran = match mistake.keyless {
            true => changes_nothing(life, life.world.command.deploy(VM)).await,
            false => diffs(life, LAPTOP).await,
        };
        life.world.mistake(None).await;
        let ran = ran?;
        let refused = ran.code != 0;
        let says = (ran.out.clone() + &ran.err).contains(mistake.says);
        holds(
            says && refused != mistake.says.starts_with("warning: "),
            || format!("of a mistake it is to say `{}`: {ran:?}", mistake.says),
        )?;
    }
    Ok(())
}
