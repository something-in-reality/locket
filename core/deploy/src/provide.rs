//! [`plan`] and [`apply`]: each provider's plan of what the locket requires, and its changes made.

use std::collections::BTreeMap;

use anyhow::Result;
use futures_util::future::join_all;
use provider::{Action, Change, Outcome, Provider, Required};

use crate::render::{Count, Detail, Heading, Line, Live, Mark, Name, Section, Table};

/// Each linked provider with its plan, or why it failed to plan.
pub struct Provided<'a> {
    /// The providers and their plans, in the order they are linked.
    pub plans: Vec<(&'a dyn Provider, Result<provider::Plan>)>,
}

impl std::fmt::Debug for Provided<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let plans = self
            .plans
            .iter()
            .map(|(provider, plan)| (provider.name(), plan));
        f.debug_map().entries(plans).finish()
    }
}

impl Provided<'_> {
    /// Returns every provider's name and plan, or `None` when one failed.
    #[must_use]
    pub fn planned(&self) -> Option<Vec<(&'static str, &provider::Plan)>> {
        self.plans
            .iter()
            .map(|(provider, plan)| Some((provider.name(), plan.as_ref().ok()?)))
            .collect()
    }

    /// Returns the name of each provider whose plan holds an object it refuses.
    pub fn refused(&self) -> impl Iterator<Item = &'static str> {
        let plans = self.plans.iter();
        plans.filter_map(|(provider, plan)| {
            let plan = plan.as_ref().ok()?;
            (!plan.refused.is_empty()).then(|| provider.name())
        })
    }

    /// Returns whether a plan changes something.
    #[must_use]
    pub fn changes(&self) -> bool {
        let plans = self.plans.iter().filter_map(|(_, plan)| plan.as_ref().ok());
        plans.into_iter().any(|plan| !plan.changes.is_empty())
    }

    /// Returns the section of each provider that planned: its name as the heading, a line per
    /// change, then its notes; with the count of its changes' marks and the objects it leaves.
    #[must_use]
    pub(crate) fn sections(&self) -> Vec<(Section, Count)> {
        let plans = self.plans.iter();
        let plans =
            plans.filter_map(|(provider, plan)| Some((provider.name(), plan.as_ref().ok()?)));
        plans
            .map(|(name, plan)| {
                let mut lines: Vec<Line> = plan.changes.iter().map(planned).collect();
                lines.extend(plan.refused.iter().map(|refused| {
                    Line::new(Mark::Failed, Name::from(refused.object.as_str())).with(Detail::text(
                        identity::Report::new(&refused.reason).to_string(),
                    ))
                }));
                lines.extend(plan.notes.iter().map(|note| {
                    Line::new(Mark::Left, Name::default())
                        .with(Detail::text(format!("note: {note}")))
                }));
                let marks = plan.changes.iter().map(|change| Mark::from(change.action));
                let unchanged = std::iter::repeat_n(Mark::Unchanged, plan.unchanged);
                let count = marks.chain(unchanged).collect();
                (Section(vec![(Heading(name).to_string(), lines)]), count)
            })
            .collect()
    }

    /// Returns the name of every provider's line, which the table of the run's changes aligns.
    #[must_use]
    pub fn names(&self) -> Vec<Name> {
        let sections = self.sections();
        let lines = sections.into_iter().flat_map(|(section, _)| section.0);
        let lines = lines.flat_map(|(_, lines)| lines);
        lines.map(|line| line.name).collect()
    }
}

/// Plans each of `providers` against `required`, at once.
pub async fn plan<'a>(providers: &[&'a dyn Provider], required: &Required) -> Provided<'a> {
    let plans = providers.iter().map(|provider| async move {
        let plan = provider.plan(required).await.map_err(|error| {
            anyhow::Error::from(error).context(format!("failed to plan `{}`", provider.name()))
        });
        (*provider, plan)
    });
    Provided {
        plans: join_all(plans).await,
    }
}

/// Applies `provider`'s `plan` for `required` while a bar in `live`'s `table` counts the changes
/// ended; returns the line of each change's outcome in the plan's order, and how the apply ended.
///
/// # Errors
///
/// The provider failing to read its accounts again, beside the outcomes it reported.
pub(crate) async fn apply(
    provider: &dyn Provider,
    required: &Required,
    plan: &provider::Plan,
    live: &Live,
    table: Table,
) -> (Vec<Line>, Result<()>) {
    let bar = live.bar(table, &provider.name().into(), "applying");
    let total = plan.changes.len();
    let mut lines = BTreeMap::new();
    let mut report = |change: &Change, outcome: &Outcome| {
        lines.insert(change.object.clone(), outcome_line(change, outcome));
        bar.step(&format!("{} / {total}", lines.len()));
    };
    let applied = provider.apply(required, plan, &mut report).await;
    let lines = (plan.changes.iter()).filter_map(|change| lines.remove(&change.object));
    let applied = applied.map_err(|error| {
        anyhow::Error::from(error).context(format!("failed to apply `{}`", provider.name()))
    });
    (lines.collect(), applied)
}

/// Returns the line of a planned `change`: its action's mark, the object, and each difference.
fn planned(change: &Change) -> Line {
    let line = Line::new(change.action.into(), change.object.as_str().into());
    match change.differences.as_slice() {
        [] => line,
        differences => line.with(Detail::Items(differences.to_vec())),
    }
}

/// Returns the line of `change` once it ended with `outcome`: done, left with why, or failed with
/// its error's chain.
pub(crate) fn outcome_line(change: &Change, outcome: &Outcome) -> Line {
    let name = Name::from(change.object.as_str());
    match outcome {
        Outcome::Done(None) => Line::new(Mark::Done, name),
        Outcome::Done(Some(id)) => {
            Line::new(Mark::Done, name).with(Detail::Text(format!("`{id}`")))
        }
        Outcome::Left(why) => Line::new(Mark::Left, name).with(Detail::text(why.as_str())),
        Outcome::Failed(error) => {
            let error = identity::Report::new(error.as_ref());
            Line::new(Mark::Failed, name).with(Detail::Text(error.to_string()))
        }
    }
}

impl From<Action> for Mark {
    fn from(action: Action) -> Mark {
        match action {
            Action::Create => Mark::New,
            Action::Update => Mark::Change,
            Action::Replace => Mark::Replace,
            Action::Delete => Mark::Remove,
        }
    }
}
