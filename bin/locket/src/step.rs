//! The actions a deploy performs after showing its plan. Each [`Step`] is a pure function of the
//! [`Plan`], the state the deploy [`Observed`] and the person's [`Consent`], and lists the steps
//! that must succeed before it runs.
//!
//! [`steps`] computes the steps; [`next`] returns the next step to run, given the result of each
//! step already run; and [`exit`] returns how the deploy ends. A step runs only if every step it
//! needs succeeded, so a failure stops only the steps that depend on it. Each change in a
//! provider's plan is a separate step. Running [`Step::Records`] recomputes the plan's records,
//! and running [`Step::Machines`] computes the plan of an account that was waiting for its host,
//! so the steps are recomputed after each step runs. A late plan is applied only if it performs
//! exactly what was consented to ([`consented`]).

use std::collections::{BTreeMap, BTreeSet};

use manifest::Account;
use schema::Name;
use schema::declaration::{Declaration, Platform};
use schema::provider::{Change, machine};

use crate::Exit;
use crate::deploy::{Consent, Observed};
use crate::plan::{Plan, Planned};

/// One action a deploy performs after showing its plan.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Step {
    /// Asks the person the question at the terminal.
    Ask(String),
    /// Installs the host on this Mac.
    BringIn(Name),
    /// Builds the locket's image for the platform, the file a provider creates machines from.
    Image(Platform),
    /// Has the account's provider apply the change from its plan of the machines.
    Machine(Account, Change),
    /// Requests the machine plan from the provider of an account that was waiting for its host,
    /// after the host receives the declaration. The result becomes the plan's machines for that
    /// account, if it performs only what was consented to.
    Machines(Account),
    /// Has the account's provider apply the change from its plan of the buckets.
    Bucket(Account, Change),
    /// Computes the hostnames' records from the observed addresses, and requests each zone's
    /// provider's plan for them. The result becomes the plan's records, with none pending.
    Records,
    /// Has the zone's provider apply the change from its plan of the records, after no hostname
    /// is pending.
    Record(Account, Change),
    /// Has the account's provider apply the change from its plan of the account.
    Account(Account, Change),
    /// Signs the declaration and stores it in the operator's kernel.
    Sign,
    /// Sends the signed declaration to the host.
    Hand(Name),
    /// Copies to the builder the derivations it builds that are missing from its store.
    Copy(Name),
    /// Publishes the declaration on the log.
    Publish,
    /// Follows the hosts until they run the declaration.
    Follow,
}

/// Returns the steps of the deploy of `plan`, given the `observed` state and the person's
/// `consent`, in preferred order. Each step comes with the steps that must succeed before it.
///
/// The deploy signs the plan's declaration if it differs from the running declaration, or if an
/// attempt at the running declaration was rejected. It brings the hosts to that declaration,
/// otherwise to the running one. Each change in each provider's plan is one step. A host
/// receives the declaration if its serial is behind, or if one of its hostnames is pending and no
/// change creates its machine; the host's response contains the addresses the records are
/// computed from. Each record change needs [`Step::Records`] if that step exists, so no record
/// changes while a hostname is pending. An account waiting for its host is asked for its plan
/// after the host receives the declaration, and a host whose machine that account declares
/// receives the declaration only after that.
pub(crate) fn steps(
    plan: &Plan,
    observed: &Observed,
    consent: Consent,
) -> Vec<(Step, BTreeSet<Step>)> {
    if consent == Consent::Diff || plan.failed() {
        return Vec::new();
    }
    let signs = plan.declares() || observed.rejected;
    let declaration = match &observed.running {
        Some(running) if !signs => &running.declaration,
        _ => &plan.declaration,
    };
    let makes = plan.makes();
    let machine =
        |(asked, change): (&Account, &Change)| Step::Machine(asked.clone(), change.clone());
    let mut steps: Vec<(Step, BTreeSet<Step>)> = Vec::new();
    if consent == Consent::Ask && (plan.changes() || observed.rejected) {
        steps.push((Step::Ask(plan.question()), BTreeSet::new()));
    }
    if let Some(host) = &plan.bring_in {
        steps.push((Step::BringIn(host.clone()), BTreeSet::new()));
    }
    let images: BTreeSet<Platform> = (changes(&plan.machines))
        .filter_map(|(_, change)| plan.image(change))
        .collect();
    steps.extend(
        images
            .into_iter()
            .map(|platform| (Step::Image(platform), BTreeSet::new())),
    );
    for made in changes(&plan.machines) {
        let image = plan.image(made.1).map(Step::Image);
        steps.push((machine(made), image.into_iter().collect()));
    }
    for awaiting in &plan.awaiting {
        let needs = BTreeSet::from([Step::Hand(awaiting.host.clone())]);
        steps.push((Step::Machines(awaiting.asked.clone()), needs));
    }
    steps.extend(each(&plan.buckets, Step::Bucket, &BTreeSet::new()));
    if !plan.pending.is_empty() {
        let awaited = plan
            .pending
            .iter()
            .map(|pending| match makes.get(&pending.host) {
                Some(&made) => machine(made),
                None => Step::Hand(pending.host.clone()),
            });
        steps.push((Step::Records, awaited.collect()));
    }
    let planned = BTreeSet::from([Step::Records]);
    steps.extend(each(&plan.records, Step::Record, &planned));
    steps.extend(each(&plan.accounts, Step::Account, &BTreeSet::new()));
    if signs {
        steps.push((Step::Sign, BTreeSet::new()));
    }
    let unmade = (plan.pending.iter())
        .map(|pending| &pending.host)
        .filter(|host| !makes.contains_key(*host));
    let handed: BTreeSet<Name> = behind(declaration, &observed.serials)
        .chain(unmade.cloned())
        .collect();
    for host in handed {
        let made = makes.get(&host).map(|&made| machine(made));
        let awaited = plan
            .awaits(&host)
            .map(|awaiting| Step::Machines(awaiting.asked.clone()));
        let needs = [
            Some(Step::Sign),
            made,
            awaited,
            Some(Step::BringIn(host.clone())),
        ];
        steps.push((Step::Hand(host), needs.into_iter().flatten().collect()));
    }
    let builders = (declaration.builders.iter())
        .filter(|builder| declaration.builds(builder).next().is_some());
    let mut copies = BTreeSet::new();
    for builder in builders {
        let copy = Step::Copy(builder.clone());
        steps.push((copy.clone(), BTreeSet::from([Step::Hand(builder.clone())])));
        copies.insert(copy);
    }
    let published = observed
        .running
        .as_ref()
        .is_some_and(|running| running.published);
    if signs || !published {
        let needs = copies.iter().cloned().chain([Step::Sign]);
        steps.push((Step::Publish, needs.collect()));
    }
    let needs = copies.into_iter().chain([Step::Publish]);
    steps.push((Step::Follow, needs.collect()));
    let stated: BTreeSet<Step> = steps.iter().map(|(step, _)| step.clone()).collect();
    for (_, needs) in &mut steps {
        needs.retain(|need| stated.contains(need));
    }
    steps
}

/// The reason the late plan of an account that was waiting for its host is not applied: it
/// changes something the person did not consent to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Late {
    /// The plan contains a change other than creating a machine declared for the account.
    #[error("plan includes changes that were not approved; run `locket deploy` again")]
    Unconsented(Vec<Change>),
}

/// Checks that `plan`, the late plan of an account that was waiting for its host, performs only
/// what was consented to: creating machines in `stated`, the machines declared for the account,
/// and no other change.
///
/// # Errors
///
/// Returns [`Late::Unconsented`] with each change that does not create a machine in `stated`.
pub(crate) fn consented(stated: &[machine::Machine], plan: &[Change]) -> Result<(), Late> {
    let consented = |change: &&Change| match change {
        Change::Create(made) => stated.iter().any(|machine| machine.host == made.name),
        Change::Update(_) | Change::Replace(_) | Change::Delete(_) => false,
    };
    let unconsented: Vec<Change> = plan
        .iter()
        .filter(|change| !consented(change))
        .cloned()
        .collect();
    if unconsented.is_empty() {
        Ok(())
    } else {
        Err(Late::Unconsented(unconsented))
    }
}

/// Returns each change in each of `plans`, with its account, in the order of the plans.
fn changes<S>(plans: &[Planned<S>]) -> impl Iterator<Item = (&Account, &Change)> {
    plans.iter().flat_map(|planned| {
        let changes = planned.plan.as_deref().unwrap_or_default();
        changes.iter().map(move |change| (&planned.asked, change))
    })
}

/// Returns the step built by `step` for each change in each of `plans`, each needing `needs`.
fn each<S>(
    plans: &[Planned<S>],
    step: fn(Account, Change) -> Step,
    needs: &BTreeSet<Step>,
) -> impl Iterator<Item = (Step, BTreeSet<Step>)> {
    let step = move |(asked, change): (&Account, &Change)| step(asked.clone(), change.clone());
    changes(plans).map(move |change| (step(change), needs.clone()))
}

/// Returns the hosts of `declaration` that have not reported in `kept` a stored serial that the
/// declaration does not supersede.
fn behind<'d>(
    declaration: &'d Declaration,
    kept: &'d BTreeMap<Name, Option<u64>>,
) -> impl Iterator<Item = Name> + 'd {
    let current = |host: &Name| !declaration.supersedes(kept.get(host).copied().flatten());
    let hosts = declaration.hosts.keys();
    hosts.filter(move |host| !current(host)).cloned()
}

/// Returns the next step to run from `steps`, given in `made` whether each step already run
/// succeeded. This is the first step not yet run whose needs all succeeded. Returns `None` once
/// every step has run or depends on a step that failed.
pub(crate) fn next<'s>(
    steps: &'s [(Step, BTreeSet<Step>)],
    made: &BTreeMap<Step, bool>,
) -> Option<&'s Step> {
    let ready = |needs: &BTreeSet<Step>| needs.iter().all(|need| made.get(need) == Some(&true));
    let taken = steps
        .iter()
        .find(|(step, needs)| !made.contains_key(step) && ready(needs));
    taken.map(|(step, _)| step)
}

/// Returns how the deploy of `plan` ends, given the most recently computed `steps`, whether each
/// step run succeeded (`made`), and how following the hosts ended. Returns [`Exit::Failed`] if a
/// provider returned no plan, a step that ran failed, or a step in `steps` did not run.
/// Otherwise returns the result of following the hosts, or [`Exit::Converged`] if nothing was
/// followed.
pub(crate) fn exit(
    steps: &[(Step, BTreeSet<Step>)],
    made: &BTreeMap<Step, bool>,
    plan: &Plan,
    followed: Option<Exit>,
) -> Exit {
    let unmade = made.values().any(|made| !made);
    let untaken = steps.iter().any(|(step, _)| !made.contains_key(step));
    if plan.failed() || unmade || untaken {
        Exit::Failed
    } else {
        followed.unwrap_or(Exit::Converged)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use manifest::{Account, At, Pending};
    use schema::Name;
    use schema::declaration::{Declaration, Platform, Signed};
    use schema::provider::{Change, Resource, machine};
    use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, LOCKET};

    use super::Step::{
        Account as Accounted, Ask, Bucket, Copy, Follow, Hand, Image, Machine, Machines, Publish,
        Record, Records, Sign,
    };
    use super::{Late, Step, consented, exit, next, steps};
    use crate::Exit;
    use crate::deploy::{Consent, Observed};
    use crate::operator::Running;
    use crate::plan::{Awaiting, Plan, Planned};

    /// The account of `provider` named `name`.
    fn asked(provider: &'static str, name: &str) -> Account {
        Account {
            vendor: Name::from_static(provider),
            name: name.to_owned(),
            at: At::Command {
                file: String::new(),
            },
        }
    }

    /// The resource of `kind` named `name`, with an empty state.
    fn resource(kind: &str, name: &str) -> Resource {
        Resource {
            kind: kind.to_owned(),
            name: name.to_owned(),
            state: String::new(),
        }
    }

    /// The change that creates the machine of `host`.
    fn create(host: &Name) -> Change {
        Change::Create(resource("machine", host))
    }

    /// The plan of the canonical declaration at `serial`, replacing `running`, with no account
    /// changes.
    fn plan(running: Option<&Declaration>, serial: u64) -> Plan {
        Plan {
            notes: Vec::new(),
            running: running.cloned(),
            declaration: Declaration {
                serial,
                ..schema::test::declaration()
            },
            machines: Vec::new(),
            awaiting: Vec::new(),
            buckets: Vec::new(),
            unaccessed: Vec::new(),
            records: Vec::new(),
            accounts: Vec::new(),
            unlisted: Vec::new(),
            pending: Vec::new(),
            bring_in: None,
        }
    }

    /// The state a deploy observes if the canonical declaration is running and published at
    /// serial 1, and every host has it stored.
    fn observed() -> Observed {
        let declaration = schema::test::declaration();
        let signed = Signed::sign(&declaration, &schema::test::root(0).child(&LOCKET));
        let serials = declaration.hosts.keys().map(|host| (host.clone(), Some(1)));
        Observed {
            serials: serials.collect(),
            running: Some(Running {
                signed,
                declaration,
                logged: None,
                published: true,
            }),
            statuses: BTreeMap::new(),
            rejected: false,
        }
    }

    /// The state a deploy observes before the locket's first deploy.
    fn first() -> Observed {
        Observed {
            running: None,
            serials: BTreeMap::new(),
            statuses: BTreeMap::new(),
            rejected: false,
        }
    }

    /// The plan of the account `asked` that applies `changes`.
    fn planned<S: Default>(asked: &Account, changes: Vec<Change>) -> Planned<S> {
        Planned {
            asked: asked.clone(),
            stated: S::default(),
            plan: Ok(changes),
        }
    }

    /// The hostname of the canonical locket, pending on `CLOUD`.
    fn pending() -> Pending {
        Pending {
            name: HOSTNAME,
            host: CLOUD,
            vendor: Name::from_static("cloudflare"),
            account: "example.org".to_owned(),
        }
    }

    /// The machine of `host`, as declared to a provider.
    fn guest(host: &Name) -> machine::Machine {
        machine::Machine {
            host: host.to_string(),
            platform: machine::Platform::Aarch64Linux,
            settings: String::new(),
            credential: Vec::new(),
            ports: machine::Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        }
    }

    /// The hypervisor account on the Mac `LAPTOP`, which has no declaration yet, declaring the
    /// machine of `GUEST`.
    fn awaiting() -> Awaiting {
        Awaiting {
            asked: Account {
                vendor: Name::from_static("hypervisor"),
                name: LAPTOP.to_string(),
                at: At::Host(LAPTOP),
            },
            host: LAPTOP,
            stated: vec![guest(&GUEST)],
        }
    }

    /// Returns `steps` as a map of each step to its needs.
    fn needs(steps: &[(Step, BTreeSet<Step>)]) -> BTreeMap<Step, BTreeSet<Step>> {
        steps.iter().cloned().collect()
    }

    /// Runs `steps` in order and returns the result of each step run: each succeeds unless it is
    /// in `fails`.
    fn taken(steps: &[(Step, BTreeSet<Step>)], fails: &[Step]) -> BTreeMap<Step, bool> {
        let mut made = BTreeMap::new();
        while let Some(step) = next(steps, &made) {
            made.insert(step.clone(), !fails.contains(step));
        }
        made
    }

    /// Returns the steps of `steps` in the order they run, if every step succeeds.
    fn order(steps: &[(Step, BTreeSet<Step>)]) -> Vec<Step> {
        let mut made = BTreeMap::new();
        let mut order = Vec::new();
        while let Some(step) = next(steps, &made) {
            made.insert(step.clone(), true);
            order.push(step.clone());
        }
        order
    }

    /// Returns `needs` as a set.
    fn set<const N: usize>(needs: [Step; N]) -> BTreeSet<Step> {
        BTreeSet::from(needs)
    }

    #[test]
    fn a_diff_takes_no_step() {
        let plan = plan(None, 1);
        assert_eq!(steps(&plan, &first(), Consent::Diff), []);
    }

    #[test]
    fn a_plan_a_provider_failed_takes_no_step() {
        let plan = Plan {
            unlisted: vec![(asked("cloud", "acme"), schema::Error::Retry("down".into()))],
            ..plan(None, 1)
        };
        assert_eq!(steps(&plan, &first(), Consent::Yes), []);
    }

    #[test]
    fn a_deploy_asks_only_where_it_changes_something() {
        let observed = observed();
        let running = observed
            .running
            .as_ref()
            .map(|running| &running.declaration);
        let (same, changed) = (plan(running, 2), plan(None, 2));
        let asks = |plan: &Plan, consent: Consent| {
            let steps = steps(plan, &observed, consent);
            steps
                .into_iter()
                .map(|(step, _)| step)
                .find(|step| matches!(step, Ask(_)))
        };
        let question = Ask("apply these changes?".to_owned());
        let asked = [
            asks(&same, Consent::Ask),
            asks(&changed, Consent::Ask),
            asks(&changed, Consent::Yes),
        ];
        assert_eq!(asked, [None, Some(question), None]);
    }

    #[test]
    fn a_deploy_signs_hands_copies_publishes_then_follows() {
        let steps = steps(&plan(None, 1), &first(), Consent::Yes);
        let expected = vec![
            (Sign, set([])),
            (Hand(CLOUD), set([Sign])),
            (Hand(GUEST), set([Sign])),
            (Hand(LAPTOP), set([Sign])),
            (Copy(GUEST), set([Hand(GUEST)])),
            (Copy(LAPTOP), set([Hand(LAPTOP)])),
            (Publish, set([Sign, Copy(GUEST), Copy(LAPTOP)])),
            (Follow, set([Publish, Copy(GUEST), Copy(LAPTOP)])),
        ];
        assert_eq!(steps, expected);
        let taken: Vec<Step> = expected.into_iter().map(|(step, _)| step).collect();
        assert_eq!(order(&steps), taken);
    }

    #[test]
    fn an_unchanged_declaration_is_not_signed_again() {
        let mut observed = observed();
        observed.serials.insert(LAPTOP, None);
        let running = observed
            .running
            .as_ref()
            .map(|running| &running.declaration);
        let steps = steps(&plan(running, 2), &observed, Consent::Ask);
        let expected = vec![
            (Hand(LAPTOP), set([])),
            (Copy(GUEST), set([])),
            (Copy(LAPTOP), set([Hand(LAPTOP)])),
            (Follow, set([Copy(GUEST), Copy(LAPTOP)])),
        ];
        assert_eq!(steps, expected);
    }

    #[test]
    fn an_unpublished_declaration_running_is_published() {
        let mut observed = observed();
        if let Some(running) = &mut observed.running {
            running.published = false;
        }
        let running = observed
            .running
            .as_ref()
            .map(|running| &running.declaration);
        let steps = needs(&steps(&plan(running, 2), &observed, Consent::Yes));
        let publish = steps.get(&Publish);
        assert_eq!(publish, Some(&set([Copy(GUEST), Copy(LAPTOP)])));
        assert!(!steps.contains_key(&Sign));
    }

    #[test]
    fn a_rejected_attempt_is_signed_again() {
        let observed = Observed {
            rejected: true,
            ..observed()
        };
        let running = observed
            .running
            .as_ref()
            .map(|running| &running.declaration);
        let steps = steps(&plan(running, 2), &observed, Consent::Ask);
        let expected = vec![
            (Ask("apply these changes?".to_owned()), set([])),
            (Sign, set([])),
            (Hand(CLOUD), set([Sign])),
            (Hand(GUEST), set([Sign])),
            (Hand(LAPTOP), set([Sign])),
            (Copy(GUEST), set([Hand(GUEST)])),
            (Copy(LAPTOP), set([Hand(LAPTOP)])),
            (Publish, set([Sign, Copy(GUEST), Copy(LAPTOP)])),
            (Follow, set([Publish, Copy(GUEST), Copy(LAPTOP)])),
        ];
        assert_eq!(steps, expected);
    }

    #[test]
    fn each_change_of_a_plan_is_one_step() {
        let (buckets, accounts) = (asked("google-cloud", "acme"), asked("cloudflare", "acme"));
        let (old, new) = (resource("bucket", "old"), resource("bucket", "new"));
        let setting = Change::Create(resource("setting", "ssl"));
        let plan = Plan {
            buckets: vec![planned(
                &buckets,
                vec![Change::Delete(old.clone()), Change::Create(new.clone())],
            )],
            accounts: vec![planned(&accounts, vec![setting.clone()])],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        let changes: Vec<(Step, BTreeSet<Step>)> = (steps.into_iter())
            .filter(|(step, _)| matches!(step, Bucket(..) | Accounted(..)))
            .collect();
        let expected = vec![
            (Bucket(buckets.clone(), Change::Delete(old)), set([])),
            (Bucket(buckets, Change::Create(new)), set([])),
            (Accounted(accounts, setting), set([])),
        ];
        assert_eq!(changes, expected);
    }

    #[test]
    fn a_machine_made_needs_its_platforms_image() {
        let account = asked("google-cloud", "acme");
        let deleted = Change::Delete(resource("machine", "old"));
        let plan = Plan {
            machines: vec![planned::<Vec<machine::Machine>>(
                &account,
                vec![create(&CLOUD), create(&LAPTOP), deleted.clone()],
            )],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        let machines: Vec<(Step, BTreeSet<Step>)> = (steps.into_iter())
            .filter(|(step, _)| matches!(step, Image(_) | Machine(..)))
            .collect();
        let image = Image(Platform::Aarch64Linux);
        let expected = vec![
            (image.clone(), set([])),
            (Machine(account.clone(), create(&CLOUD)), set([image])),
            (Machine(account.clone(), create(&LAPTOP)), set([])),
            (Machine(account, deleted), set([])),
        ];
        assert_eq!(machines, expected);
    }

    #[test]
    fn a_change_that_fails_stops_only_what_follows_from_it() {
        let account = asked("google-cloud", "acme");
        let plan = Plan {
            machines: vec![planned::<Vec<machine::Machine>>(
                &account,
                vec![create(&CLOUD), create(&GUEST)],
            )],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        let made = taken(&steps, &[Machine(account.clone(), create(&CLOUD))]);
        let expected = BTreeMap::from([
            (Image(Platform::Aarch64Linux), true),
            (Machine(account.clone(), create(&CLOUD)), false),
            (Machine(account, create(&GUEST)), true),
            (Sign, true),
            (Hand(GUEST), true),
            (Hand(LAPTOP), true),
            (Copy(GUEST), true),
            (Copy(LAPTOP), true),
            (Publish, true),
            (Follow, true),
        ]);
        let ended = exit(&steps, &made, &plan, Some(Exit::Converged));
        assert_eq!((made, ended), (expected, Exit::Failed));
    }

    #[test]
    fn a_host_is_handed_the_declaration_after_the_change_that_makes_it() {
        let account = asked("google-cloud", "acme");
        let plan = Plan {
            machines: vec![planned::<Vec<machine::Machine>>(
                &account,
                vec![create(&CLOUD)],
            )],
            ..plan(None, 1)
        };
        let steps = needs(&steps(&plan, &first(), Consent::Yes));
        assert_eq!(
            steps.get(&Hand(CLOUD)),
            Some(&set([Sign, Machine(account, create(&CLOUD))]))
        );
    }

    #[test]
    fn the_records_of_an_edge_with_no_address_are_planned_again_after_its_hand() {
        let plan = Plan {
            pending: vec![pending()],
            ..plan(None, 1)
        };
        let steps = needs(&steps(&plan, &first(), Consent::Yes));
        assert_eq!(steps.get(&Records), Some(&set([Hand(CLOUD)])));
    }

    #[test]
    fn the_records_of_a_made_edge_are_planned_again_after_its_machine() {
        let account = asked("google-cloud", "acme");
        let plan = Plan {
            machines: vec![planned::<Vec<machine::Machine>>(
                &account,
                vec![create(&CLOUD)],
            )],
            pending: vec![pending()],
            ..plan(None, 1)
        };
        let steps = needs(&steps(&plan, &first(), Consent::Yes));
        assert_eq!(
            steps.get(&Records),
            Some(&set([Machine(account, create(&CLOUD))]))
        );
    }

    #[test]
    fn an_edge_with_no_address_that_keeps_the_declaration_is_handed_it_again() {
        let observed = observed();
        let running = observed
            .running
            .as_ref()
            .map(|running| &running.declaration);
        let plan = Plan {
            pending: vec![pending()],
            ..plan(running, 2)
        };
        let steps = steps(&plan, &observed, Consent::Yes);
        let expected = vec![
            (Records, set([Hand(CLOUD)])),
            (Hand(CLOUD), set([])),
            (Copy(GUEST), set([])),
            (Copy(LAPTOP), set([])),
            (Follow, set([Copy(GUEST), Copy(LAPTOP)])),
        ];
        assert_eq!(steps, expected);
    }

    #[test]
    fn the_records_planned_again_are_each_a_step() {
        let zone = asked("cloudflare", "example.org");
        let (held, stated) = (resource("record", "old"), resource("record", "example.org"));
        let plan = Plan {
            records: vec![planned(
                &zone,
                vec![Change::Delete(held.clone()), Change::Create(stated.clone())],
            )],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        let records: Vec<(Step, BTreeSet<Step>)> = (steps.into_iter())
            .filter(|(step, _)| matches!(step, Records | Record(..)))
            .collect();
        let expected = vec![
            (Record(zone.clone(), Change::Delete(held)), set([])),
            (Record(zone, Change::Create(stated)), set([])),
        ];
        assert_eq!(records, expected);
    }

    #[test]
    fn no_record_changes_while_a_hostname_is_pending() {
        let zone = asked("cloudflare", "example.org");
        let record = Record(
            zone.clone(),
            Change::Delete(resource("record", "example.org")),
        );
        let plan = Plan {
            records: vec![planned(
                &zone,
                vec![Change::Delete(resource("record", "example.org"))],
            )],
            pending: vec![pending()],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        let made = taken(&steps, &[Records]);
        let ended = (
            needs(&steps).get(&record).cloned(),
            made.contains_key(&record),
            exit(&steps, &made, &plan, Some(Exit::Converged)),
        );
        assert_eq!(ended, (Some(set([Records])), false, Exit::Failed));
    }

    #[test]
    fn a_change_not_made_fails_the_deploy_though_the_plan_no_longer_lists_it() {
        let plan = plan(None, 1);
        let steps = steps(&plan, &first(), Consent::Yes);
        let mut made = taken(&steps, &[]);
        let record = Change::Create(resource("record", "example.org"));
        made.insert(Record(asked("cloudflare", "example.org"), record), false);
        assert_eq!(
            exit(&steps, &made, &plan, Some(Exit::Converged)),
            Exit::Failed
        );
    }

    #[test]
    fn a_copy_that_fails_stops_the_publish() {
        let plan = plan(None, 1);
        let steps = steps(&plan, &first(), Consent::Yes);
        let made = taken(&steps, &[Copy(GUEST)]);
        let expected = BTreeMap::from([
            (Sign, true),
            (Hand(CLOUD), true),
            (Hand(GUEST), true),
            (Hand(LAPTOP), true),
            (Copy(GUEST), false),
            (Copy(LAPTOP), true),
        ]);
        assert_eq!(made, expected);
        assert_eq!(exit(&steps, &made, &plan, None), Exit::Failed);
    }

    #[test]
    fn a_deploy_ends_failed_where_a_step_was_not_made() {
        let plan = plan(None, 1);
        let steps = steps(&plan, &first(), Consent::Yes);
        let made = taken(&steps, &[]);
        let unmade = taken(&steps, &[Hand(CLOUD)]);
        let untaken = {
            let mut untaken = made.clone();
            untaken.remove(&Follow);
            untaken
        };
        let exits = [
            exit(&steps, &made, &plan, Some(Exit::Converged)),
            exit(&steps, &made, &plan, Some(Exit::Unfinished)),
            exit(&steps, &unmade, &plan, Some(Exit::Converged)),
            exit(&steps, &untaken, &plan, None),
            exit(&[], &BTreeMap::new(), &plan, None),
        ];
        let expected = [
            Exit::Converged,
            Exit::Unfinished,
            Exit::Failed,
            Exit::Failed,
            Exit::Converged,
        ];
        assert_eq!(exits, expected);
    }
    #[test]
    fn a_provider_whose_host_holds_no_declaration_is_planned_once_the_host_is_handed_one() {
        let awaiting = awaiting();
        let plan = Plan {
            awaiting: vec![awaiting.clone()],
            ..plan(None, 1)
        };
        let steps = needs(&steps(&plan, &first(), Consent::Yes));
        let machines = Machines(awaiting.asked);
        let expected = (
            Some(set([Hand(LAPTOP)])),
            Some(set([Sign, machines.clone()])),
        );
        assert_eq!(
            (
                steps.get(&machines).cloned(),
                steps.get(&Hand(GUEST)).cloned()
            ),
            expected
        );
    }

    #[test]
    fn a_machine_awaiting_its_providers_host_is_asked_consent_for() {
        let plan = Plan {
            awaiting: vec![awaiting()],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Ask);
        let asks = steps.iter().any(|(step, _)| matches!(step, Ask(_)));
        assert!(asks);
    }

    #[test]
    fn a_late_plan_makes_only_the_machines_consented_to() {
        let stated = [guest(&GUEST)];
        let made = create(&GUEST);
        let other = create(&CLOUD);
        let changed = Change::Delete(resource("machine", GUEST.as_str()));
        let answers = [
            consented(&stated, &[]),
            consented(&stated, std::slice::from_ref(&made)),
            consented(&stated, &[made.clone(), other.clone()]),
            consented(&stated, std::slice::from_ref(&changed)),
        ];
        let expected = [
            Ok(()),
            Ok(()),
            Err(Late::Unconsented(vec![other])),
            Err(Late::Unconsented(vec![changed])),
        ];
        assert_eq!(answers, expected);
    }

    #[test]
    fn a_late_plan_not_made_stops_its_machines_hosts_and_fails_the_deploy() {
        let awaiting = awaiting();
        let plan = Plan {
            awaiting: vec![awaiting.clone()],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        let machines = Machines(awaiting.asked);
        let made = taken(&steps, std::slice::from_ref(&machines));
        let ended = (
            made.get(&machines).copied(),
            made.contains_key(&Hand(GUEST)),
            exit(&steps, &made, &plan, Some(Exit::Converged)),
        );
        assert_eq!(ended, (Some(false), false, Exit::Failed));
    }
}
