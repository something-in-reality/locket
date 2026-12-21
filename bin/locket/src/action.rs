//! The actions of a deploy: each [`Action`] in the [`Order`] a deploy runs them, with what each
//! needs of the earlier ones; whether each runs, given how those ended ([`Step::decide`]); and
//! the [`Report`] of how each ended ([`Outcome`]), which renders each outcome once, as it is
//! recorded, and decides which hosts are followed as failed and how the deploy ends.
//!
//! The order is the design's: the machines, the buckets, the records and the accounts; the
//! declaration is signed, published where the database answered, and sent to each host; each
//! late zone; the copies to the builders; the publish, if it did not happen before; and each
//! guest's second sending. A failed action stops only the actions that need it.

use std::collections::BTreeSet;
use std::fmt;

use manifest::Account;
use schema::Name;
use schema::declaration::{Declaration, Platform};
use schema::provider::{self, Change};

use crate::Exit;
use crate::line::Line;
use crate::plan::{self, Configured, Late, Plan};

/// An action of a deploy.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Action {
    /// Builds the image of a platform, which is sent with each change that creates a machine of
    /// it.
    Image(Platform),
    /// Creates or replaces the machine of a host: a change of a machine provider's plan.
    Create(Name),
    /// Applies any other change of a provider's plan, which is at this index of
    /// [`Plan::planned`].
    Apply(usize, Change),
    /// Signs the declaration.
    Sign,
    /// Publishes the declaration before it is sent, with the running declaration's primary,
    /// which reserves its serial.
    Reserve,
    /// Declares the declaration to the operator's kernel, which then reaches each host it names.
    Declare,
    /// Sends the declaration to a host.
    Hand(Name),
    /// Plans a zone once the hosts have the declaration, and applies what was consented.
    Late(Late),
    /// Copies to a builder the derivations it builds.
    Copy(Name),
    /// Publishes the declaration once it is copied to the builders, unless the database
    /// contains it.
    Publish,
    /// Sends the declaration again to a guest that did not accept it, for as long as its Mac
    /// takes to create it once it switches to the published declaration.
    Rehand(Name),
}

/// What an action needs of an earlier one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Need {
    /// That it succeeded. The action is stopped if it failed or was stopped.
    Success(Action),
    /// That its host did not accept the declaration. The action is skipped if it did.
    Unanswered(Action),
}

/// An action of a deploy and what it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    /// The action.
    pub(crate) action: Action,
    /// What it needs of earlier actions.
    pub(crate) needs: Vec<Need>,
}

/// Whether an action runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// It runs.
    Run,
    /// It does not run, because an action it needs failed or was stopped, and counts as failed.
    Stop,
    /// It is not needed.
    Skip,
}

impl Step {
    /// Returns the step of `action`, which needs each of `needs`.
    fn new(action: Action, needs: impl IntoIterator<Item = Need>) -> Step {
        Step {
            action,
            needs: needs.into_iter().collect(),
        }
    }

    /// Returns whether the action runs, given how the actions in `report` ended: it is skipped
    /// if a host it needs not to have accepted the declaration did, and otherwise stopped if an
    /// action it needs to succeed failed or was stopped.
    pub(crate) fn decide(&self, report: &Report) -> Decision {
        let failed = |need: &Need| matches!(need, Need::Success(action) if report.failed(action));
        let answered =
            |need: &Need| matches!(need, Need::Unanswered(action) if !report.unanswered(action));
        if self.needs.iter().any(answered) {
            Decision::Skip
        } else if self.needs.iter().any(failed) {
            Decision::Stop
        } else {
            Decision::Run
        }
    }
}

/// How a deploy signs the declaration it moves the hosts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signing {
    /// It signs none: the hosts are moved to the running declaration.
    Running,
    /// It signs the plan's declaration, and publishes it once it is copied to the builders.
    Signed,
    /// It signs the plan's declaration and publishes it before it is sent, with the running
    /// declaration's primary, which reserves its serial.
    Reserved,
}

/// The actions of a deploy, in the order they run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Order(Vec<Step>);

impl Order {
    /// Returns the order of a deploy of `plan` that moves the hosts to `moved`, which it signs
    /// as `signing` says. The declaration is sent to each host of `handed`, and again to each of
    /// those in `guests` that did not accept it.
    ///
    /// A host whose machine the plan creates needs it: the machine needs its platform's image,
    /// and sending the host the declaration or copying to it needs the machine. The publish
    /// after the copies, and each guest's second sending, need every copy.
    pub(crate) fn of(
        plan: &Plan,
        moved: &Declaration,
        signing: Signing,
        handed: &BTreeSet<Name>,
        guests: &BTreeSet<Name>,
    ) -> Order {
        let creates = plan.creates();
        let image = |change: &Change| plan.image(change).map(Action::Image).map(Need::Success);
        let images: BTreeSet<Platform> = (creates.values())
            .filter_map(|(_, _, change)| plan.image(change))
            .collect();
        let mut steps: Vec<Step> = (images.into_iter())
            .map(|platform| Step::new(Action::Image(platform), []))
            .collect();
        for (index, planned) in plan.planned.iter().enumerate() {
            for change in planned.changes() {
                let created = match planned.configured {
                    Configured::Machines(_) => plan::created(change),
                    _ => None,
                };
                steps.push(match created {
                    Some(host) => Step::new(Action::Create(host), image(change)),
                    None => Step::new(Action::Apply(index, change.clone()), []),
                });
            }
        }
        let signed: &[Action] = match signing {
            Signing::Running => &[],
            Signing::Signed => &[Action::Sign, Action::Declare],
            Signing::Reserved => &[Action::Sign, Action::Reserve, Action::Declare],
        };
        steps.extend(signed.iter().map(|action| Step::new(action.clone(), [])));
        let created = |host: &Name| {
            let created = creates
                .contains_key(host)
                .then(|| Action::Create(host.clone()));
            created.map(Need::Success)
        };
        let hands = handed
            .iter()
            .map(|host| Step::new(Action::Hand(host.clone()), created(host)));
        steps.extend(hands);
        let late = plan.late.iter().map(|late| Action::Late(late.clone()));
        steps.extend(late.map(|action| Step::new(action, [])));
        let builders: Vec<&Name> = (moved.builders.iter())
            .map(|builder| &builder.host)
            .filter(|builder| moved.builds(builder).next().is_some())
            .collect();
        let copies = builders.iter().map(|builder| {
            let copy = Action::Copy((*builder).clone());
            Step::new(copy, created(builder))
        });
        steps.extend(copies);
        let copied =
            || (builders.iter()).map(|builder| Need::Success(Action::Copy((*builder).clone())));
        if signing != Signing::Reserved {
            steps.push(Step::new(Action::Publish, copied()));
        }
        for guest in handed.intersection(guests) {
            let first = Need::Unanswered(Action::Hand(guest.clone()));
            steps.push(Step::new(
                Action::Rehand(guest.clone()),
                copied().chain([first]),
            ));
        }
        Order(steps)
    }

    /// Returns the steps in order, grouped into the stages a deploy runs one after another: each
    /// sending of the declaration to several hosts is one stage, sent to them at once, and every
    /// other action is a stage of its own.
    pub(crate) fn stages(&self) -> impl Iterator<Item = &[Step]> {
        self.0.chunk_by(|a, b| {
            matches!(
                (&a.action, &b.action),
                (Action::Hand(_), Action::Hand(_)) | (Action::Rehand(_), Action::Rehand(_))
            )
        })
    }
}

/// How an action ended.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// It succeeded.
    Done,
    /// A provider applied a change in an account.
    Applied(Account, Change),
    /// The declaration of this serial was published.
    Published(u64),
    /// The host did not accept the declaration sent to it.
    Unanswered(Unanswered),
    /// It failed.
    Failed(Failure),
    /// It did not run, because an action it needs failed or was stopped.
    Stopped,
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
                change: change.clone(),
                why,
            })
        };
        match answer {
            Ok(provider::Outcome::Applied) => Outcome::Applied(asked.clone(), change.clone()),
            Ok(provider::Outcome::Left(reason)) => failed(Unapplied::Left(reason)),
            Err(error) => failed(Unapplied::Refused(error)),
        }
    }

    /// Returns whether the action failed or was stopped.
    fn failed(&self) -> bool {
        matches!(self, Outcome::Failed(_) | Outcome::Stopped)
    }
}

/// How a host that did not accept the declaration can still receive it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unanswered {
    /// It is a guest of this Mac, which creates it when it switches.
    Guest(Name),
    /// It is a machine a person installs.
    Installed,
    /// It is a provider's machine, and reads the declaration once it is published.
    Provided,
}

/// Why an action failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The image of a platform did not build.
    Image(Platform, anyhow::Error),
    /// The machine of a host has no image or credential to create it from.
    Unprovisioned(Name),
    /// A provider did not apply a change in an account.
    Unapplied {
        /// The account.
        asked: Account,
        /// The change.
        change: Change,
        /// Why it was not applied.
        why: Unapplied,
    },
    /// The records of a late zone could not be computed from the addresses known.
    Records(manifest::Error),
    /// A late zone's provider returned an error instead of its plan.
    Unplanned(Account, schema::Error),
    /// A late zone's plan has changes the person did not consent to, which are refused.
    Unconsented(Account, Vec<Change>),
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

    /// Returns whether `action` failed or was stopped.
    pub(crate) fn failed(&self, action: &Action) -> bool {
        (self.0.iter()).any(|(ended, outcome)| ended == action && outcome.failed())
    }

    /// Returns whether `action` sent the declaration to a host that did not accept it.
    pub(crate) fn unanswered(&self, action: &Action) -> bool {
        let unanswered = |outcome: &Outcome| matches!(outcome, Outcome::Unanswered(_));
        (self.0.iter()).any(|(ended, outcome)| ended == action && unanswered(outcome))
    }

    /// Returns each host that is followed as failed: each whose machine was not created, and
    /// each guest that was to be sent the declaration again and did not accept it.
    pub(crate) fn uncreated(&self) -> BTreeSet<Name> {
        let uncreated = self.0.iter().filter_map(|(action, outcome)| match action {
            Action::Create(host) | Action::Rehand(host)
                if outcome.failed() || matches!(outcome, Outcome::Unanswered(_)) =>
            {
                Some(host.clone())
            }
            _ => None,
        });
        uncreated.collect()
    }

    /// Returns how the deploy ends, given how following the hosts ended, `followed`: failed if
    /// an action failed or was stopped, and otherwise as following ended.
    pub(crate) fn exit(&self, followed: Exit) -> Exit {
        if self.0.iter().any(|(_, outcome)| outcome.failed()) {
            Exit::Failed
        } else {
            followed
        }
    }
}

/// Returns the line that shows `action` starting, for the declaration of `serial`, or `None` for
/// an action that shows only how it ended: a change, and a publish, which may find the
/// declaration published.
pub(crate) fn started(action: &Action, serial: u64) -> Option<Line> {
    Some(match action {
        Action::Image(platform) => Line::status("Building", format!("image for {platform}")),
        Action::Sign => Line::status("Signing", format!("declaration (serial {serial})")),
        Action::Hand(host) | Action::Rehand(host) => {
            Line::status("Sending", format!("declaration to {host}"))
        }
        Action::Late(late) => Line::status("Planning", late.asked.to_string()),
        Action::Copy(builder) => Line::status("Copying", format!("derivations to {builder}")),
        Action::Create(_)
        | Action::Apply(..)
        | Action::Reserve
        | Action::Declare
        | Action::Publish => return None,
    })
}

/// Returns the lines that show that `action` ended with `outcome`: a change's status, a warning
/// for a host that did not accept the declaration, with how it can still receive it, or an error
/// with help where there is any. A guest that did not accept the declaration the first time
/// shows nothing, as it is sent it again; an action that was stopped shows nothing, as the
/// failure that stopped it was shown.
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
        (_, Outcome::Published(serial)) => vec![Line::status(
            "Published",
            format!("declaration (serial {serial})"),
        )],
        (Action::Hand(_), Outcome::Unanswered(Unanswered::Guest(_))) => Vec::new(),
        (Action::Hand(host) | Action::Rehand(host), Outcome::Unanswered(unanswered)) => {
            let warning = Line::warning(format!("{host} did not accept the declaration"));
            let help = match unanswered {
                Unanswered::Guest(mac) => Some(format!(
                    "{host} is a guest of {mac}, created when {mac} switches"
                )),
                Unanswered::Installed => Some(format!(
                    "a person installs {host}: see `locket key credential {host}`"
                )),
                Unanswered::Provided => None,
            };
            std::iter::once(warning)
                .chain(help.map(Line::help))
                .collect()
        }
        (_, Outcome::Failed(failure)) => failed(failure),
        (_, Outcome::Done | Outcome::Unanswered(_) | Outcome::Stopped) => Vec::new(),
    }
}

/// Returns the lines that show `failure`: an error, and help where a person can do something.
fn failed(failure: &Failure) -> Vec<Line> {
    let again = || Line::help("run `locket deploy` again");
    match failure {
        Failure::Image(platform, error) => vec![Line::error(format!(
            "failed to build image for {platform}: {error:#}"
        ))],
        Failure::Unprovisioned(host) => vec![Line::error(format!(
            "failed to create the machine of {host}: no image or credential for it"
        ))],
        Failure::Unapplied { asked, change, why } => {
            let verb = match change {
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
        Failure::Records(error) => vec![Line::error(format!(
            "failed to configure DNS records: {error}"
        ))],
        Failure::Unplanned(asked, error) => {
            vec![Line::error(format!("failed to plan {asked}: {error}"))]
        }
        Failure::Unconsented(asked, changes) => {
            let refused = changes.iter().map(|change| {
                let resource = change.resource();
                Line::error(format!(
                    "refused to change {} {} in {asked}: the change was not approved",
                    resource.kind, resource.name
                ))
            });
            refused.chain([again()]).collect()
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
    use schema::declaration::Platform;
    use schema::provider::{self, Change, Resource};
    use schema::test::{CLOUD, GUEST, LAPTOP};

    use super::{Action, Decision, Failure, Order, Outcome, Report, Signing, Step, Unanswered};
    use crate::Exit;
    use crate::line::Line;
    use crate::plan::{Configured, Late, Plan, Planned};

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

    /// Returns the plan of the canonical declaration, with `guest`'s machine created in Google
    /// Cloud, a bucket and a record created, a change of the GitHub owner, and the zone
    /// `example.org` asked late.
    fn plan() -> Plan {
        let planned = |asked, configured, change| Planned {
            asked,
            configured,
            plan: Ok(vec![change]),
        };
        let acme = account("google-cloud", "acme");
        let zone = account("cloudflare", "example.org");
        Plan {
            notes: Vec::new(),
            running: None,
            declaration: schema::test::declaration(),
            planned: vec![
                planned(
                    acme.clone(),
                    Configured::Machines(Vec::new()),
                    created("machine", "guest"),
                ),
                planned(
                    acme,
                    Configured::Buckets(Vec::new()),
                    created("bucket", "backup"),
                ),
                planned(
                    zone.clone(),
                    Configured::Records(Vec::new()),
                    created("record", "www.example.org A"),
                ),
                planned(
                    account("github", "owner"),
                    Configured::Account,
                    created("repository", "site"),
                ),
            ],
            late: vec![Late {
                asked: zone,
                consented: BTreeSet::new(),
            }],
            unaccessed: Vec::new(),
            unlisted: Vec::new(),
        }
    }

    /// Returns the order of a deploy of [`plan`] that signs the declaration, without reserving
    /// its serial, and sends it to every host, with `cloud` a guest.
    fn order() -> Order {
        let plan = plan();
        let handed = BTreeSet::from([CLOUD, GUEST, LAPTOP]);
        let guests = BTreeSet::from([CLOUD]);
        Order::of(&plan, &plan.declaration, Signing::Signed, &handed, &guests)
    }

    /// Returns the step of `action` in `order`.
    fn step<'o>(order: &'o Order, action: &Action) -> &'o Step {
        let step = order.0.iter().find(|step| step.action == *action);
        step.expect("an action of the order")
    }

    /// Returns what `order` decides for each of `actions`, given `report`.
    fn decided<const N: usize>(
        order: &Order,
        report: &Report,
        actions: [Action; N],
    ) -> [Decision; N] {
        actions.map(|action| step(order, &action).decide(report))
    }

    /// Returns a failure, of the copy to `builder`.
    fn uncopied(builder: Name) -> Outcome {
        Outcome::Failed(Failure::Uncopied(builder, anyhow::anyhow!("unreachable")))
    }

    #[test]
    fn a_deploy_acts_in_the_designs_order() {
        let order = order();
        let actions: Vec<Action> = order.0.iter().map(|step| step.action.clone()).collect();
        let plan = plan();
        let apply = |index: usize| Action::Apply(index, plan.planned[index].changes()[0].clone());
        let expected = [
            Action::Image(Platform::Aarch64Linux),
            Action::Create(GUEST),
            apply(1),
            apply(2),
            apply(3),
            Action::Sign,
            Action::Declare,
            Action::Hand(CLOUD),
            Action::Hand(GUEST),
            Action::Hand(LAPTOP),
            Action::Late(plan.late[0].clone()),
            Action::Copy(GUEST),
            Action::Copy(LAPTOP),
            Action::Publish,
            Action::Rehand(CLOUD),
        ];
        assert_eq!(actions, expected);
        let stages: Vec<usize> = order.stages().map(<[Step]>::len).collect();
        assert_eq!(stages, [1, 1, 1, 1, 1, 1, 1, 3, 1, 1, 1, 1, 1]);
    }

    #[test]
    fn a_reserved_serial_is_published_before_the_hosts_are_sent_the_declaration() {
        let plan = plan();
        let handed = BTreeSet::from([GUEST]);
        let reserved = Order::of(
            &plan,
            &plan.declaration,
            Signing::Reserved,
            &handed,
            &handed,
        );
        let signed: Vec<&Action> = (reserved.0.iter().map(|step| &step.action))
            .filter(|action| matches!(action, Action::Sign | Action::Reserve | Action::Declare))
            .collect();
        assert_eq!(signed, [&Action::Sign, &Action::Reserve, &Action::Declare]);
        assert!(!reserved.0.iter().any(|step| step.action == Action::Publish));
        let unsigned = Order::of(&plan, &plan.declaration, Signing::Running, &handed, &handed);
        let published: Vec<&Action> = (unsigned.0.iter().map(|step| &step.action))
            .filter(|action| matches!(action, Action::Sign | Action::Reserve | Action::Publish))
            .collect();
        assert_eq!(published, [&Action::Publish]);
    }

    #[test]
    fn a_failed_image_stops_each_machine_created_from_it() {
        let order = order();
        let mut report = Report::default();
        let failed = Failure::Image(Platform::Aarch64Linux, anyhow::anyhow!("no builder"));
        report.record(
            Action::Image(Platform::Aarch64Linux),
            Outcome::Failed(failed),
        );
        let ran = decided(&order, &report, [Action::Create(GUEST), Action::Sign]);
        assert_eq!(ran, [Decision::Stop, Decision::Run]);
    }

    #[test]
    fn a_host_whose_machine_was_not_created_is_neither_sent_the_declaration_nor_copied_to() {
        let order = order();
        let mut report = Report::default();
        report.record(
            Action::Create(GUEST),
            Outcome::Failed(Failure::Unprovisioned(GUEST)),
        );
        let actions = [
            Action::Hand(GUEST),
            Action::Copy(GUEST),
            Action::Hand(LAPTOP),
            Action::Copy(LAPTOP),
        ];
        let ran = decided(&order, &report, actions);
        let expected = [Decision::Stop, Decision::Stop, Decision::Run, Decision::Run];
        assert_eq!(ran, expected);
        report.record(Action::Copy(GUEST), Outcome::Stopped);
        let after = [Action::Publish, Action::Rehand(CLOUD)];
        report.record(
            Action::Hand(CLOUD),
            Outcome::Unanswered(Unanswered::Provided),
        );
        assert_eq!(decided(&order, &report, after), [Decision::Stop; 2]);
        assert_eq!(report.uncreated(), BTreeSet::from([GUEST]));
    }

    #[test]
    fn a_failed_copy_stops_the_publish_and_the_guests_second_sending_and_fails_the_deploy() {
        let order = order();
        let mut accepted = Report::default();
        accepted.record(Action::Hand(CLOUD), Outcome::Done);
        accepted.record(Action::Copy(LAPTOP), uncopied(LAPTOP));
        let rehand = [Action::Rehand(CLOUD)];
        assert_eq!(decided(&order, &accepted, rehand), [Decision::Skip]);
        assert_eq!(accepted.uncreated(), BTreeSet::new());
        let mut report = Report::default();
        let guest = Unanswered::Guest(LAPTOP);
        report.record(Action::Hand(CLOUD), Outcome::Unanswered(guest));
        report.record(Action::Copy(GUEST), Outcome::Done);
        report.record(Action::Copy(LAPTOP), uncopied(LAPTOP));
        let after = [Action::Publish, Action::Rehand(CLOUD)];
        assert_eq!(decided(&order, &report, after), [Decision::Stop; 2]);
        report.record(Action::Publish, Outcome::Stopped);
        report.record(Action::Rehand(CLOUD), Outcome::Stopped);
        assert_eq!(report.uncreated(), BTreeSet::from([CLOUD]));
        assert_eq!(report.exit(Exit::Converged), Exit::Failed);
    }

    #[test]
    fn a_guest_is_sent_the_declaration_again_only_if_it_did_not_accept_it() {
        let order = order();
        let mut accepted = Report::default();
        accepted.record(Action::Hand(CLOUD), Outcome::Done);
        let mut unanswered = Report::default();
        let guest = Unanswered::Guest(LAPTOP);
        unanswered.record(Action::Hand(CLOUD), Outcome::Unanswered(guest.clone()));
        let rehand = [Action::Rehand(CLOUD)];
        assert_eq!(decided(&order, &accepted, rehand.clone()), [Decision::Skip]);
        assert_eq!(decided(&order, &unanswered, rehand), [Decision::Run]);
        unanswered.record(Action::Rehand(CLOUD), Outcome::Unanswered(guest));
        assert_eq!(unanswered.uncreated(), BTreeSet::from([CLOUD]));
        assert_eq!(accepted.uncreated(), BTreeSet::new());
        assert_eq!(unanswered.exit(Exit::Unfinished), Exit::Unfinished);
    }

    #[test]
    fn a_failed_change_stops_nothing_else_and_fails_the_deploy() {
        let order = order();
        let plan = plan();
        let mut report = Report::default();
        let change = plan.planned[1].changes()[0].clone();
        let refused = Err(schema::Error::Reject("quota exceeded".to_owned()));
        let asked = account("google-cloud", "acme");
        let failed = Outcome::applied(&asked, &change, refused);
        report.record(Action::Apply(1, change), failed);
        let later: Vec<Decision> = (order.0.iter().map(|step| step.decide(&report))).collect();
        assert!(!later.contains(&Decision::Stop), "{later:?}");
        assert_eq!(report.exit(Exit::Converged), Exit::Failed);
        assert_eq!(report.uncreated(), BTreeSet::new());
    }

    #[test]
    fn a_change_the_provider_left_fails_with_help_to_deploy_again() {
        let zone = account("cloudflare", "example.org");
        let created = created("record", "www.example.org A");
        let reason = "the account changed since the plan was approved".to_owned();
        let left = Outcome::applied(&zone, &created, Ok(provider::Outcome::Left(reason)));
        let lines = Report::default().record(Action::Apply(0, created), left);
        let expected = [
            Line::error(
                "failed to create record www.example.org A in cloudflare example.org: the account \
                 changed since the plan was approved",
            ),
            Line::help("run `locket deploy` again"),
        ];
        assert_eq!(lines, expected);
    }

    #[test]
    fn a_guest_that_did_not_accept_the_declaration_is_shown_once_it_is_sent_it_again() {
        let mut report = Report::default();
        let guest = || Outcome::Unanswered(Unanswered::Guest(LAPTOP));
        assert_eq!(report.record(Action::Hand(CLOUD), guest()), []);
        let shown = report.record(Action::Rehand(CLOUD), guest());
        let expected = [
            Line::warning("cloud did not accept the declaration"),
            Line::help("cloud is a guest of laptop, created when laptop switches"),
        ];
        assert_eq!(shown, expected);
    }
}
