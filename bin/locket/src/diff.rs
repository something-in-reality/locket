//! `locket diff`: what a deploy of the locket's files would do ([`Plan`]). `locket deploy` prints the
//! same before it asks.
//!
//! The declaration that the files make is compared with the one that this machine runs, and each
//! controller is asked what it would do with it (`locket:controller/look`). A controller finds and
//! plans on its own host as it does when it runs, and makes and publishes nothing. What does not
//! run yet, as on a new host, cannot be asked: what it will make has only the lines of the
//! declaration.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use futures::future::join_all;
use identity::{Root, Seed};
use kernel::Message;
use schema::database::Start;
use schema::declaration::{Declaration, Signed};
use schema::kernel::Status;
use schema::thing::{Change, Key, Look, Stage, Thing};
use schema::{Error, Event as _, Name};
use tokio::time::timeout;

use crate::change::{Evaluated, changes};
use crate::line::{Line, Mark};
use crate::locketd::Locketd;
use crate::story::{Events, Story, described, subject};
use crate::{Exit, Machine, Refusal, deploy, key};

/// How long the controllers and the database are waited for. A controller itself waits ten seconds
/// for the database.
const PATIENCE: Duration = Duration::from_secs(20);

/// Prints what a deploy of the files that `within` finds would do.
///
/// # Errors
///
/// Returns the errors of [`Plan::read`].
pub(crate) async fn diff(machine: &Machine, within: Option<&Path>) -> Result<Exit> {
    let plan = Plan::read(machine, within).await?;
    write!(machine.terminal.out(), "{plan}")?;
    Ok(if plan.refused {
        Exit::Failed
    } else {
        Exit::Converged
    })
}

/// What a deploy of the files does. Its `Display` is what `diff` and `deploy` print.
#[derive(Debug)]
pub(crate) struct Plan {
    /// The declaration that this machine runs, which the next one is made from.
    pub(crate) before: Signed,
    /// That declaration.
    pub(crate) running: Declaration,
    /// The declaration that a deploy signs, or what of it only the locket's key makes, which is not on
    /// this machine. `None` where the files make the running one, and that need not be deployed again.
    pub(crate) next: Option<Result<Declaration, String>>,
    /// Whether a controller refuses a change.
    refused: bool,
    /// What a person reads of it.
    lines: Vec<Line>,
}

impl Plan {
    /// Evaluates the files that `within` finds on `machine`, compares what they make with what the
    /// machine's `locketd` runs, and asks each controller what it would do.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Locketd`] if this machine runs no `locketd` that answers,
    /// [`Refusal::Undeclared`] if that has no declaration, the errors of [`Evaluated::read`], and
    /// [`Refusal::Manifest`] if the files make no declaration.
    pub(crate) async fn read(machine: &Machine, within: Option<&Path>) -> Result<Plan> {
        let evaluated = Evaluated::read(machine, within).await?;
        let locketd = machine.locketd();
        let (before, running) = running(&locketd).await?;
        let root = key::held(machine)?;
        let made = |root: Option<&Seed<Root>>| evaluated.declare(root, Some(&running));
        let (made, keyless) = match made(root.as_ref()) {
            Err(manifest::Error::Keyless(what)) => (made(Some(&stand())), Some(what)),
            made => (made, None),
        };
        let (declaration, warnings) = made.map_err(Refusal::Manifest)?;
        // Both at once, since a controller may need the database to answer.
        let looks = looked(&locketd, &running, &declaration);
        let (looked, story) = futures::join!(looks, told(&locketd, &running.database));

        let warnings = warnings.iter().map(|it| Line::warning(it.to_string()));
        let mut notes: Vec<Line> = warnings.collect();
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
        if moves {
            lines.extend(makes.iter().filter_map(planned));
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
            running,
            next: moves.then_some(keyless.map_or(Ok(declaration), Err)),
            refused: moves && makes.values().any(refuses),
            lines,
        })
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.lines.iter().try_for_each(|line| writeln!(f, "{line}"))
    }
}

/// Returns the declaration that this machine runs, signed and read.
///
/// # Errors
///
/// Returns [`Refusal::Locketd`] and [`Refusal::Undeclared`] as [`Plan::read`] does, and an error where a
/// newer declaration is one that only a later version of locket reads.
async fn running(locketd: &Locketd) -> Result<(Signed, Declaration)> {
    let mut declared = locketd.declared(None).await.map_err(Refusal::Locketd)?;
    let newer = declared.split_off(declared.len().min(1));
    if let Some(newer) = newer.first() {
        let by = deploy::by(&newer.envelope);
        return Err(anyhow!(
            "{by} deployed with a newer version of locket than this one"
        ));
    }
    let signed = declared.pop().ok_or(Refusal::Undeclared)?;
    let running = signed.read();
    let running = running.context("failed to read the running declaration")?;
    Ok((signed, running))
}

/// Returns the key that makes what only the locket's key makes, where that is not on this machine, so that
/// the change can be shown all the same. It is no secret, and always the same.
fn stand() -> Seed<Root> {
    let words = [["abandon"; 23].join(" "), "art".to_owned()].join(" ");
    Seed::from_words(&words).expect("the words of a key of zeros")
}

/// Asks each controller that runs, and that `to` keeps on its host, what it would do with `to`.
/// Returns the stage of each thing, and of each controller that does not know all of it, which is
/// [`Stage::Failing`] where it does not answer.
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

/// Returns what the database, on the host `database`, holds of the hosts and their controllers, or
/// a line that says why it does not answer.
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

/// Returns why `running` is worth deploying again as it is, if it is: nobody deployed it, something of it
/// was refused, which is not made again before a later declaration, or a controller that settled it
/// now `makes` something, so that what the log says of it is no proof that a host runs it.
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

/// Returns each host of `running`, which `signed` is, that does not run it yet, and none where no host's
/// status was read.
fn behind(signed: &Signed, running: &Declaration, story: &Story) -> Vec<Name> {
    if story.statuses.is_empty() {
        return Vec::new();
    }
    let digest = Some(&signed.envelope.digest);
    let runs = |host: &Name| story.statuses.get(host).and_then(|it| it.digest.as_ref()) == digest;
    let hosts = running.hosts.keys().filter(|host| !runs(host));
    hosts.cloned().collect()
}

/// Returns whether a controller at `stage` refuses a change.
fn refuses(stage: &Stage) -> bool {
    matches!(stage, Stage::Refused(..))
}

/// Returns the line that shows what a controller would do about a thing, or cannot say.
fn planned((key, stage): (&Key, &Stage)) -> Option<Line> {
    let subject = subject(key);
    match stage {
        Stage::Settled => None,
        Stage::Failing(_, why) => Some(Line::note(format!(
            "{subject} cannot say yet all that it would do: {why}"
        ))),
        Stage::Refused(_, why) => Some(Line::error(format!("{subject}: {why}"))),
        Stage::Making(change) => {
            let mark = match (&change.from, &change.to) {
                (None, _) => Mark::New,
                (Some(_), None) => Mark::Remove,
                (Some(_), Some(_)) => Mark::Change,
            };
            Some(Line::change(mark, described(key, change)))
        }
    }
}

#[cfg(test)]
mod tests {
    use schema::nix::NIXOS;
    use schema::test::{GUEST, declaration};
    use schema::thing::{At, Whose};

    use super::*;

    #[test]
    fn a_declaration_is_deployed_again_where_it_was_refused_or_what_was_settled_changes() {
        let running = Declaration {
            serial: 2,
            ..declaration()
        };
        let own = Key {
            host: GUEST,
            controller: NIXOS,
            thing: None,
        };
        let system = Key {
            thing: Some(At {
                place: "guest".to_owned(),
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
        let drifted = because("`guest/nixos` finds otherwise now");
        assert_eq!(again(Stage::Settled, makes()), drifted);
        let refused = again(refused(), Stage::Settled);
        assert_eq!(refused, because("`guest/nixos` was refused"));
    }
}
