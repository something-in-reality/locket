//! `locket diff`: compares the files with the declaration that this machine runs, and asks each
//! controller what it would do (`locket:controller/look`). What does not run yet, as on a new host,
//! cannot be asked.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use backon::BackoffBuilder as _;
use futures::future::join_all;
use futures::stream::{self, Stream, StreamExt as _};
use identity::{Root, Seed};
use kernel::{Message, WAITS};
use manifest::Versions;
use schema::backup::Backup;
use schema::controller::{self, Look, Plan as Planned};
use schema::database::Start;
use schema::declaration::{Declaration, Envelope};
use schema::kernel::Status;
use schema::nix::{NIXOS, SYSTEM};
use schema::resource::{At, Change, Key, Resource, Stage};
use schema::setting::TOKEN;
use schema::{Error, Event as _, Name};
use tokio::time::{sleep, timeout};

use crate::change::{Evaluated, changes, unknown};
use crate::files::{Stale, Within};
use crate::line::{Line, Mark, time};
use crate::locketd::Locketd;
use crate::loss::{Loss, Losses};
use crate::story::{Events, Goal, Story, described, failing, subject, untold};
use crate::{Exit, Machine, Refusal, key};

/// How long the controllers and the database are waited for.
const PATIENCE: Duration = Duration::from_secs(20);

/// The longest wait between two asks of a controller while the database is silent.
const ASKS: Duration = Duration::from_secs(120);

/// The age of a backup from which a diff tells of it. A host makes one each hour in which it is on, and a
/// laptop is not at night.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) async fn diff(machine: &Machine, within: Within<'_>) -> Result<Exit> {
    let plan = Plan::read(machine, within).await?;
    write!(machine.terminal.out(), "{plan}")?;
    Ok(if plan.refused {
        Exit::Failed
    } else {
        Exit::Converged
    })
}

/// What a deploy of the files does, as `diff` and `deploy` print it.
#[derive(Debug)]
pub(crate) struct Plan {
    pub(crate) before: Envelope,
    pub(crate) next: Next,
    pub(crate) versions: Versions,
    /// The files that the deploy writes.
    pub(crate) stale: Stale,
    refused: bool,
    lines: Vec<Line>,
    pub(crate) losses: Losses,
}

#[derive(Debug)]
pub(crate) enum Next {
    /// The files make this declaration, which the hosts have already.
    Nothing(Declaration),
    Deploys(Declaration),
    /// This, which takes the locket's key.
    Keyless(String),
}

impl Plan {
    pub(crate) async fn read(machine: &Machine, within: Within<'_>) -> Result<Plan> {
        let mut evaluated = Evaluated::read(machine, within).await?;
        let locketd = machine.locketd();
        let mut declared = locketd.declared(None).await.map_err(Refusal::Locketd)?;
        let newest = declared.pop().ok_or(Refusal::Undeclared)?;
        let running = newest.read().ok();
        let before = newest.envelope.clone();
        let locket = &evaluated.files.locket.name;
        let versions = evaluated.versions();
        if let Some(own) = running.as_ref().map(|running| &running.locket)
            && own != locket
        {
            return Err(Refusal::Elsewhere(own.clone(), locket.clone()).into());
        }
        let (mut root, running) = (key::held(machine)?, running.as_ref());
        let mut made = evaluated.declare(root.as_ref(), running);
        let mut keyless = None;
        if let Err(manifest::Error::Keyless(what)) = made {
            (root, keyless) = (Some(stand()), Some(what));
            made = evaluated.declare(root.as_ref(), running);
        }
        // Every host is new to a command that cannot read the declaration before.
        let keyless = keyless.map(|what| match running {
            Some(_) => what,
            None => format!(
                "another release of locket made deploy {}, so this one makes the hosts' keys again",
                before.serial
            ),
        });
        let (declaration, unread) = made.map_err(Refusal::Manifest)?;
        let sealed = evaluated.seal(machine, root.as_ref(), running, declaration);
        let (mut declaration, stale) = sealed.await?;
        declaration.serial = before.serial + 1;
        let warnings = unread.iter().map(|file| {
            Line::warning(format!(
                "no host reads the sealed file `{file}`: none lists its module, or git does not track it"
            ))
        });
        let warned = evaluated
            .warnings()
            .map(|(host, warning)| Line::warning(format!("{host}: {warning}")));
        let mut notes: Vec<Line> = warnings.chain(warned).collect();
        let next = |declaration| keyless.map_or(Next::Deploys(declaration), Next::Keyless);
        let here = machine.host_file()?.map(|file| file.host);
        let Some(running) = running else {
            let nothing = BTreeMap::new();
            let unsaid = unsaid(&before, &declaration, &nothing);
            let (mut lines, losses) = shown(&nothing, unsaid, here.as_ref());
            lines.extend(stale.lines());
            let text = format!(
                "another release of locket made deploy {}, and this one cannot read it: what a deploy \
                 changes is not shown",
                before.serial
            );
            lines.extend(notes);
            lines.push(Line::warning(text));
            return Ok(Plan {
                before,
                next: next(declaration),
                versions,
                stale,
                refused: false,
                lines,
                losses,
            });
        };
        let unknown = unknown(&newest.body, running).into_iter();
        notes.extend(unknown.map(|field| {
            Line::warning(format!(
                "deploy {} has `{field}`, which this release does not know, and a deploy leaves out",
                running.serial
            ))
        }));
        // Both at once, since a controller may need the database to answer.
        let (asked, waits) = controllers(running, &declaration)
            .into_iter()
            .partition(|own| answers(running, &declaration, own));
        let looks = looked(&locketd, asked, &declaration);
        let (looked, story) = futures::join!(looks, told(&locketd, running.database.as_ref()));

        let story = story.unwrap_or_else(|silent| {
            notes.push(silent);
            Story::default()
        });
        notes.extend(unsaved(running, &story, machine.now));
        let unsaid = unsaid(&before, &declaration, &looked);
        let (unknown, makes): (BTreeMap<_, _>, BTreeMap<_, _>) =
            looked.into_iter().partition(|(key, stage)| {
                key.resource.is_none() && matches!(stage, Stage::Failing { .. })
            });
        notes.extend(unknown.iter().filter_map(planned));
        let waits: Vec<String> = waits.iter().map(subject).collect();
        if !waits.is_empty() {
            let text = format!(
                "what these would do is not shown, as each is new or of another version, and says so once it runs: {}",
                waits.join(", ")
            );
            notes.push(Line::warning(text));
        }
        if !unknown.is_empty() || !waits.is_empty() {
            let text = "what a controller that cannot say would lose is not shown, and a deploy refuses that \
                        until it is named; its other changes are made without having been shown";
            notes.push(Line::warning(text));
        }
        notes.extend(makes.iter().filter_map(tried));
        let mut lines = changes(running, &declaration, &evaluated.inputs());
        lines.extend(stale.lines());
        let again = match lines.is_empty() {
            true => again(running, &makes, &story),
            false => None,
        };
        let moves = !lines.is_empty() || again.is_some();
        let mut losses = Losses::default();
        if moves {
            let made;
            (made, losses) = shown(&makes, unsaid, here.as_ref());
            lines.extend(replaced(&story, &versions));
            lines.extend(made);
            lines.extend(leaves(running, &declaration));
            notes.extend(again.map(Line::note));
        } else {
            let text = format!("nothing changes since deploy {}", running.serial);
            notes.push(Line::note(text));
            if !story.statuses.is_empty() {
                notes.extend(story.lags(Goal {
                    envelope: &before,
                    declaration: running,
                    versions: &versions,
                }));
            }
        }
        lines.extend(notes);
        losses.unknown = unknown.keys().map(subject).chain(waits).collect();
        Ok(Plan {
            before,
            next: match moves {
                true => next(declaration),
                false => Next::Nothing(running.clone()),
            },
            versions,
            stale,
            refused: moves && makes.values().any(refuses),
            lines,
            losses,
        })
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.lines
            .iter()
            .try_for_each(|line| writeln!(f, "{line}"))?;
        self.losses.fmt(f)
    }
}

/// Returns a line for each component of which a host gets another version, as the hosts say what they run.
fn replaced(story: &Story, versions: &Versions) -> Vec<Line> {
    let hosts = versions.iter().filter_map(|(host, versions)| {
        let runs = &story.statuses.get(host)?.components;
        let replaced = versions.iter().filter(move |(name, version)| {
            let runs = runs.get(*name).and_then(|it| it.version.as_ref());
            runs.is_some_and(|runs| runs != *version)
        });
        Some(replaced.map(move |(name, _)| (name, host)))
    });
    let mut replaced = BTreeMap::<&Name, Vec<&str>>::new();
    for (name, host) in hosts.flatten() {
        replaced.entry(name).or_default().push(host.as_str());
    }
    let lines = replaced.into_iter().map(|(name, hosts)| {
        let text = format!("component {name}: another version on {}", hosts.join(", "));
        Line::change(Mark::Change, text)
    });
    lines.collect()
}

/// Returns the key of zeros, with which a change that takes the locket's key is shown without it.
fn stand() -> Seed<Root> {
    let words = [["abandon"; 23].join(" "), "art".to_owned()].join(" ");
    Seed::from_words(&words).expect("the words of a key of zeros")
}

/// Returns the own key of each controller that `to` has on the hosts of `running`.
fn controllers(running: &Declaration, to: &Declaration) -> Vec<Key> {
    let controllers = running.hosts.keys().flat_map(|host| {
        to.controllers(host).map(move |controller| Key {
            host: host.clone(),
            controller: controller.clone(),
            resource: None,
        })
    });
    controllers.collect()
}

/// Asks the controller `own` what it would do with `to`. Its own key is among the resources where it cannot say all, or a
/// place refuses to be read.
async fn ask(
    locketd: &Locketd,
    own: &Key,
    to: &Declaration,
) -> Result<BTreeMap<Key, Stage>, Error> {
    let part = to.part(&own.controller, &own.host);
    let part = controller::written(&part);
    let look = Message::from(Look { part });
    let asked = locketd.ask(Some(&own.controller), Some(&own.host), look);
    let Planned { resources, lacks } = controller::read(&asked.await?.value)?;
    let lacks = lacks.map(|lacks| match lacks {
        Error::Retry(why) => Stage::Failing {
            change: Change::default(),
            why,
        },
        Error::Reject(why) => Stage::Refused {
            change: Change::default(),
            why,
        },
    });
    let resources = resources.into_iter().filter_map(|resource| {
        let at = Some(resource.key.resource?);
        let key = Key {
            resource: at,
            ..own.clone()
        };
        Some((key, resource.stage))
    });
    let lacks = lacks.map(|stage| (own.clone(), stage));
    Ok(resources.chain(lacks).collect())
}

/// Returns whether the controller `own` runs, and is of the version that its part of `to` is written for.
fn answers(running: &Declaration, to: &Declaration, own: &Key) -> bool {
    let [runs, next] = [running, to].map(|it| it.part(&own.controller, &own.host));
    let mut controllers = running.controllers(&own.host);
    controllers.any(|controller| *controller == own.controller)
        && (runs.any || runs.version.is_some_and(|version| next.is_for(&version)))
}

/// Asks each of the controllers `asked` what it would do with `to`. One that does not answer is [`Stage::Failing`].
async fn looked(locketd: &Locketd, asked: Vec<Key>, to: &Declaration) -> BTreeMap<Key, Stage> {
    let looks = asked.into_iter().map(async |own| {
        let why = match timeout(PATIENCE, ask(locketd, &own, to)).await {
            Ok(Ok(stages)) => return stages,
            Ok(Err(error)) => error.to_string(),
            Err(_) => "no answer".to_owned(),
        };
        [(
            own,
            Stage::Failing {
                change: Change::default(),
                why,
            },
        )]
        .into()
    });
    join_all(looks).await.into_iter().flatten().collect()
}

/// Asks each controller of `declaration`, which runs, again and again. Yields at each answer the
/// controller's own key, and a line for each resource that it refuses or fails to make.
pub(crate) fn failures<'a>(
    locketd: &'a Locketd,
    declaration: &'a Declaration,
) -> impl Stream<Item = (Key, Vec<Line>)> + 'a {
    let fails = |(key, stage): (&Key, &Stage)| match stage {
        Stage::Refused { .. } => planned((key, stage)),
        Stage::Failing { why, .. } => Some(failing(key, why)),
        _ => None,
    };
    let waits = WAITS.with_max_delay(ASKS);
    let controllers = controllers(declaration, declaration).into_iter();
    let asks = controllers.map(move |own| {
        let answers = stream::unfold((own, waits.build()), move |(own, mut waits)| async move {
            loop {
                sleep(waits.next()?).await;
                if let Ok(resources) = ask(locketd, &own, declaration).await {
                    let lines = resources.iter().filter_map(fails);
                    return Some(((own.clone(), lines.collect()), (own, waits)));
                }
            }
        });
        answers.boxed()
    });
    stream::select_all(asks)
}

/// Returns why each NixOS host that gets another system may restart for it, by the key of its
/// system, where that is not among what the controllers said as they `looked`.
fn unsaid(
    before: &Envelope,
    to: &Declaration,
    looked: &BTreeMap<Key, Stage>,
) -> BTreeMap<Key, String> {
    let hosts = to.hosts.iter().filter(|&(name, host)| {
        let gets = host.boots.as_ref().and(host.system.as_ref());
        let had = before.systems.get(name).zip(gets);
        had.is_some_and(|(had, gets)| had.path != gets.path)
    });
    let unsaid = hosts.filter_map(|(name, _)| {
        let own = Key {
            host: name.clone(),
            controller: NIXOS,
            resource: None,
        };
        let system = At {
            place: name.to_string(),
            name: SYSTEM.to_owned(),
        };
        let system = Key {
            resource: Some(system),
            ..own.clone()
        };
        let why = match looked.get(&own) {
            Some(Stage::Failing { why, .. } | Stage::Refused { why, .. }) => why.clone(),
            _ => "another release of locket runs there".to_owned(),
        };
        (!looked.contains_key(&system)).then_some((system, why))
    });
    unsaid.collect()
}

/// Returns the lines of what the controllers make, and what that loses. A host restarts where a
/// change says so, and may where it is `unsaid`: `here`, the host that the person works on, then
/// loses what is open on it.
fn shown(
    makes: &BTreeMap<Key, Stage>,
    unsaid: BTreeMap<Key, String>,
    here: Option<&Name>,
) -> (Vec<Line>, Losses) {
    let open = |host: &str| {
        let open = here.filter(|here| here.as_str() == host);
        open.map(|host| format!("what is open on {host}"))
    };
    let made = makes.iter().map(|(key, stage)| {
        let change = stage.change();
        let loses = change.and_then(|change| change.loses.clone());
        let restarts = change.filter(|_| !refuses(stage));
        let restarts = restarts.and_then(|change| change.restarts.as_ref());
        let line = match change.filter(|_| loses.is_some()) {
            Some(change) => Some(changed(key, change)),
            None => planned((key, stage)),
        };
        let host = restarted(key);
        let warning = restarts.map(|why| format!("{host} restarts: {why}"));
        let lines: Vec<Line> = line.into_iter().chain(warning.map(Line::warning)).collect();
        let loses = loses.or_else(|| restarts.and_then(|_| open(host)));
        (key.clone(), lines, loses)
    });
    let unsaid = unsaid.into_iter().map(|(key, why)| {
        let warning = Line::warning(format!("{} may restart: {why}", key.host));
        let loses = open(key.host.as_str());
        (key, vec![warning], loses)
    });
    let (mut shown, mut losses) = (Vec::new(), BTreeMap::new());
    for (key, lines, loses) in made.chain(unsaid) {
        match loses {
            Some(what) => drop(losses.insert(key, Loss { lines, what })),
            None => shown.extend(lines),
        }
    }
    (shown, Losses::new(losses))
}

/// Returns the host that restarts for a change of the resource `key`: the one whose machine it is, or
/// else its controller's own.
fn restarted(key: &Key) -> &str {
    let resource = key.resource.as_ref();
    let machine = resource.and_then(|resource| resource.name.strip_prefix("machine "));
    machine.unwrap_or(key.host.as_str())
}

/// Returns what the database holds of the hosts and their controllers, or a line that says why it
/// does not answer.
async fn told(locketd: &Locketd, database: Option<&Name>) -> Result<Story, Line> {
    let database = database.map_or("no host", Name::as_str);
    let text = format!(
        "this lacks what was refused before, which hosts lag and which have no new backup, as the database on \
         {database} does not answer"
    );
    let topics = [Status::TOPIC, Resource::TOPIC, Backup::TOPIC];
    let mut events = Events::new(locketd, &topics, Start::Newest);
    let held = match timeout(PATIENCE, events.held()).await {
        Ok(Ok(held)) => held,
        Ok(Err(error)) => return Err(Line::warning(format!("{text}: {error:#}"))),
        Err(_) => return Err(Line::warning(locketd.unanswered(text))),
    };
    let mut story = Story::default();
    for event in &held {
        story.tell(event);
    }
    Ok(story)
}

/// Returns why the same files are worth deploying again: something was refused or failed, as the log or a
/// controller says, or a controller now finds otherwise what it had settled.
fn again(running: &Declaration, makes: &BTreeMap<Key, Stage>, story: &Story) -> Option<String> {
    let serial = running.serial;
    let logged = story.resources.values().filter(|it| it.serial == serial);
    let logged = logged.map(|it| (&it.key, &it.stage));
    let failed = logged.chain(makes).find_map(|(key, stage)| match stage {
        Stage::Refused { .. } => Some(format!("`{key}` was refused")),
        Stage::Failing { .. } => Some(format!("`{key}` failed before")),
        Stage::Making { .. } | Stage::Settled | Stage::Unknown => None,
    });
    let changed = makes.iter().filter(|(_, stage)| stage.change().is_some());
    let mut controllers = changed.map(|(key, _)| Key {
        resource: None,
        ..key.clone()
    });
    let drifted = controllers.find(|controller| {
        let own = story.resources.get(controller);
        own.is_some_and(|own| own.serial == serial && own.stage == Stage::Settled)
    });
    let drifted = drifted.map(|controller| format!("`{controller}` finds otherwise now"));
    let why = failed.or(drifted)?;
    Some(format!("the files are those of deploy {serial}, but {why}"))
}

/// Returns a note for each host whose newest backup was made over [`DAY`] before `now`, or that has none.
fn unsaved(running: &Declaration, story: &Story, now: SystemTime) -> Vec<Line> {
    if story.statuses.is_empty() {
        return Vec::new();
    }
    let hosts = running.hosts.keys().filter(|host| running.backs_up(host));
    let notes = hosts.filter_map(|host| {
        let Some(made) = story.backups.get(host).copied() else {
            return Some(format!("no backup of {host} is known"));
        };
        let age = now.duration_since(UNIX_EPOCH + Duration::from_millis(made));
        let old = age.is_ok_and(|age| age > DAY);
        old.then(|| format!("the newest backup of {host} is of {}", time(made)))
    });
    notes.map(Line::note).collect()
}

fn refuses(stage: &Stage) -> bool {
    matches!(stage, Stage::Refused { .. })
}

/// Returns why the change of the resource `key` did not succeed when it was tried before.
fn tried((key, stage): (&Key, &Stage)) -> Option<Line> {
    let Stage::Failing { change, why } = stage else {
        return None;
    };
    let text = format!("{} failed before: {why}", described(key, change));
    Some(Line::warning(text))
}

fn planned((key, stage): (&Key, &Stage)) -> Option<Line> {
    let subject = subject(key);
    match stage {
        Stage::Settled => None,
        Stage::Failing { change, .. } if key.resource.is_some() => Some(changed(key, change)),
        Stage::Failing { why, .. } => Some(Line::warning(format!(
            "{subject} cannot say yet all that it would do: {why}"
        ))),
        Stage::Refused { change, why } => {
            let subject = match key.resource {
                Some(_) => described(key, change),
                None => subject,
            };
            Some(Line::error(format!("{subject}: {why}")))
        }
        Stage::Making { change } => Some(changed(key, change)),
        Stage::Unknown => Some(untold(&subject)),
    }
}

/// Returns a line for each resource that `to` leaves as it is, as it no longer has its account. Then one
/// for each provider whose token `to` no longer has.
fn leaves(from: &Declaration, to: &Declaration) -> Vec<Line> {
    let accounts = from.resources.iter().flat_map(|(provider, made)| {
        let kept = to.resources.get(provider);
        let kept =
            move |account: &String| kept.is_some_and(|kept| kept.places.contains_key(account));
        let left = made
            .places
            .iter()
            .filter(move |(account, _)| !kept(account));
        left.map(move |(account, resources)| (provider, account, resources))
    });
    let leaves = accounts.flat_map(|(provider, account, resources)| {
        resources.keys().map(move |name| {
            let text = format!("this leaves {provider} {account}: {name}");
            match name.starts_with("machine ") {
                true => Line::warning(format!("{text}, which keeps running, and may cost")),
                false => Line::note(format!("{text} as it is")),
            }
        })
    });
    let [had, has] = [from, to].map(|it| -> BTreeSet<&Name> {
        let components = it.components.iter();
        let holders = components.filter(|(_, component)| component.sealed.contains_key(TOKEN));
        holders.map(|(name, _)| name).collect()
    });
    let tokens = had.difference(&has).map(|provider| {
        Line::warning(format!(
            "the token of `{provider}` stays valid until it is revoked there"
        ))
    });
    leaves.chain(tokens).collect()
}

/// Returns the line of what a controller does to the resource `key`.
pub(crate) fn changed(key: &Key, change: &Change) -> Line {
    let mark = match (&change.from, &change.to) {
        (None, _) => Mark::New,
        (Some(_), None) => Mark::Remove,
        (Some(_), Some(_)) => Mark::Change,
    };
    Line::change(mark, described(key, change))
}

#[cfg(test)]
mod tests {
    use schema::declaration::{Item, Made, Storage};
    use schema::nix::NIXOS;
    use schema::resource::At;
    use schema::test::{self, CLOUD, SITE, VM};

    use super::*;

    #[test]
    fn a_deploy_leaves_what_is_in_an_account_that_it_no_longer_has() {
        let mut without = Declaration::default();
        let provider = without.components[&SITE].clone();
        let name = Name::from_static("google-cloud");
        without.components.insert(name.clone(), provider);
        let mut with = without.clone();
        let provider = with.components.get_mut(&name).expect("the provider");
        provider.sealed.insert(TOKEN.to_owned(), Item::default());
        let made =
            ["bucket web", "machine web"].map(|name| (name.to_owned(), serde_json::Value::Null));
        let account = ("acme".to_owned(), made.into());
        let made = Made {
            places: [account].into(),
            ..Made::default()
        };
        with.resources.insert(name, made);
        let lines = |to: &Declaration| {
            let lines = leaves(&with, to).into_iter();
            lines.map(|line| line.text().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(lines(&with), Vec::<String>::new());
        let left = [
            "this leaves google-cloud acme: bucket web as it is",
            "this leaves google-cloud acme: machine web, which keeps running, and may cost",
            "the token of `google-cloud` stays valid until it is revoked there",
        ];
        assert_eq!(lines(&without), left);
    }

    #[test]
    fn a_system_that_is_refused_is_shown_after_the_one_that_runs() {
        let systems = |path: &str| Some(format!(r#"{{"boots":"{path}","runs":"{path}"}}"#));
        let change = Change {
            from: systems("old"),
            to: systems("new"),
            ..Change::default()
        };
        let key = "vm/nixos/vm/system".parse().expect("a key");
        let refused = Stage::Refused {
            change,
            why: "it does not start".to_owned(),
        };
        let line = planned((&key, &refused)).expect("a line");
        let expected = "nixos vm: system, runs old -> new, boots old -> new: it does not start";
        assert_eq!(line.text(), expected);
    }

    #[test]
    fn a_declaration_is_deployed_again_where_it_was_refused_or_failed_or_what_was_settled_changes()
    {
        let running = Declaration {
            serial: 2,
            ..Declaration::default()
        };
        let own = Key {
            host: VM,
            controller: NIXOS,
            resource: None,
        };
        let system = Key {
            resource: Some(At {
                place: "vm".to_owned(),
                name: "system".to_owned(),
            }),
            ..own.clone()
        };
        let again = |logged: Stage, looked: Stage| {
            let logged = Resource {
                key: own.clone(),
                serial: running.serial,
                found: None,
                ours: true,
                stage: logged,
            };
            let story = Story {
                resources: [(own.clone(), logged)].into(),
                ..Story::default()
            };
            again(&running, &[(system.clone(), looked)].into(), &story)
        };
        let makes = || Stage::Making {
            change: Change::default(),
        };
        let refused = || Stage::Refused {
            change: Change::default(),
            why: "no".to_owned(),
        };
        assert_eq!(again(Stage::Settled, Stage::Settled), None);
        assert_eq!(again(makes(), makes()), None, "it is still at work");
        let serial = running.serial;
        let because =
            |why: &str| Some(format!("the files are those of deploy {serial}, but {why}"));
        let drifted = because("`vm/nixos` finds otherwise now");
        assert_eq!(again(Stage::Settled, makes()), drifted);
        let refused = again(refused(), Stage::Settled);
        assert_eq!(refused, because("`vm/nixos` was refused"));
        let failing = Stage::Failing {
            change: Change::default(),
            why: "no".to_owned(),
        };
        let failed = because("`vm/nixos/vm/system` failed before");
        assert_eq!(again(makes(), failing.clone()), failed);
        // A host that restarted since does not know it any more.
        let failed = because("`vm/nixos` failed before");
        assert_eq!(again(failing, makes()), failed);
    }

    #[test]
    fn a_host_without_a_new_backup_is_named_unless_another_host_has_the_storage() {
        let mut running = Declaration::default();
        let now = SystemTime::UNIX_EPOCH + 3 * DAY;
        let mut story = Story::default();
        let shown = |running: &Declaration, story: &Story| {
            let notes = unsaved(running, story, now);
            let named = |note: Line| {
                note.text()
                    .split_inclusive(" is ")
                    .next()
                    .map(str::to_owned)
            };
            notes.into_iter().filter_map(named).collect::<Vec<_>>()
        };
        assert!(shown(&running, &story).is_empty(), "the database is silent");
        let statuses = running.hosts.keys();
        let statuses = statuses.map(|host| (host.clone(), test::status(&running, host)));
        story.statuses = statuses.collect();
        let days = |days: u32| u64::try_from((days * DAY).as_millis()).expect("it fits");
        story.backups = [(CLOUD, days(1)), (VM, days(2))].into();
        let [cloud, laptop] = ["the newest backup of cloud is ", "no backup of laptop is "];
        assert_eq!(shown(&running, &story), [cloud], "a folder of cloud");
        running.storage = Some(Storage {
            address: "gs://example".to_owned(),
        });
        assert_eq!(shown(&running, &story), [cloud, laptop]);
    }
}
