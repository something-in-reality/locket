//! `locket diff`: compares the files with the declaration that this machine runs, and asks each
//! controller what it would do (`locket:controller/look`). What does not run yet, as on a new host,
//! cannot be asked.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write as _;
use std::time::Duration;

use anyhow::Result;
use futures::future::join_all;
use identity::{Root, Seed};
use kernel::Message;
use schema::database::Start;
use schema::declaration::{Declaration, Envelope};
use schema::kernel::Status;
use schema::thing::{Change, Key, Look, Stage, Thing};
use schema::{Error, Event as _, Name};
use tokio::time::timeout;

use crate::change::{Evaluated, changes, unlike};
use crate::files::{self, Within};
use crate::line::{Line, Mark};
use crate::locketd::Locketd;
use crate::loss::Losses;
use crate::story::{Events, Story, described, subject};
use crate::{Exit, Machine, Refusal, key};

/// How long the controllers and the database are waited for; a controller waits ten seconds for the
/// database.
const PATIENCE: Duration = Duration::from_secs(20);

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
        let evaluated = Evaluated::read(machine, within).await?;
        let locketd = machine.locketd();
        let mut declared = locketd.declared(None).await.map_err(Refusal::Locketd)?;
        let newest = declared.pop().ok_or(Refusal::Undeclared)?;
        let running = newest.read().ok();
        let before = newest.envelope;
        let locket = &evaluated.files.locket.name;
        if let Some(own) = running.as_ref().map(|running| &running.locket)
            && own != locket
        {
            return Err(Refusal::Elsewhere(own.clone(), locket.clone()).into());
        }
        let root = key::held(machine)?;
        let made = |root: Option<&Seed<Root>>| evaluated.declare(root, running.as_ref());
        let (made, keyless) = match made(root.as_ref()) {
            Err(manifest::Error::Keyless(what)) => (made(Some(&stand())), Some(what)),
            made => (made, None),
        };
        let (mut declaration, unread) = made.map_err(Refusal::Manifest)?;
        files::check(machine, &declaration).await?;
        declaration.serial = before.serial + 1;
        let warnings = unread.iter().map(|file| {
            Line::warning(format!(
                "no host reads the sealed file `{file}`: none lists its module, or git does not track it"
            ))
        });
        let mut notes: Vec<Line> = warnings.collect();
        let next = |declaration| keyless.map_or(Next::Deploys(declaration), Next::Keyless);
        let Some(running) = running else {
            let text = format!(
                "another release of locket made deploy {}, and this one cannot read it: what a deploy \
                 changes is not shown",
                before.serial
            );
            notes.push(Line::warning(text));
            return Ok(Plan {
                before,
                next: next(declaration),
                refused: false,
                lines: notes,
                losses: Losses::default(),
            });
        };
        if before.format != evaluated.format()
            && let Some(what) = unlike(&running, &declaration)
        {
            return Err(Refusal::Together(what).into());
        }
        // Both at once, since a controller may need the database to answer.
        let looks = looked(&locketd, &running, &declaration);
        let (looked, story) = futures::join!(looks, told(&locketd, &running.database));

        let story = story.unwrap_or_else(|silent| {
            notes.push(silent);
            Story::default()
        });
        let (unknown, makes): (BTreeMap<_, _>, BTreeMap<_, _>) = looked
            .into_iter()
            .partition(|(_, stage)| matches!(stage, Stage::Failing(..)));
        notes.extend(unknown.iter().filter_map(planned));
        let mut lines = changes(&running, &declaration);
        let again = match lines.is_empty() {
            true => again(&running, &makes, &story),
            false => None,
        };
        let moves = !lines.is_empty() || again.is_some();
        let mut losses = BTreeMap::new();
        if moves {
            for (key, stage) in &makes {
                let loses = stage.change().and_then(|it| Some((it, it.loses.clone()?)));
                match loses {
                    Some((change, what)) => {
                        drop(losses.insert(key.clone(), (change.clone(), what)))
                    }
                    None => lines.extend(planned((key, stage))),
                }
            }
            notes.extend(again.map(Line::note));
        } else {
            let mut text = format!("nothing changes since deploy {}", running.serial);
            let behind = behind(&before, &running, &story);
            if !behind.is_empty() {
                text = format!("{text}, which {} does not run yet", behind.join(", "));
            }
            notes.push(Line::note(text));
        }
        lines.extend(notes);
        Ok(Plan {
            before,
            next: match moves {
                true => next(declaration),
                false => Next::Nothing(running),
            },
            refused: moves && makes.values().any(refuses),
            lines,
            losses: Losses::new(losses),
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

/// Returns the key of zeros, with which a change that takes the locket's key is shown without it.
fn stand() -> Seed<Root> {
    let words = [["abandon"; 23].join(" "), "art".to_owned()].join(" ");
    Seed::from_words(&words).expect("the words of a key of zeros")
}

/// Asks each controller that runs, and that `to` keeps, what it would do with `to`. One that does
/// not answer is [`Stage::Failing`].
async fn looked(
    locketd: &Locketd,
    running: &Declaration,
    to: &Declaration,
) -> BTreeMap<Key, Stage> {
    let body = schema::encode(to);
    let controllers = running.hosts.keys().flat_map(|host| {
        let kept: BTreeSet<&Name> = to.controllers(host).collect();
        let controllers = running.controllers(host);
        let controllers = controllers.filter(move |controller| kept.contains(controller));
        controllers.map(move |controller| (host, controller))
    });
    let looks = controllers.map(async |(host, controller)| {
        let look = Look {
            declaration: body.clone(),
        };
        let looked = async {
            let asked = locketd.ask(Some(controller), Some(host), Message::from(look));
            let events = asked.await?.value;
            let things = events.iter().map(|event| schema::decode::<Thing>(event));
            Ok::<Vec<_>, Error>(things.collect::<Result<_, _>>()?)
        };
        let why = match timeout(PATIENCE, looked).await {
            Ok(Ok(things)) => {
                let things = things.into_iter();
                return things.map(|thing| (thing.key, thing.stage)).collect();
            }
            Ok(Err(error)) => error.to_string(),
            Err(_) => "no answer".to_owned(),
        };
        let own = Key {
            host: host.clone(),
            controller: controller.clone(),
            thing: None,
        };
        vec![(own, Stage::Failing(Change::default(), why))]
    });
    join_all(looks).await.into_iter().flatten().collect()
}

/// Returns what the database holds of the hosts and their controllers, or a line that says why it
/// does not answer.
async fn told(locketd: &Locketd, database: &Name) -> Result<Story, Line> {
    let text = format!(
        "this lacks what was refused before and which hosts lag, as the database on {database} does not \
         answer"
    );
    let topics = [Status::TOPIC, Thing::TOPIC];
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

/// Returns why the same files are worth deploying again: nobody deployed them, something was
/// refused, or a controller now finds otherwise what it had settled.
fn again(running: &Declaration, makes: &BTreeMap<Key, Stage>, story: &Story) -> Option<String> {
    if running.undeployed() {
        return Some("nobody has deployed these files yet".to_owned());
    }
    let serial = running.serial;
    let mut things = story.things.values().filter(|it| it.serial == serial);
    let refused = things.find(|thing| refuses(&thing.stage));
    let refused = refused.map(|thing| format!("`{}` was refused", thing.key));
    let changed = makes.iter().filter(|(_, stage)| stage.change().is_some());
    let mut controllers = changed.map(|(key, _)| Key {
        thing: None,
        ..key.clone()
    });
    let drifted = controllers.find(|controller| {
        let own = story.things.get(controller);
        own.is_some_and(|own| own.serial == serial && own.stage == Stage::Settled)
    });
    let drifted = drifted.map(|controller| format!("`{controller}` finds otherwise now"));
    let why = refused.or(drifted)?;
    Some(format!("the files are those of deploy {serial}, but {why}"))
}

/// Returns each host that does not run the newest declaration yet.
fn behind(envelope: &Envelope, running: &Declaration, story: &Story) -> Vec<Name> {
    if story.statuses.is_empty() {
        return Vec::new();
    }
    let digest = Some(&envelope.digest);
    let runs = |host: &Name| story.statuses.get(host).and_then(|it| it.digest.as_ref()) == digest;
    let hosts = running.hosts.keys().filter(|host| !runs(host));
    hosts.cloned().collect()
}

fn refuses(stage: &Stage) -> bool {
    matches!(stage, Stage::Refused(..))
}

fn planned((key, stage): (&Key, &Stage)) -> Option<Line> {
    let subject = subject(key);
    match stage {
        Stage::Settled => None,
        Stage::Failing(_, why) => Some(Line::note(format!(
            "{subject} cannot say yet all that it would do: {why}"
        ))),
        Stage::Refused(_, why) => Some(Line::error(format!("{subject}: {why}"))),
        Stage::Making(change) => Some(changed(key, change)),
    }
}

/// Returns the line of what a controller does to the thing `key`.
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
    use schema::nix::NIXOS;
    use schema::test::VM;
    use schema::thing::{At, Whose};

    use super::*;

    #[test]
    fn a_declaration_is_deployed_again_where_it_was_refused_or_what_was_settled_changes() {
        let running = Declaration {
            serial: 2,
            ..Declaration::default()
        };
        let own = Key {
            host: VM,
            controller: NIXOS,
            thing: None,
        };
        let system = Key {
            thing: Some(At {
                place: "vm".to_owned(),
                name: "system".to_owned(),
            }),
            ..own.clone()
        };
        let again = |logged: Stage, looked: Stage| {
            let logged = Thing {
                key: own.clone(),
                serial: running.serial,
                found: None,
                outputs: BTreeMap::new(),
                whose: Whose::Ours,
                stage: logged,
            };
            let story = Story {
                things: [(own.clone(), logged)].into(),
                ..Story::default()
            };
            again(&running, &[(system.clone(), looked)].into(), &story)
        };
        let makes = || Stage::Making(Change::default());
        let refused = || Stage::Refused(Change::default(), "no".to_owned());
        assert_eq!(again(Stage::Settled, Stage::Settled), None);
        assert_eq!(again(makes(), makes()), None, "it is still at work");
        let serial = running.serial;
        let because =
            |why: &str| Some(format!("the files are those of deploy {serial}, but {why}"));
        let drifted = because("`vm/nixos` finds otherwise now");
        assert_eq!(again(Stage::Settled, makes()), drifted);
        let refused = again(refused(), Stage::Settled);
        assert_eq!(refused, because("`vm/nixos` was refused"));
    }
}
