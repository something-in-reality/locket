//! What a deploy does once its plan is shown: each [`Step`], a pure function of the [`Plan`],
//! what the deploy [`Observed`] and the person's [`Consent`], with the steps it needs made before
//! it.
//!
//! [`steps`] states them; [`next`] gives the one taken next from what each step taken made; and
//! [`exit`] gives how the deploy ends. A step whose need was not made is never taken, so a
//! failure stops only what follows from it.

use std::collections::{BTreeMap, BTreeSet};

use manifest::Class;
use schema::Name;
use schema::declaration::{Declaration, Platform};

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
    /// Realises the release's image of the platform, which a provider makes machines from.
    Image(Platform),
    /// Has the account's provider make the changes of its plan of the machines.
    Machines(Asked),
    /// Has the account's provider make the changes of its plan of the buckets.
    Buckets(Asked),
    /// States the hostnames' records from the addresses observed, and has each zone's provider
    /// make the changes of its plan of them.
    Records,
    /// Has the account's provider make the changes of its plan of the account.
    Accounts(Asked),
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
/// else to the one running.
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
    let machines = |asked: &Asked| Step::Machines(asked.clone());
    let mut steps: Vec<(Step, BTreeSet<Step>)> = Vec::new();
    if consent == Consent::Ask && (plan.changes() || observed.rejected) {
        steps.push((Step::Ask(plan.question()), BTreeSet::new()));
    }
    if let Some(host) = &plan.bring_in {
        steps.push((Step::BringIn(host.clone()), BTreeSet::new()));
    }
    let nixos = |host: &Name| {
        let platform = plan.declaration.hosts.get(host)?.platform;
        (Class::from(platform) == Class::Nixos).then_some(platform)
    };
    let images: BTreeSet<Platform> = makes.keys().filter_map(nixos).collect();
    steps.extend(
        images
            .into_iter()
            .map(|platform| (Step::Image(platform), BTreeSet::new())),
    );
    for asked in changing(&plan.machines) {
        let made = makes.iter().filter(|(_, by)| **by == asked);
        let images = made.filter_map(|(host, _)| nixos(host)).map(Step::Image);
        steps.push((machines(asked), images.collect()));
    }
    for asked in changing(&plan.buckets) {
        steps.push((Step::Buckets(asked.clone()), BTreeSet::new()));
    }
    if changing(&plan.records).next().is_some() || !plan.pending.is_empty() {
        let awaited = plan
            .pending
            .iter()
            .map(|pending| match makes.get(&pending.host) {
                Some(asked) => machines(asked),
                None => Step::Hand(pending.host.clone()),
            });
        steps.push((Step::Records, awaited.collect()));
    }
    for asked in changing(&plan.accounts) {
        steps.push((Step::Accounts(asked.clone()), BTreeSet::new()));
    }
    if signs {
        steps.push((Step::Sign, BTreeSet::new()));
    }
    for host in behind(declaration, &observed.serials) {
        let made = makes.get(&host).map(|asked| machines(asked));
        let needs = [Some(Step::Sign), made, Some(Step::BringIn(host.clone()))];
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

/// Returns the account of each of `plans` whose plan holds a change.
fn changing<S>(plans: &[Planned<S>]) -> impl Iterator<Item = &Asked> {
    let changes = |planned: &&Planned<S>| planned.plan.as_ref().is_ok_and(|c| !c.is_empty());
    plans.iter().filter(changes).map(|planned| &planned.asked)
}

/// Returns the hosts of `declaration` that have not answered, in `kept`, that they keep its
/// serial: those it is handed to.
fn behind(declaration: &Declaration, kept: &BTreeMap<Name, Option<u64>>) -> Vec<Name> {
    let current = |host: &Name| kept.get(host).copied().flatten() == Some(declaration.serial);
    let hosts = declaration.hosts.keys();
    hosts.filter(|host| !current(host)).cloned().collect()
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

/// Returns how the deploy of `plan` ends, given whether each of `steps` taken was `made` and how
/// following the hosts ended: failed where a provider answered no plan, or a step was not made
/// or not taken; else as following ended; converged where nothing was followed.
pub(crate) fn exit(
    steps: &[(Step, BTreeSet<Step>)],
    made: &BTreeMap<Step, bool>,
    plan: &Plan,
    followed: Option<Exit>,
) -> Exit {
    let unmade = steps.iter().any(|(step, _)| made.get(step) != Some(&true));
    if plan.failed() || unmade {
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

    use super::Step::{Ask, Buckets, Copy, Follow, Hand, Image, Machines, Publish, Records, Sign};
    use super::{Step, exit, next, steps};
    use crate::deploy::{Consent, Observed};
    use crate::plan::{Asked, Plan, Planned};
    use crate::{Exit, Running};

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
                after: None,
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

    /// The plan of the account `asked` that makes the machine of `host`.
    fn making(asked: &Asked, host: &Name) -> Planned<Vec<machine::Machine>> {
        let made = Resource {
            kind: "machine".to_owned(),
            name: host.to_string(),
            state: String::new(),
        };
        Planned {
            asked: asked.clone(),
            stated: Vec::new(),
            plan: Ok(vec![Change::Create(made)]),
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
        let question = Ask("make these changes?".to_owned());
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
            (Ask("make these changes?".to_owned()), set([])),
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
    fn a_host_is_handed_the_declaration_after_its_machine_is_made() {
        let account = asked("google-cloud", "acme");
        let plan = Plan {
            machines: vec![making(&account, &CLOUD)],
            ..plan(None, 1)
        };
        let steps = needs(&steps(&plan, &first(), Consent::Yes));
        let image = Image(Platform::Aarch64Linux);
        assert_eq!(steps.get(&image), Some(&set([])));
        assert_eq!(steps.get(&Machines(account.clone())), Some(&set([image])));
        assert_eq!(
            steps.get(&Hand(CLOUD)),
            Some(&set([Sign, Machines(account)]))
        );
    }

    #[test]
    fn a_providers_failure_stops_only_what_follows_from_it() {
        let (machines, buckets) = (asked("google-cloud", "acme"), asked("cloudflare", "acme"));
        let plan = Plan {
            machines: vec![making(&machines, &CLOUD)],
            buckets: vec![Planned {
                asked: buckets.clone(),
                stated: Vec::new(),
                plan: Ok(vec![Change::Delete(Resource {
                    kind: "bucket".to_owned(),
                    name: "old".to_owned(),
                    state: String::new(),
                })]),
            }],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        let made = taken(&steps, &[Machines(machines.clone())]);
        let expected = BTreeMap::from([
            (Image(Platform::Aarch64Linux), true),
            (Machines(machines), false),
            (Buckets(buckets), true),
            (Sign, true),
            (Hand(GUEST), true),
            (Hand(LAPTOP), true),
            (Copy(GUEST), true),
            (Copy(LAPTOP), true),
            (Publish, true),
            (Follow, true),
        ]);
        assert_eq!(made, expected);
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
    fn the_records_of_an_edge_with_no_address_wait_for_its_hand() {
        let plan = Plan {
            pending: vec![Pending {
                name: HOSTNAME,
                host: CLOUD,
                vendor: Name::from_static("cloudflare"),
                account: "example.org".to_owned(),
            }],
            ..plan(None, 1)
        };
        let steps = steps(&plan, &first(), Consent::Yes);
        assert_eq!(needs(&steps).get(&Records), Some(&set([Hand(CLOUD)])));
        let order = order(&steps);
        assert_eq!(order[..3], [Sign, Hand(CLOUD), Records]);
    }

    #[test]
    fn the_records_of_a_made_edge_wait_for_its_machine() {
        let account = asked("google-cloud", "acme");
        let plan = Plan {
            machines: vec![making(&account, &CLOUD)],
            pending: vec![Pending {
                name: HOSTNAME,
                host: CLOUD,
                vendor: Name::from_static("cloudflare"),
                account: "example.org".to_owned(),
            }],
            ..plan(None, 1)
        };
        let steps = needs(&steps(&plan, &first(), Consent::Yes));
        assert_eq!(steps.get(&Records), Some(&set([Machines(account)])));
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
}
