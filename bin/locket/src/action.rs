//! The actions of a deploy: each [`Action`] in the [`Order`] a deploy runs them, and the [`Report`] of
//! how each ended ([`Outcome`]), which renders each outcome once, as it is recorded, and decides
//! which hosts are followed as failed and how the deploy ends.
//!
//! The order is the design's: the buckets; the declaration is signed, and sent to each host; and the
//! copy to the builder, whose machine may only then exist. A failed action stops no other.

use std::collections::BTreeSet;
use std::fmt;

use manifest::Account;
use schema::Name;
use schema::declaration::Declaration;
use schema::provider::{self, Change};

use crate::Exit;
use crate::line::Line;
use crate::plan::Plan;

/// An action of a deploy.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Action {
    /// Applies a change of a provider's plan, which is at this index of [`Plan::planned`].
    Apply(usize, Change),
    /// Signs the declaration.
    Sign,
    /// Declares the declaration to the operator's kernel, which then reaches each host it names.
    Declare,
    /// Sends the declaration to a host, for as long as making its machine takes where it never ran.
    Hand(Name),
    /// Copies to the builder the derivation of each build.
    Copy(Name),
}

/// How a deploy signs the declaration it moves the hosts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signing {
    /// It signs none: the hosts are moved to the running declaration.
    Running,
    /// It signs the plan's declaration.
    Signed,
}

/// The actions of a deploy, in the order they run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Order(Vec<Action>);

impl Order {
    /// Returns the order of a deploy of `plan` that moves the hosts to `moved`, which it signs
    /// as `signing` says. The declaration is sent to each host of `handed`.
    pub(crate) fn of(
        plan: &Plan,
        moved: &Declaration,
        signing: Signing,
        handed: &BTreeSet<Name>,
    ) -> Order {
        let changes = plan
            .planned
            .iter()
            .enumerate()
            .flat_map(|(index, planned)| {
                let changes = planned.changes().iter();
                changes.map(move |change| Action::Apply(index, change.clone()))
            });
        let mut actions: Vec<Action> = changes.collect();
        actions.extend_from_slice(match signing {
            Signing::Running => &[],
            Signing::Signed => &[Action::Sign, Action::Declare],
        });
        actions.extend(handed.iter().cloned().map(Action::Hand));
        actions.push(Action::Copy(moved.builder.host.clone()));
        Order(actions)
    }

    /// Returns the actions in order, grouped into the stages a deploy runs one after another: the
    /// sending of the declaration to the hosts is one stage, sent to them at once, and every other
    /// action is a stage of its own.
    pub(crate) fn stages(&self) -> impl Iterator<Item = &[Action]> {
        let hands = |action: &Action| matches!(action, Action::Hand(_));
        self.0.chunk_by(move |a, b| hands(a) && hands(b))
    }
}

/// How an action ended.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// It succeeded.
    Done,
    /// A provider applied a change in an account.
    Applied(Account, Change),
    /// The host did not accept the declaration sent to it.
    Unanswered(Unanswered),
    /// It failed.
    Failed(Failure),
}

impl Outcome {
    /// Returns the outcome of a change in the account `asked` that its provider answered with
    /// `answer`: applied, or failed because the provider returned an error or left the change.
    pub(crate) fn applied(
        asked: &Account,
        change: &Change,
        answer: schema::Result<provider::Outcome>,
    ) -> Outcome {
        let failed = |why| {
            Outcome::Failed(Failure::Unapplied {
                asked: asked.clone(),
                change: Box::new(change.clone()),
                why,
            })
        };
        match answer {
            Ok(provider::Outcome::Applied) => Outcome::Applied(asked.clone(), change.clone()),
            Ok(provider::Outcome::Left(reason)) => failed(Unapplied::Left(reason)),
            Err(error) => failed(Unapplied::Refused(error)),
        }
    }

    /// Returns whether the action failed.
    fn failed(&self) -> bool {
        matches!(self, Outcome::Failed(_))
    }
}

/// How a host that did not accept the declaration can still receive it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unanswered {
    /// It is a machine a person installs.
    Installed,
    /// It is a machine that a component makes, which never ran.
    Unmade,
    /// It is a machine that a component made, and another host hands it the declaration.
    Made,
}

/// Why an action failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// A provider did not apply a change in an account.
    Unapplied {
        /// The account.
        asked: Account,
        /// The change.
        change: Box<Change>,
        /// Why it was not applied.
        why: Unapplied,
    },
    /// The derivations could not be copied to a builder.
    Uncopied(Name, anyhow::Error),
}

/// Why a provider did not apply a change.
#[derive(Debug)]
pub(crate) enum Unapplied {
    /// It returned an error.
    Refused(schema::Error),
    /// It left the change, because the account changed since the plan.
    Left(String),
}

impl fmt::Display for Unapplied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unapplied::Refused(error) => write!(f, "{error}"),
            Unapplied::Left(reason) => f.write_str(reason),
        }
    }
}

/// How each action of a deploy ended, in the order each ended.
#[derive(Debug, Default)]
pub(crate) struct Report(Vec<(Action, Outcome)>);

impl Report {
    /// Records that `action` ended with `outcome`, and returns the lines that show it.
    pub(crate) fn record(&mut self, action: Action, outcome: Outcome) -> Vec<Line> {
        let lines = lines(&action, &outcome);
        self.0.push((action, outcome));
        lines
    }

    /// Returns each host that is followed as failed: each whose machine never ran.
    pub(crate) fn unmade(&self) -> BTreeSet<Name> {
        let unmade = self.0.iter().filter_map(|(action, outcome)| match action {
            Action::Hand(host) if matches!(outcome, Outcome::Unanswered(Unanswered::Unmade)) => {
                Some(host.clone())
            }
            _ => None,
        });
        unmade.collect()
    }

    /// Returns how the deploy ends, given how following the hosts ended, `followed`: failed if
    /// an action failed, and otherwise as following ended.
    pub(crate) fn exit(&self, followed: Exit) -> Exit {
        if self.0.iter().any(|(_, outcome)| outcome.failed()) {
            Exit::Failed
        } else {
            followed
        }
    }
}

/// Returns the line that shows `action` starting, for the declaration of `serial`, or `None` for
/// an action that shows only how it ended.
pub(crate) fn started(action: &Action, serial: u64) -> Option<Line> {
    Some(match action {
        Action::Sign => Line::status("Signing", format!("declaration (serial {serial})")),
        Action::Hand(host) => Line::status("Sending", format!("declaration to {host}")),
        Action::Copy(builder) => Line::status("Copying", format!("derivations to {builder}")),
        Action::Apply(..) | Action::Declare => return None,
    })
}

/// Returns the lines that show that `action` ended with `outcome`: a change's status, a warning
/// for a host that did not accept the declaration, with how it can still receive it, or an error
/// with help where there is any.
fn lines(action: &Action, outcome: &Outcome) -> Vec<Line> {
    match (action, outcome) {
        (_, Outcome::Applied(asked, change)) => {
            let resource = change.resource();
            let verb = match change {
                Change::Create(_) => "Created",
                Change::Update(_) => "Updated",
                Change::Replace(_) => "Replaced",
                Change::Delete(_) => "Deleted",
            };
            let subject = format!("{} {} in {asked}", resource.kind, resource.name);
            vec![Line::status(verb, subject)]
        }
        (Action::Hand(host), Outcome::Unanswered(unanswered)) => {
            let warning = Line::warning(format!("{host} did not accept the declaration"));
            let help = match unanswered {
                Unanswered::Installed => Some(format!(
                    "a person installs {host}: see `locket key credential {host}`"
                )),
                Unanswered::Unmade => Some(format!(
                    "the machine of {host} is not made yet: run `locket deploy` again once it is"
                )),
                Unanswered::Made => None,
            };
            std::iter::once(warning)
                .chain(help.map(Line::help))
                .collect()
        }
        (_, Outcome::Failed(failure)) => failed(failure),
        (_, Outcome::Done | Outcome::Unanswered(_)) => Vec::new(),
    }
}

/// Returns the lines that show `failure`: an error, and help where a person can do something.
fn failed(failure: &Failure) -> Vec<Line> {
    let again = || Line::help("run `locket deploy` again");
    match failure {
        Failure::Unapplied { asked, change, why } => {
            let verb = match change.as_ref() {
                Change::Create(_) => "create",
                Change::Update(_) => "update",
                Change::Replace(_) => "replace",
                Change::Delete(_) => "delete",
            };
            let resource = change.resource();
            let (kind, name) = (&resource.kind, &resource.name);
            let error = Line::error(format!("failed to {verb} {kind} {name} in {asked}: {why}"));
            match why {
                Unapplied::Left(_) => vec![error, again()],
                Unapplied::Refused(_) => vec![error],
            }
        }
        Failure::Uncopied(builder, error) => vec![Line::error(format!(
            "failed to copy derivations to {builder}: {error:#}"
        ))],
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use manifest::Account;
    use schema::Name;
    use schema::provider::{self, Change, Resource};
    use schema::test::{CLOUD, GUEST, LAPTOP};

    use super::{Action, Failure, Order, Outcome, Report, Signing, Unanswered};
    use crate::Exit;
    use crate::line::Line;
    use crate::plan::{Plan, Planned};

    /// Returns the account `name` of `vendor`.
    fn account(vendor: &'static str, name: &str) -> Account {
        Account {
            vendor: Name::from_static(vendor),
            name: name.to_owned(),
            settings: "{}".to_owned(),
        }
    }

    /// Returns the change that creates the resource `name` of `kind`.
    fn created(kind: &str, name: &str) -> Change {
        Change::Create(Resource {
            kind: kind.to_owned(),
            name: name.to_owned(),
            state: "{}".to_owned(),
        })
    }

    /// Returns the plan of the canonical declaration, with a bucket created in Google Cloud.
    fn plan() -> Plan {
        let planned = Planned {
            asked: account("google-cloud", "acme"),
            buckets: Vec::new(),
            plan: Ok(vec![created("bucket", "backup")]),
        };
        Plan {
            notes: Vec::new(),
            running: None,
            declaration: schema::test::declaration(),
            planned: vec![planned],
            unaccessed: Vec::new(),
        }
    }

    /// Returns the order of a deploy of [`plan`] that signs the declaration, without reserving
    /// its serial, and sends it to every host.
    fn order() -> Order {
        let plan = plan();
        let handed = BTreeSet::from([CLOUD, GUEST, LAPTOP]);
        Order::of(&plan, &plan.declaration, Signing::Signed, &handed)
    }

    /// Returns a failure, of the copy to `builder`.
    fn uncopied(builder: Name) -> Outcome {
        Outcome::Failed(Failure::Uncopied(builder, anyhow::anyhow!("unreachable")))
    }

    #[test]
    fn a_deploy_acts_in_the_designs_order() {
        let order = order();
        let expected = [
            Action::Apply(0, created("bucket", "backup")),
            Action::Sign,
            Action::Declare,
            Action::Hand(CLOUD),
            Action::Hand(GUEST),
            Action::Hand(LAPTOP),
            Action::Copy(GUEST),
        ];
        assert_eq!(order.0, expected);
        let stages: Vec<usize> = order.stages().map(<[Action]>::len).collect();
        assert_eq!(stages, [1, 1, 1, 3, 1]);
    }

    #[test]
    fn a_host_that_never_ran_is_followed_as_failed() {
        let mut report = Report::default();
        let quiet = [
            (CLOUD, Unanswered::Made),
            (GUEST, Unanswered::Unmade),
            (LAPTOP, Unanswered::Installed),
        ];
        for (host, unanswered) in quiet {
            report.record(Action::Hand(host), Outcome::Unanswered(unanswered));
        }
        assert_eq!(report.unmade(), BTreeSet::from([GUEST]));
        assert_eq!(report.exit(Exit::Converged), Exit::Converged);
    }

    #[test]
    fn a_failed_copy_fails_the_deploy_and_no_host() {
        let mut report = Report::default();
        report.record(Action::Declare, Outcome::Done);
        report.record(Action::Copy(GUEST), uncopied(GUEST));
        assert_eq!(report.unmade(), BTreeSet::new());
        assert_eq!(report.exit(Exit::Converged), Exit::Failed);
    }

    #[test]
    fn a_failed_change_fails_the_deploy_and_no_host() {
        let plan = plan();
        let mut report = Report::default();
        let change = plan.planned[0].changes()[0].clone();
        let refused = Err(schema::Error::Reject("quota exceeded".to_owned()));
        let asked = account("google-cloud", "acme");
        let failed = Outcome::applied(&asked, &change, refused);
        report.record(Action::Apply(0, change), failed);
        assert_eq!(report.exit(Exit::Converged), Exit::Failed);
        assert_eq!(report.unmade(), BTreeSet::new());
    }

    #[test]
    fn a_change_the_provider_left_fails_with_help_to_deploy_again() {
        let acme = account("google-cloud", "acme");
        let created = created("bucket", "backup");
        let reason = "the account changed since the plan was approved".to_owned();
        let left = Outcome::applied(&acme, &created, Ok(provider::Outcome::Left(reason)));
        let lines = Report::default().record(Action::Apply(0, created), left);
        let expected = [
            Line::error(
                "failed to create bucket backup in google-cloud acme: the account changed since the \
                 plan was approved",
            ),
            Line::help("run `locket deploy` again"),
        ];
        assert_eq!(lines, expected);
    }
}
