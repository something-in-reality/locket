//! What a deploy does once its plan is shown: each [`Step`], a pure function of the [`Plan`],
//! what the deploy [`Observed`] and the person's [`Consent`], with the steps it needs made before
//! it.
//!
//! [`steps`] states them; [`next`] gives the one taken next from what each step taken made; and
//! [`exit`] gives how the deploy ends. A step whose need was not made is never taken, so a
//! failure stops only what follows from it. Each change of a provider's plan is a step of its
//! own. Taking [`Step::Records`] states the plan's records again, and taking [`Step::Machines`]
//! the plan of an account that awaited its host, so the steps are stated again after each step
//! taken. A late plan is made only where it makes what was consented to ([`consented`]).

use std::collections::{BTreeMap, BTreeSet};

use schema::Name;
use schema::declaration::{Declaration, Platform};
use schema::provider::{Change, machine};

use crate::Exit;
use crate::deploy::{Consent, Observed};
use crate::plan::{Asked, Plan, Planned};

/// One thing a deploy does once its plan is shown.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Step {
    /// Asks the person the question at the terminal.
    Ask(String),
    /// Brings this Mac in as the host.
    BringIn(Name),
    /// Realises the locket's image of the platform: the file a provider makes machines from.
    Image(Platform),
    /// Has the account's provider make the change of its plan of the machines.
    Machine(Asked, Change),
    /// Asks the provider of the account, which awaited its host, its plan of the machines once the
    /// host is handed the declaration: the plan's machines of that account, where it makes what
    /// was consented to.
    Machines(Asked),
    /// Has the account's provider make the change of its plan of the buckets.
    Bucket(Asked, Change),
    /// States the hostnames' records from the addresses observed, and asks each zone's provider
    /// its plan of them: the plan's records, none pending.
    Records,
    /// Has the zone's provider make the change of its plan of the records, once no hostname is
    /// pending.
    Record(Asked, Change),
    /// Has the account's provider make the change of its plan of the account.
    Account(Asked, Change),
    /// Signs the declaration, which the operator's kernel keeps.
    Sign,
    /// Hands the host the signed declaration.
    Hand(Name),
    /// Copies the builder the derivations it builds that its store lacks.
    Copy(Name),
    /// Publishes the declaration on the log.
    Publish,
    /// Follows the hosts to the declaration.
    Follow,
}

/// Returns the steps of the deploy of `plan`, given what was `observed` and the person's
/// `consent`, in the order it prefers them, each with the steps it needs made before it.
///
/// The deploy signs the plan's declaration where it states something the one running does not,
/// or an attempt of the one running was rejected; it brings the hosts to that declaration, or
/// else to the one running. Each change of each provider's plan is one step. A host is handed
/// the declaration where it is behind its serial, or where a hostname of it is pending and no
/// change makes its machine: its answer holds the addresses the records are stated from. Each
/// change of the records needs [`Step::Records`] where it is a step, so no record changes while a
/// hostname is pending. An account awaiting its host is asked its plan once the host is handed
/// the declaration, and a host whose machine it states is handed it only after.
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
    let machine = |(asked, change): (&Asked, &Change)| Step::Machine(asked.clone(), change.clone());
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

/// Why the late plan of an account that awaited its host is not made: it changes what the person
/// did not consent to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Late {
    /// The plan holds a change other than the creation of a machine stated of the account.
    #[error("plan includes changes that were not approved; run `locket deploy` again")]
    Unconsented(Vec<Change>),
}

/// Returns whether `plan`, the late plan of an account that awaited its host, makes what was
/// consented to: the machines `stated` of the account, each created, and nothing else.
///
/// # Errors
///
/// Returns [`Late::Unconsented`] with each change that is not the creation of a machine of
/// `stated`.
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

/// Returns each change of each of `plans`, with its account, in the plans' order.
fn changes<S>(plans: &[Planned<S>]) -> impl Iterator<Item = (&Asked, &Change)> {
    plans.iter().flat_map(|planned| {
        let changes = planned.plan.as_deref().unwrap_or_default();
        changes.iter().map(move |change| (&planned.asked, change))
    })
}

/// Returns the step `step` makes of each change of each of `plans`, each needing `needs`.
fn each<S>(
    plans: &[Planned<S>],
    step: fn(Asked, Change) -> Step,
    needs: &BTreeSet<Step>,
) -> impl Iterator<Item = (Step, BTreeSet<Step>)> {
    let step = move |(asked, change): (&Asked, &Change)| step(asked.clone(), change.clone());
    changes(plans).map(move |change| (step(change), needs.clone()))
}

/// Returns the hosts of `declaration` that have not answered, in `kept`, that they keep one it
/// does not supersede.
fn behind<'d>(
    declaration: &'d Declaration,
    kept: &'d BTreeMap<Name, Option<u64>>,
) -> impl Iterator<Item = Name> + 'd {
    let current = |host: &Name| !declaration.supersedes(kept.get(host).copied().flatten());
    let hosts = declaration.hosts.keys();
    hosts.filter(move |host| !current(host)).cloned()
}

/// Returns the step taken next of `steps`, given whether each step taken was `made`: the first
/// not taken whose every need was made. `None` once each step is taken or follows from one that
/// was not made.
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

/// Returns how the deploy of `plan` ends, given the `steps` last stated, whether each step taken
/// was `made`, and how following the hosts ended: failed where a provider answered no plan, a
/// step taken was not made, or a step of `steps` was not taken; else as following ended;
/// converged where nothing was followed.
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

    use manifest::Pending;
    use schema::Name;
    use schema::declaration::{Declaration, Platform, Signed};
    use schema::provider::{Account, Change, Resource, machine};
    use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, LOCKET};

    use super::Step::{
        Account as Accounted, Ask, Bucket, Copy, Follow, Hand, Image, Machine, Machines, Publish,
        Record, Records, Sign,
    };
    use super::{Late, Step, consented, exit, next, steps};
    use crate::Exit;
    use crate::deploy::{Consent, Observed};
    use crate::operator::Running;
    use crate::plan::{Asked, Awaiting, Plan, Planned};

    /// The account of `provider` named `name`.
    fn asked(provider: &'static str, name: &str) -> Asked {
        Asked {
            provider: Name::from_static(provider),
            account: Account {
                name: name.to_owned(),
                file: String::new(),
            },
        }
    }

    /// The thing of `kind` named `name`, in no state.
    fn resource(kind: &str, name: &str) -> Resource {
        Resource {
            kind: kind.to_owned(),
            name: name.to_owned(),
            state: String::new(),
        }
    }

    /// The change that makes the machine of `host`.
    fn create(host: &Name) -> Change {
        Change::Create(resource("machine", host))
    }

    /// The plan of the canonical declaration at `serial`, over the one `running`, that changes
    /// no account.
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

    /// What a deploy observes where the canonical declaration runs at serial 1, published, and
    /// each host keeps it.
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

    /// What a deploy observes before the locket's first.
    fn first() -> Observed {
        Observed {
            running: None,
            serials: BTreeMap::new(),
            statuses: BTreeMap::new(),
            rejected: false,
        }
    }

    /// The plan of the account `asked` that makes `changes`.
    fn planned<S: Default>(asked: &Asked, changes: Vec<Change>) -> Planned<S> {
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

    /// The machine of `host` as a provider is asked to hold it.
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

    /// The Mac `LAPTOP`'s hypervisor, which holds no declaration, stating the machine of `GUEST`.
    fn awaiting() -> Awaiting {
        Awaiting {
            asked: asked("hypervisor", LAPTOP.as_str()),
            host: LAPTOP,
            stated: vec![guest(&GUEST)],
        }
    }

    /// Returns `steps` as a map of each step to its needs.
    fn needs(steps: &[(Step, BTreeSet<Step>)]) -> BTreeMap<Step, BTreeSet<Step>> {
        steps.iter().cloned().collect()
    }

    /// Returns the steps taken of `steps`, in order, each made unless `fails` holds it.
    fn taken(steps: &[(Step, BTreeSet<Step>)], fails: &[Step]) -> BTreeMap<Step, bool> {
        let mut made = BTreeMap::new();
        while let Some(step) = next(steps, &made) {
            made.insert(step.clone(), !fails.contains(step));
        }
        made
    }

    /// Returns the steps taken of `steps`, in order, each made.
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
