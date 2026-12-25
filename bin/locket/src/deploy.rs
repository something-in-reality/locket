//! `locket deploy`: prints what `locket diff` does, asks, and hands the declaration to this
//! machine's `locketd`. Every host then moves to it on its own; the command only follows their
//! events until each runs it, or says why not.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::pin::pin;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use backon::Retryable as _;
use futures::StreamExt as _;
use kernel::{Message, WAITS};
use schema::database::Start;
use schema::declaration::{Builder, Declaration, Envelope, Signed};
use schema::kernel::{Deploy, State, Status};
use schema::nix::{Add, BUILDER};
use schema::resource::{Resource, Stage};
use schema::{Error, Event as _, Name};
use tokio::time::Instant;

use crate::diff::{Next, Plan, failures};
use crate::files::Within;
use crate::line::{Line, elapsed};
use crate::locketd::Locketd;
use crate::story::{Event, Events, Goal, Phase, Says, Story};
use crate::{Exit, Machine, Refusal};

/// How long the declaration waits until the builder has the derivations.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long the database may be silent before the person is told so.
pub(crate) const SILENT: Duration = Duration::from_secs(10);

/// How long a deploy follows hosts that get no further: twice the ten minutes that a switch waits
/// for its confirmation, so that one that reverts is told as such.
const QUIET: Duration = Duration::from_secs(1200);

/// How long a deploy follows hosts that get no further while one of them makes something, as a build.
const LONG: Duration = Duration::from_secs(3600);

pub(crate) async fn deploy(
    machine: &Machine,
    within: Within<'_>,
    yes: bool,
    losing: &[String],
) -> Result<Exit> {
    let started = Instant::now();
    let mut plan = Plan::read(machine, within).await?;
    plan.losses.name(losing)?;
    let mut out = machine.terminal.out();
    write!(out, "{plan}")?;
    let locketd = machine.locketd();
    let Plan {
        before,
        next,
        versions,
        stale,
        mut losses,
        ..
    } = plan;
    let (declaration, new) = match next {
        Next::Nothing(running) => (running, false),
        Next::Keyless(what) => return Err(Refusal::Keyless(what).into()),
        Next::Deploys(mut declaration) => {
            if !yes {
                losses.ask(machine).await?;
                ask(machine).await?;
            }
            declaration.losing = losses.agreed()?;
            for line in stale.write()? {
                writeln!(out, "{line}")?;
            }
            (declaration, true)
        }
    };
    let mut copying = pin!(copied(machine, &declaration));
    // Whether the builder has what it builds.
    let mut given = false;
    let envelope = if new {
        // A copy that takes longer goes on beside the deploy.
        if let Ok(copied) = tokio::time::timeout(PATIENCE, &mut copying).await {
            copied?;
            given = true;
        }
        let draft = Signed::draft(&declaration, Some(&before));
        hand(&locketd, draft).await?
    } else {
        before
    };
    let exit = {
        let goal = Goal {
            envelope: &envelope,
            declaration: &declaration,
            versions: &versions,
        };
        let mut following = pin!(follow(&locketd, goal, &mut out));
        loop {
            tokio::select! {
                exit = &mut following => break exit?,
                copied = &mut copying, if !given => {
                    copied?;
                    given = true;
                }
            }
        }
    };
    if let Some(Builder { host: builder, .. }) = &declaration.builder
        && exit == Exit::Unfinished
        && !given
    {
        let text = format!(
            "{builder} never got what it has to build; run `locket deploy` again once it answers"
        );
        writeln!(out, "{}", Line::warning(text))?;
    }
    let serial = envelope.serial;
    if exit == Exit::Converged {
        let text = format!("deploy {serial} in {}", elapsed(started.elapsed()));
        writeln!(out, "{}", Line::status("Finished", text))?;
    }
    Ok(exit)
}

async fn ask(machine: &Machine) -> Result<()> {
    let answer = machine
        .line("deploy these changes? [y/N] ".to_owned(), true)
        .await?;
    let answer = answer.ok_or(Refusal::Unasked)?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err(Refusal::Cancelled.into()),
    }
}

/// Hands `draft` to `locketd`, which signs it as the user's and runs it.
async fn hand(locketd: &Locketd, draft: Signed) -> Result<Envelope> {
    let Signed { envelope, body } = draft;
    let request = Deploy {
        envelope: envelope.clone(),
        body,
    };
    let handed = locketd.call(None, request).await;
    handed
        .map_err(|error| anyhow!(error).context("this machine's `locketd` refused the deploy"))?;
    Ok(envelope)
}

/// Gives the builder each derivation of `declaration`. A copy that is cut short is made again, and
/// goes on from what the one before it added; the person is told why. What the builder's nix refuses
/// is final.
async fn copied(machine: &Machine, declaration: &Declaration) -> Result<()> {
    let Some(Builder { host: builder, .. }) = &declaration.builder else {
        return Ok(());
    };
    let (locketd, nix) = (machine.locketd(), machine.nix());
    let systems = declaration.systems().into_values();
    let derivations = systems.map(|system| system.derivation.to_string());
    let derivations: BTreeSet<String> = derivations.collect();
    let copy = || async {
        // What the builder's nix asks for is in the answer to the call that carries this one's store.
        let (mut asks, asked) = futures::channel::mpsc::channel(1);
        let request = Message::<Add> {
            value: Add {
                derivations: derivations.iter().cloned().collect(),
            },
            body: nix.serve(asked.boxed())?,
        };
        let answer = locketd.ask(None, Some(builder), request).await?;
        let mut asking = answer.body;
        while let Some(chunk) = asking.next().await {
            // The store may stop once it has answered, before the builder's nix has.
            drop(futures::SinkExt::send(&mut asks, Ok(chunk?)).await);
        }
        anyhow::Ok(())
    };
    let mut told = None;
    let tell = |error: &anyhow::Error, _| {
        let why = format!("{error:#}");
        if told.as_ref() != Some(&why) {
            let text =
                format!("{builder} does not have what it builds yet, and is given it again: {why}");
            drop(writeln!(machine.terminal.out(), "{}", Line::warning(text)));
            told = Some(why);
        }
    };
    let copied = copy.retry(WAITS).when(passes).notify(tell).await;
    copied.context(Refusal::Ungiven(builder.clone()))
}

fn passes(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<Error>(), Some(Error::Retry(_)))
}

async fn follow(locketd: &Locketd, goal: Goal<'_>, out: &mut (dyn Write + Send)) -> Result<Exit> {
    let Goal {
        envelope,
        declaration,
        ..
    } = goal;
    let topics = [Status::TOPIC, Resource::TOPIC];
    let mut events = Events::new(locketd, &topics, Start::Newest);
    let mut following = Following {
        goal,
        story: Story::default(),
        deployed: BTreeSet::new(),
    };
    let mut overtaken = pin!(overtaken(locketd, envelope));
    // What the log would say if the database answered, such as why its storage cannot be made.
    let mut failures = pin!(failures(locketd, declaration));
    let mut failing: BTreeMap<_, Vec<Line>> = BTreeMap::new();
    let (mut advanced, mut done, mut noted) = (Instant::now(), 0, false);
    loop {
        let patience = following.patience();
        let told = tokio::select! {
            biased;
            newer = &mut overtaken => {
                let text = format!(
                    "deploy {} was overtaken by {}, of {}",
                    envelope.serial, newer.serial, by(&newer)
                );
                writeln!(out, "{}", Line::error(text))?;
                return Ok(Exit::Failed);
            }
            told = events.next() => told?,
            () = tokio::time::sleep_until(advanced + SILENT), if !noted => {
                noted = true;
                if following.story.statuses.is_empty() {
                    let text = match &declaration.database {
                        Some(host) => format!(
                            "the hosts go on without the database on {host}, which does not answer yet"
                        ),
                        None => "the hosts have no database, so nothing is known of them".to_owned(),
                    };
                    writeln!(out, "{}", Line::note(locketd.unanswered(text)))?;
                }
                continue;
            }
            Some((controller, lines)) = failures.next(),
                if noted && following.story.statuses.is_empty() =>
            {
                if failing.get(&controller) != Some(&lines) {
                    for line in &lines {
                        writeln!(out, "{line}")?;
                    }
                    failing.insert(controller, lines);
                }
                continue;
            }
            () = tokio::time::sleep_until(advanced + patience) => {
                let failing = failing.values().flatten().filter(|_| following.story.statuses.is_empty());
                for line in following.story.lags(goal).iter().chain(failing) {
                    writeln!(out, "{line}")?;
                }
                let minutes = patience.as_secs() / 60;
                let text = format!("the hosts go on; nothing got further for {minutes} minutes");
                writeln!(out, "{}", Line::note(locketd.unanswered(text)))?;
                return Ok(Exit::Unfinished);
            }
        };
        for line in told.iter().flat_map(|event| following.tell(event)) {
            writeln!(out, "{line}")?;
        }
        if following.done() > done {
            (advanced, done) = (Instant::now(), following.done());
        }
        let (lines, exit) = following.moved();
        for line in lines {
            writeln!(out, "{line}")?;
        }
        out.flush()?;
        if let Some(exit) = exit {
            return Ok(exit);
        }
    }
}

pub(crate) fn by(envelope: &Envelope) -> String {
    let signer = envelope.signer.as_ref();
    signer.map_or("the locket's key".to_owned(), ToString::to_string)
}

/// Returns the envelope that took the place of `envelope` on this machine, once one has.
async fn overtaken(locketd: &Locketd, envelope: &Envelope) -> Envelope {
    let other = || async {
        let declared = locketd.declared(Some(envelope.digest.clone())).await;
        let newest = declared.ok().and_then(|mut declared| declared.pop());
        let other = newest.filter(|newest| newest.envelope.digest != envelope.digest);
        other.map(|newest| newest.envelope).ok_or(())
    };
    let other = other.retry(WAITS).await;
    other.expect("the attempts are without end")
}

struct Following<'a> {
    goal: Goal<'a>,
    story: Story,
    /// The hosts of which the person was told that they run it.
    deployed: BTreeSet<Name>,
}

impl Following<'_> {
    /// Returns how much of the deploy is done: a step for each component that runs and each change
    /// that is being made, and two for each that is made. A failure undoes its step, so that a
    /// change which fails without end gets no further.
    fn done(&self) -> usize {
        let statuses = self.story.statuses.values();
        let statuses =
            statuses.filter(|status| status.digest.as_ref() == Some(&self.goal.envelope.digest));
        let states = statuses.flat_map(|status| self.goal.states(status));
        let running = states.filter(|(_, state)| *state == Some(&State::Running));
        let steps = self.resources().map(|resource| match &resource.stage {
            Stage::Making { .. } => 1,
            Stage::Settled => 2,
            Stage::Failing { .. } | Stage::Refused { .. } | Stage::Unknown => 0,
        });
        running.count() + steps.sum::<usize>()
    }

    /// Returns how long the deploy may get no further. What another host makes may wait for the
    /// builder, so it counts once the builder is done.
    fn patience(&self) -> Duration {
        let Goal {
            envelope,
            declaration,
            ..
        } = self.goal;
        let builder = declaration.builder.as_ref().map(|it| &it.host);
        let built = builder.is_none_or(|builder| {
            self.story.stage(envelope, builder, &BUILDER) == Some(&Stage::Settled)
        });
        let mut makes = self.resources();
        let makes = makes.any(|resource| {
            matches!(resource.stage, Stage::Making { .. })
                && (built || Some(&resource.key.host) == builder)
        });
        if makes { LONG } else { QUIET }
    }

    fn resources(&self) -> impl Iterator<Item = &Resource> {
        let resources = self.story.resources.values();
        resources.filter(|resource| resource.serial >= self.goal.envelope.serial)
    }

    /// Returns what `event` tells of this deploy, but not that something is over.
    fn tell(&mut self, event: &Event) -> Vec<Line> {
        let current = match &event.says {
            Says::Runs(status) => status.digest.as_ref() == Some(&self.goal.envelope.digest),
            Says::Makes(resource) => {
                resource.serial >= self.goal.envelope.serial && resource.stage != Stage::Settled
            }
            _ => false,
        };
        let told = self.story.tell(event).into_iter();
        let told = told.filter(|told| current && !told.over);
        told.map(|told| told.line).collect()
    }

    /// Returns a line for each host that now runs the declaration, and, once no host moves any
    /// more, how the deploy ended.
    fn moved(&mut self) -> (Vec<Line>, Option<Exit>) {
        let phases = self.story.phases(self.goal);
        let mut lines = Vec::new();
        for (host, _) in phases.iter().filter(|(_, phase)| *phase == Phase::Runs) {
            if self.deployed.insert(host.clone()) {
                lines.push(Line::status("Deployed", host.to_string()));
            }
        }
        if phases
            .iter()
            .any(|(_, phase)| matches!(phase, Phase::Moves(_)))
        {
            return (lines, None);
        }
        let failed = phases.iter().filter_map(|(host, phase)| match phase {
            Phase::Failed(why) => Some(Line::error(format!("{host}: {why}"))),
            _ => None,
        });
        let runs = lines.len();
        lines.extend(failed);
        let exit = if lines.len() == runs {
            Exit::Converged
        } else {
            Exit::Failed
        };
        (lines, Some(exit))
    }
}

#[cfg(test)]
mod tests {
    use schema::resource::{Change, Key};
    use schema::test::{VM, status, versions};

    use super::*;

    #[test]
    fn a_deploy_gets_further_by_each_step_once_however_often_it_fails() {
        let declaration = Declaration::default();
        let envelope = Signed::draft(&declaration, None).envelope;
        let versions = versions(&declaration);
        let mut following = Following {
            goal: Goal {
                envelope: &envelope,
                declaration: &declaration,
                versions: &versions,
            },
            story: Story::default(),
            deployed: BTreeSet::new(),
        };
        let mut done = |says| {
            following.tell(&Event {
                position: 1.into(),
                time: 0,
                cause: None,
                host: Some(VM),
                says,
            });
            (following.done(), following.patience())
        };
        let builds = |stage| {
            Says::Makes(Resource {
                key: Key {
                    host: VM,
                    controller: BUILDER,
                    resource: None,
                },
                serial: envelope.serial,
                found: None,
                ours: true,
                stage,
            })
        };
        let runs = || Says::Runs(status(&declaration, &VM));
        let (running, _) = done(runs());
        assert_eq!(running, declaration.runs(&VM).count());
        assert_eq!(done(runs()), (running, QUIET));
        for _ in 0..2 {
            let making = Stage::Making {
                change: Change::default(),
            };
            assert_eq!(done(builds(making)), (running + 1, LONG));
            let failing = Stage::Failing {
                change: Change::default(),
                why: "no answer".to_owned(),
            };
            assert_eq!(done(builds(failing)), (running, QUIET));
        }
        assert_eq!(done(builds(Stage::Settled)), (running + 2, QUIET));
    }
}
