//! [`Plan`]: what a deploy changes, as a person reads it before consent, and the providers'
//! changes it applies on consent.
//!
//! A plan is the declaration's changes from the one the hosts run, every grant, each provider's
//! plan of what the files state of its accounts, the hostnames whose records wait for a machine,
//! each store path a builder makes, and the Mac brought in. Its [`Display`](fmt::Display) is what
//! a person reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::time::Duration;

use anyhow::Result;
use backon::Retryable as _;
use kernel::Kernel;
use manifest::{Addressed, Note, Pending};
use schema::declaration::{Built, Component, Declaration, Grants, Host, Mode, Source};
use schema::interface::{ACCOUNT, BUCKET, MACHINE};
use schema::native::{self, Request};
use schema::provider::{
    self as providers, Apply, Change, Outcome, Plan as Planning, Update, bucket, dns, machine,
};
use schema::{Name, Retention};

use crate::{Line, Mark, counted};

/// How long a request answered `retry` is sent again for.
pub(crate) const ASK: Duration = Duration::from_secs(120);

/// Returns the response of the component `component` of the kernel of `host`, or of `kernel`
/// itself where `host` is `None`, to `request`, sent again with backoff while it is answered
/// `retry` until [`ASK`] has passed.
///
/// # Errors
///
/// Returns the request's error.
pub(crate) async fn ask<R: Request + Clone>(
    kernel: &Kernel,
    host: Option<&Name>,
    component: &Name,
    request: &R,
) -> schema::Result<R::Response> {
    let sender = Name::from_static(native::KERNEL);
    let deadline = tokio::time::Instant::now() + ASK;
    let backoff = backon::ExponentialBuilder::new()
        .with_min_delay(Duration::from_millis(50))
        .with_max_delay(Duration::from_secs(2))
        .without_max_times();
    let attempt = || async {
        let response = kernel
            .request(&sender, host, component, request.clone())
            .await?;
        Ok(response.value)
    };
    attempt
        .retry(backoff)
        .when(|error| {
            matches!(error, schema::Error::Retry(_)) && tokio::time::Instant::now() < deadline
        })
        .notify(|error, _| tracing::debug!("sending again: {error}"))
        .await
}

/// A provider's account, as the command asks it: the vendor's component, and the account.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Asked {
    /// The vendor, whose provider is the component of its name.
    pub(crate) provider: Name,
    /// The account, with its file's text.
    pub(crate) account: providers::Account,
}

impl fmt::Display for Asked {
    /// Writes the vendor and the account: `cloudflare example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.provider, self.account.name)
    }
}

/// Returns each account of `accounts`, each vendor's files by account, whose vendor's component
/// of `command` exports `interface`, with its file's text.
pub(crate) fn accounts(
    command: &BTreeMap<Name, Component>,
    accounts: &BTreeMap<Name, BTreeMap<String, String>>,
    interface: &str,
) -> Vec<Asked> {
    let exports = |vendor: &Name| {
        (command.get(vendor)).is_some_and(|component| {
            component
                .world
                .exports
                .iter()
                .any(|export| export == interface)
        })
    };
    accounts
        .iter()
        .filter(|(vendor, _)| exports(vendor))
        .flat_map(|(vendor, files)| {
            files.iter().map(|(name, file)| Asked {
                provider: vendor.clone(),
                account: providers::Account {
                    name: name.clone(),
                    file: file.clone(),
                },
            })
        })
        .collect()
}

/// An account's plan of what is stated of it, or why its provider answered none.
#[derive(Debug, Clone)]
pub(crate) struct Planned<S> {
    asked: Asked,
    stated: S,
    plan: schema::Result<Vec<Change>>,
}

/// The providers the operator's kernel asks: its kernel, the components it runs, and the
/// accounts the files state.
#[derive(Clone, Copy)]
pub(crate) struct Providers<'a> {
    /// The operator's kernel.
    pub(crate) kernel: &'a Kernel,
    /// The components it runs.
    pub(crate) command: &'a BTreeMap<Name, Component>,
    /// Each vendor's accounts, each account's file by its name.
    pub(crate) accounts: &'a BTreeMap<Name, BTreeMap<String, String>>,
}

impl Providers<'_> {
    /// Returns the answer of the provider of `asked` to `request`: of the component of the
    /// command's own kernel, or else of the one on the host its account names.
    async fn ask<R: Request + Clone>(
        &self,
        asked: &Asked,
        request: &R,
    ) -> schema::Result<R::Response> {
        let host = if self.command.contains_key(&asked.provider) {
            None
        } else {
            asked.account.name.parse::<Name>().ok()
        };
        ask(self.kernel, host.as_ref(), &asked.provider, request).await
    }

    /// Returns the plan of each account of `stated` of what is stated of it.
    async fn plan<S>(&self, stated: Vec<(Asked, S)>) -> Vec<Planned<S>>
    where
        Planning<S>: Request<Response = Vec<Change>> + Clone,
    {
        let mut plans = Vec::with_capacity(stated.len());
        for (asked, stated) in stated {
            let request = Planning {
                account: asked.account.clone(),
                stated,
            };
            let plan = self.ask(&asked, &request).await;
            plans.push(Planned {
                asked,
                stated: request.stated,
                plan,
            });
        }
        plans
    }

    /// Returns the account of `provider` named `account`, with its file's text.
    fn asked(&self, provider: &Name, account: &str) -> Asked {
        let file = (self.accounts.get(provider)).and_then(|files| files.get(account));
        Asked {
            provider: provider.clone(),
            account: providers::Account {
                name: account.to_owned(),
                file: file.cloned().unwrap_or_default(),
            },
        }
    }

    /// Returns each account of a machine provider, with the machines `machines` states of it:
    /// each account of each vendor whose component of the command exports
    /// `locket:machine/provider`, and each account `machines` names.
    fn machines(
        &self,
        machines: &BTreeMap<Name, BTreeMap<String, Vec<machine::Machine>>>,
    ) -> Vec<(Asked, Vec<machine::Machine>)> {
        let listed = accounts(self.command, self.accounts, MACHINE).into_iter();
        let mut stated: BTreeMap<Asked, Vec<machine::Machine>> =
            listed.map(|asked| (asked, Vec::new())).collect();
        for (provider, held) in machines {
            for (account, machines) in held {
                let asked = self.asked(provider, account);
                stated
                    .entry(asked)
                    .or_default()
                    .extend(machines.iter().cloned());
            }
        }
        stated.into_iter().collect()
    }

    /// Returns each account of a bucket provider, with the buckets `buckets` states of it: each
    /// account of each vendor whose component of the command exports `locket:bucket/provider`,
    /// and each account `buckets` names.
    fn buckets(
        &self,
        buckets: &BTreeMap<Name, BTreeMap<String, Vec<bucket::Bucket>>>,
    ) -> Vec<(Asked, Vec<bucket::Bucket>)> {
        let listed = accounts(self.command, self.accounts, BUCKET).into_iter();
        let mut stated: BTreeMap<Asked, Vec<bucket::Bucket>> =
            listed.map(|asked| (asked, Vec::new())).collect();
        for (provider, held) in buckets {
            for (account, buckets) in held {
                let asked = self.asked(provider, account);
                stated
                    .entry(asked)
                    .or_default()
                    .extend(buckets.iter().cloned());
            }
        }
        stated.into_iter().collect()
    }

    /// Returns what each bucket's writer needs to write it, of each account of `buckets` that
    /// states one, and each account whose provider answered none, with why.
    async fn access(
        &self,
        buckets: &[(Asked, Vec<bucket::Bucket>)],
    ) -> (Vec<bucket::BucketAccess>, Vec<(Asked, schema::Error)>) {
        let mut accessed = Vec::new();
        let mut unaccessed = Vec::new();
        for (asked, buckets) in buckets.iter().filter(|(_, buckets)| !buckets.is_empty()) {
            let request = bucket::Access {
                account: asked.account.clone(),
                buckets: buckets.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(access) => accessed.extend(access),
                Err(error) => unaccessed.push((asked.clone(), error)),
            }
        }
        (accessed, unaccessed)
    }

    /// Returns each zone of `addressed` with the records it holds for it.
    fn records(&self, addressed: &Addressed) -> Vec<(Asked, Vec<dns::Record>)> {
        let zones = addressed.records.iter().flat_map(|(provider, zones)| {
            (zones.iter()).map(move |(zone, records)| (self.asked(provider, zone), records.clone()))
        });
        zones.collect()
    }

    /// Returns the addresses of each host whose machine the account of one of `asked` lists, and
    /// each account whose list failed, with why.
    pub(crate) async fn listed<'a>(
        &self,
        asked: impl Iterator<Item = &'a Asked>,
    ) -> (BTreeMap<Name, Vec<String>>, Vec<(Asked, schema::Error)>) {
        let mut addresses = BTreeMap::new();
        let mut unlisted = Vec::new();
        for asked in asked {
            let request = machine::Machines {
                account: asked.account.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(machines) => {
                    let held = machines.into_iter().filter_map(|machine| {
                        Some((machine.host.parse().ok()?, machine.addresses))
                    });
                    addresses.extend(held);
                }
                Err(error) => unlisted.push((asked.clone(), error)),
            }
        }
        (addresses, unlisted)
    }

    /// Has the provider of each account of `plans` plan it again and make the changes of its
    /// plan, writing the outcome of each to `out`; returns whether each was made.
    async fn apply<S: Clone>(
        &self,
        plans: &[Planned<S>],
        out: &mut (dyn Write + Send),
    ) -> Result<bool>
    where
        Apply<S>: Request<Response = Vec<Outcome>> + Clone,
    {
        let mut made = true;
        for Planned {
            asked,
            stated,
            plan,
        } in plans
        {
            let Some(changes) = plan.as_ref().ok().filter(|changes| !changes.is_empty()) else {
                continue;
            };
            let request = Apply {
                account: asked.account.clone(),
                stated: stated.clone(),
                consented: changes.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(outcomes) => {
                    for outcome in &outcomes {
                        made &= matches!(outcome, Outcome::Made(_) | Outcome::Deleted);
                        writeln!(out, "{}", self::outcome(asked, outcome))?;
                    }
                }
                Err(error) => {
                    made = false;
                    writeln!(
                        out,
                        "{}",
                        Line::new(Mark::Failed, format!("{asked}: {error}"))
                    )?;
                }
            }
        }
        Ok(made)
    }
}

/// States the records of the hostnames, given the addresses of each host and the hosts made.
pub(crate) type Records<'a> = dyn Fn(&BTreeMap<Name, Vec<String>>, &BTreeSet<Name>) -> Result<Addressed, manifest::Error>
    + Sync
    + 'a;

/// The inputs of a plan beside its providers: the declaration and what the deploy read of the
/// files.
pub(crate) struct Stating<'a> {
    /// The declaration the hosts run; `None` before the locket's first deploy.
    pub(crate) running: Option<&'a Declaration>,
    /// What the files state.
    pub(crate) declared: &'a manifest::Declared,
    /// What the key derives for the declaration.
    pub(crate) keys: &'a manifest::Keys,
    /// The records of the hostnames, given the addresses of each host.
    pub(crate) records: &'a Records<'a>,
    /// The Mac this deploy brings in.
    pub(crate) bring_in: Option<Name>,
}

/// What a deploy changes, as a person reads it before consent.
#[derive(Debug, Clone)]
pub struct Plan {
    /// What a person reads of the files.
    notes: Vec<Note>,
    /// The declaration the hosts run; `None` before the locket's first deploy.
    running: Option<Declaration>,
    /// The declaration.
    declaration: Declaration,
    /// Each machine provider's plan.
    machines: Vec<Planned<Vec<machine::Machine>>>,
    /// Each bucket provider's plan.
    buckets: Vec<Planned<Vec<bucket::Bucket>>>,
    /// Each account whose buckets' access its provider did not answer, with why.
    unaccessed: Vec<(Asked, schema::Error)>,
    /// Each DNS provider's plan, of each zone.
    records: Vec<Planned<Vec<dns::Record>>>,
    /// Each account's plan.
    accounts: Vec<Planned<()>>,
    /// Each account whose machines did not list, with why.
    unlisted: Vec<(Asked, schema::Error)>,
    /// The hostnames whose records wait for the machine of their edge.
    pending: Vec<Pending>,
    /// The hosts whose machines the plan makes.
    making: BTreeSet<Name>,
    /// The Mac this deploy brings in.
    bring_in: Option<Name>,
}

impl Plan {
    /// Returns the plan of `stating`, each provider asked through `providers`.
    ///
    /// # Errors
    ///
    /// Returns [`manifest::Error`] where the records of the hostnames are refused, or the
    /// buckets' access does not fill the declaration.
    pub(crate) async fn ask(
        providers: Providers<'_>,
        stating: &Stating<'_>,
    ) -> Result<Plan, manifest::Error> {
        let declared = stating.declared;
        let machines = providers.plan(providers.machines(&declared.machines)).await;
        let making: BTreeSet<Name> = machines
            .iter()
            .filter_map(|planned| planned.plan.as_ref().ok())
            .flatten()
            .filter_map(|change| match change {
                Change::Create(made) | Change::Replace(Update { to: made, .. }) => {
                    made.name.parse().ok()
                }
                Change::Update(_) | Change::Delete(_) => None,
            })
            .collect();
        let (addresses, unlisted) = providers
            .listed(machines.iter().map(|planned| &planned.asked))
            .await;
        let addressed = (stating.records)(&addresses, &making)?;
        let records = providers.plan(providers.records(&addressed)).await;
        let stated = providers.buckets(&declared.buckets);
        let (accessed, unaccessed) = providers.access(&stated).await;
        let buckets = providers.plan(stated).await;
        let declaration = manifest::accessed(declared, stating.keys, &accessed)?;
        let accounted = accounts(providers.command, providers.accounts, ACCOUNT);
        let accounts = providers
            .plan(accounted.into_iter().map(|asked| (asked, ())).collect())
            .await;
        Ok(Plan {
            notes: declared.notes.clone(),
            running: stating.running.cloned(),
            declaration,
            machines,
            buckets,
            unaccessed,
            records,
            accounts,
            unlisted,
            pending: addressed.pending,
            making,
            bring_in: stating.bring_in.clone(),
        })
    }

    /// Returns the hosts whose machines the plan makes.
    #[must_use]
    pub fn making(&self) -> &BTreeSet<Name> {
        &self.making
    }

    /// Returns whether the declaration states anything but its serial differently from the one
    /// the hosts run.
    #[must_use]
    pub fn declares(&self) -> bool {
        !self
            .running
            .as_ref()
            .is_some_and(|running| same(running, &self.declaration))
    }

    /// Returns whether the plan changes something: the declaration, a provider's account, a
    /// record that waits for a machine, or the Mac brought in.
    #[must_use]
    pub fn changes(&self) -> bool {
        let planned =
            |plan: &schema::Result<Vec<Change>>| plan.as_ref().is_ok_and(|c| !c.is_empty());
        self.declares()
            || self.machines.iter().any(|planned_| planned(&planned_.plan))
            || self.buckets.iter().any(|planned_| planned(&planned_.plan))
            || self.records.iter().any(|planned_| planned(&planned_.plan))
            || self.accounts.iter().any(|planned_| planned(&planned_.plan))
            || !self.pending.is_empty()
            || self.bring_in.is_some()
    }

    /// Returns whether a provider answered no plan, or no list of its machines.
    #[must_use]
    pub fn failed(&self) -> bool {
        let failed = |plan: &schema::Result<Vec<Change>>| plan.is_err();
        !self.unlisted.is_empty()
            || !self.unaccessed.is_empty()
            || self.machines.iter().any(|planned| failed(&planned.plan))
            || self.buckets.iter().any(|planned| failed(&planned.plan))
            || self.records.iter().any(|planned| failed(&planned.plan))
            || self.accounts.iter().any(|planned| failed(&planned.plan))
    }

    /// Returns the question a person consents to the plan by, naming each machine it deletes or
    /// replaces.
    #[must_use]
    pub fn question(&self) -> String {
        let deleted: Vec<String> = self
            .machines
            .iter()
            .filter_map(|planned| planned.plan.as_ref().ok())
            .flatten()
            .filter_map(|change| match change {
                Change::Delete(resource) | Change::Replace(Update { from: resource, .. }) => {
                    Some(format!("`{}`", resource.name))
                }
                Change::Create(_) | Change::Update(_) => None,
            })
            .collect();
        match deleted.as_slice() {
            [] => "make these changes?".to_owned(),
            deleted => format!(
                "make these changes, deleting the machines of {}?",
                deleted.join(", ")
            ),
        }
    }

    /// Returns the Mac the plan brings in.
    #[must_use]
    pub fn bring_in(&self) -> Option<&Name> {
        self.bring_in.as_ref()
    }

    /// Returns the declaration.
    #[must_use]
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Has each provider make the changes of its plan, writing each outcome to `out`: the
    /// machines, the buckets, then the records, planned again where a hostname waited for a
    /// machine now made, then the accounts. Returns whether each was made.
    ///
    /// # Errors
    ///
    /// Returns the errors of `out`, and [`manifest::Error`] where the records planned again are
    /// refused.
    pub(crate) async fn apply(
        &self,
        providers: Providers<'_>,
        stating: &Stating<'_>,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        if !providers.apply(&self.machines, out).await?
            || !providers.apply(&self.buckets, out).await?
        {
            return Ok(false);
        }
        let mut records = self.records.clone();
        if !self.pending.is_empty() {
            let listed = self.machines.iter().map(|planned| &planned.asked);
            let (addresses, _) = providers.listed(listed).await;
            let addressed = (stating.records)(&addresses, &BTreeSet::new())?;
            records = providers.plan(providers.records(&addressed)).await;
            for planned in &records {
                for line in self::planned(planned) {
                    writeln!(out, "{line}")?;
                }
            }
            if records.iter().any(|planned| planned.plan.is_err()) {
                return Ok(false);
            }
        }
        Ok(providers.apply(&records, out).await? && providers.apply(&self.accounts, out).await?)
    }
}

impl fmt::Display for Plan {
    /// Writes the plan, a line each: the notes of the files; the declaration's changes and every
    /// grant; each provider's changes, or why it answered none; each record that waits for a
    /// machine; each store path a builder makes; and the Mac brought in.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut lines: Vec<Line> = self
            .notes
            .iter()
            .map(|note| Line::new(Mark::Note, note.to_string()))
            .collect();
        lines.extend(changes(self.running.as_ref(), &self.declaration));
        lines.extend(grants(self.running.as_ref(), &self.declaration));
        lines.extend(
            (self.unlisted.iter().chain(&self.unaccessed))
                .map(|(asked, error)| Line::new(Mark::Failed, format!("{asked}: {error}"))),
        );
        lines.extend(self.machines.iter().flat_map(planned));
        lines.extend(self.buckets.iter().flat_map(planned));
        lines.extend(self.records.iter().flat_map(planned));
        lines.extend(self.accounts.iter().flat_map(planned));
        lines.extend(self.pending.iter().map(|pending| {
            Line::new(
                Mark::New,
                format!(
                    "{} {}: {} -> {}, once it is made",
                    pending.vendor, pending.account, pending.name, pending.host
                ),
            )
        }));
        lines.extend(builds(self.running.as_ref(), &self.declaration));
        lines.extend(self.bring_in.iter().map(|host| {
            Line::new(
                Mark::New,
                format!("bring in {host}: this Mac, its system built and activated here"),
            )
        }));
        for line in lines {
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

/// Returns a line for each change of `planned`, or one of why its provider answered none.
fn planned<S>(planned: &Planned<S>) -> Vec<Line> {
    let account = planned.asked.to_string();
    match &planned.plan {
        Ok(changes) => changes
            .iter()
            .map(|change| {
                let (mark, subject) = match change {
                    Change::Create(resource) => (Mark::New, resource.to_string()),
                    Change::Update(update) => {
                        (Mark::Change, format!("{} -> {}", update.from, update.to))
                    }
                    Change::Replace(update) => {
                        (Mark::Replace, format!("{} -> {}", update.from, update.to))
                    }
                    Change::Delete(resource) => (Mark::Remove, resource.to_string()),
                };
                Line::new(mark, format!("{account}: {subject}"))
            })
            .collect(),
        Err(error) => vec![Line::new(Mark::Failed, format!("{account}: {error}"))],
    }
}

/// Returns the line of the outcome of a change made in the account of `asked`: done, left as a
/// note, or failed.
fn outcome(asked: &Asked, outcome: &Outcome) -> Line {
    let mark = match outcome {
        Outcome::Made(_) | Outcome::Deleted => Mark::Done,
        Outcome::Left(_) => Mark::Note,
        Outcome::Failed(_) => Mark::Failed,
    };
    Line::new(mark, format!("{asked}: {outcome}"))
}

/// Returns whether `a` and `b` state the same, whatever their serials.
pub(crate) fn same(a: &Declaration, b: &Declaration) -> bool {
    Declaration {
        serial: b.serial,
        ..a.clone()
    } == *b
}

/// Returns a line for each store path of `declaration` a builder makes, that `running` does not
/// state: each host's system and each app's output, with the derivation and its platform.
fn builds(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let stated = |declaration: &Declaration| -> BTreeMap<String, Built> {
        let systems = (declaration.hosts.iter()).filter_map(|(host, stated)| {
            Some((format!("system of {host}"), stated.system.clone()?))
        });
        let apps = (declaration.components.iter()).filter_map(|(name, component)| match &component
            .source
        {
            Source::Store(built) => Some((format!("app {name}"), built.clone())),
            Source::Native | Source::Release => None,
        });
        systems.chain(apps).collect()
    };
    let held: BTreeSet<Built> = running
        .map(stated)
        .unwrap_or_default()
        .into_values()
        .collect();
    stated(declaration)
        .into_iter()
        .filter(|(_, built)| !held.contains(built))
        .map(|(of, built)| {
            let derivation = &built.derivation;
            Line::new(
                Mark::New,
                format!("build {of}: {} on {}", derivation.path, derivation.platform),
            )
        })
        .collect()
}

/// Returns the changes from `running`, the declaration the hosts run, if any, to `declaration`:
/// each host, component and topic new, removed or changed, by name, the hosts of each role where
/// they change, and how many are unchanged. Serials are not compared.
fn changes(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let none = empty(declaration);
    let running = running.unwrap_or(&none);
    let mut lines = Vec::new();
    let hosts = compare(
        "host",
        &running.hosts,
        &declaration.hosts,
        host_changes,
        host_summary,
        &mut lines,
    );
    let components = compare(
        "component",
        &running.components,
        &declaration.components,
        component_changes,
        placement,
        &mut lines,
    );
    let topics = compare(
        "topic",
        &running.topics,
        &declaration.topics,
        |_, _| vec!["retention"],
        retention,
        &mut lines,
    );
    let roles = [
        ("logs", &running.logs, &declaration.logs),
        ("objects", &running.objects, &declaration.objects),
        ("builders", &running.builders, &declaration.builders),
        ("edges", &running.edges, &declaration.edges),
    ];
    for (role, held, stated) in roles {
        if held != stated {
            lines.push(Line::new(
                Mark::Change,
                format!("{role}: {}", stated.join(", ")),
            ));
        }
    }
    lines.extend(hostnames(running, declaration));
    for (count, noun) in [
        (hosts, "host"),
        (components, "component"),
        (topics, "topic"),
    ] {
        if count > 0 {
            lines.push(Line::new(
                Mark::Same,
                format!("{} unchanged", counted(count, noun)),
            ));
        }
    }
    lines
}

/// Returns a line for each hostname a host serves that is new, changed or removed from `running`
/// to `declaration`: the hostname, its host, and each public port to the port of the host it
/// reaches, `hostname mail.example.org on exeter: 25 → 10025, 443 → 10443`.
fn hostnames(running: &Declaration, declaration: &Declaration) -> Vec<Line> {
    let served = |held: &Declaration| -> BTreeMap<(String, Name), BTreeMap<u16, u16>> {
        held.hosts
            .iter()
            .flat_map(|(host, stated)| {
                (stated.hostnames.iter())
                    .map(|(name, ports)| ((name.clone(), host.clone()), ports.clone()))
            })
            .collect()
    };
    let (old, new) = (served(running), served(declaration));
    let line = |mark: Mark, (name, host): &(String, Name), ports: &BTreeMap<u16, u16>| {
        let ports: Vec<String> = ports
            .iter()
            .map(|(port, to)| format!("{port} → {to}"))
            .collect();
        Line::new(
            mark,
            format!("hostname {name} on {host}: {}", ports.join(", ")),
        )
    };
    let keys: BTreeSet<&(String, Name)> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    for key in keys {
        match (old.get(key), new.get(key)) {
            (None, Some(ports)) => lines.push(line(Mark::New, key, ports)),
            (Some(ports), None) => lines.push(line(Mark::Remove, key, ports)),
            (Some(held), Some(ports)) if held != ports => {
                lines.push(line(Mark::Change, key, ports));
            }
            _ => {}
        }
    }
    lines
}

/// Returns a declaration of the locket of `like` that states nothing.
fn empty(like: &Declaration) -> Declaration {
    Declaration {
        locket: like.locket.clone(),
        serial: 0,
        hosts: BTreeMap::new(),
        logs: like.logs.clone(),
        objects: like.objects.clone(),
        builders: like.builders.clone(),
        edges: like.edges.clone(),
        components: BTreeMap::new(),
        topics: BTreeMap::new(),
    }
}

/// Pushes to `lines` a line for each of `new` the `old` lacks, each of `old` the `new` lacks,
/// and each that differs, by name; returns how many are equal.
fn compare<K: Ord + fmt::Display, T: PartialEq>(
    kind: &str,
    old: &BTreeMap<K, T>,
    new: &BTreeMap<K, T>,
    changed: fn(&T, &T) -> Vec<&'static str>,
    summary: fn(&T) -> String,
    lines: &mut Vec<Line>,
) -> usize {
    let names: BTreeSet<&K> = old.keys().chain(new.keys()).collect();
    let mut unchanged = 0;
    for name in names {
        match (old.get(name), new.get(name)) {
            (None, Some(new)) => {
                lines.push(Line::new(
                    Mark::New,
                    format!("{kind} {name}: {}", summary(new)),
                ));
            }
            (Some(_), None) => lines.push(Line::new(Mark::Remove, format!("{kind} {name}"))),
            (Some(old), Some(new)) if old != new => {
                let fields = changed(old, new).join(", ");
                lines.push(Line::new(Mark::Change, format!("{kind} {name}: {fields}")));
            }
            _ => unchanged += 1,
        }
    }
    unchanged
}

/// Returns the names of the fields that differ.
fn differing<const N: usize>(fields: [(&'static str, bool); N]) -> Vec<&'static str> {
    fields
        .into_iter()
        .filter(|(_, differs)| *differs)
        .map(|(name, _)| name)
        .collect()
}

/// Returns the fields of a host that differ.
fn host_changes(old: &Host, new: &Host) -> Vec<&'static str> {
    differing([
        ("id", old.id != new.id),
        ("platform", old.platform != new.platform),
        ("system", old.system != new.system),
        ("machine", old.machine != new.machine),
        ("hostnames", old.hostnames != new.hostnames),
    ])
}

/// Returns the fields of a component that differ.
fn component_changes(old: &Component, new: &Component) -> Vec<&'static str> {
    differing([
        ("source", old.source != new.source),
        ("world", old.world != new.world),
        ("hosts", old.hosts != new.hosts),
        ("hostnames", old.hostnames != new.hostnames),
        ("settings", old.settings != new.settings),
        ("grants", old.grants != new.grants),
        ("memory", old.memory != new.memory),
    ])
}

/// Returns what a new host is: its platform, and what makes its machine with the settings the
/// file states for it.
fn host_summary(host: &Host) -> String {
    match &host.machine {
        Some(machine) => format!(
            "{}, made by `{}` in `{}` {}",
            host.platform.as_str(),
            machine.provider,
            machine.account,
            machine.settings
        ),
        None => host.platform.as_str().to_owned(),
    }
}

/// Returns where a new component runs.
fn placement(component: &Component) -> String {
    match component.hosts.as_slice() {
        [] => "on no host".to_owned(),
        hosts => format!("on {}", hosts.join(", ")),
    }
}

/// Returns a topic's retention as a person reads it.
fn retention(retention: &Retention) -> String {
    match retention {
        Retention::Forever => "keeps every event".to_owned(),
        Retention::Compact => "compacted: keeps the newest of each key".to_owned(),
        Retention::Period(seconds) => format!("keeps {} days", seconds / (24 * 60 * 60)),
    }
}

/// Returns a line for each WebAssembly component of `declaration` and what its imports reach:
/// new where `running` lacks it, changed where its grants differ.
fn grants(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let webassembly = declaration
        .components
        .iter()
        .filter(|(_, component)| component.source != Source::Native);
    webassembly
        .map(|(name, component)| {
            let held = running.and_then(|running| running.components.get(name));
            let mark = match held {
                None => Mark::New,
                Some(held) if held.grants != component.grants => Mark::Change,
                Some(_) => Mark::Same,
            };
            Line::new(
                mark,
                format!("{name} reaches {}", reached(&component.grants)),
            )
        })
        .collect()
}

/// Returns what `grants` reach, each kind after its name, or `nothing`.
fn reached(grants: &Grants) -> String {
    let mode = |mode: &Mode| match mode {
        Mode::Read => "read",
        Mode::Write => "write",
    };
    let listed = |items: Vec<String>| items.join(", ");
    let mut parts = Vec::new();
    if !grants.filesystem.is_empty() {
        let paths = grants
            .filesystem
            .iter()
            .map(|(path, how)| format!("{path} {}", mode(how)));
        parts.push(format!("filesystem {}", listed(paths.collect())));
    }
    if grants.state {
        parts.push("state".to_owned());
    }
    if !grants.sockets.listen.is_empty() {
        let ports = grants.sockets.listen.iter().map(u16::to_string);
        parts.push(format!("listen {}", listed(ports.collect())));
    }
    if !grants.sockets.loopback.is_empty() {
        let ports = grants.sockets.loopback.iter().map(u16::to_string);
        parts.push(format!("loopback {}", listed(ports.collect())));
    }
    if !grants.sockets.connect.is_empty() {
        parts.push(format!("connect {}", grants.sockets.connect.join(", ")));
    }
    if !grants.http.is_empty() {
        parts.push(format!("http {}", grants.http.join(", ")));
    }
    if !grants.proc.is_empty() {
        parts.push(format!("proc {}", grants.proc.join(", ")));
    }
    if grants.key {
        parts.push("key".to_owned());
    }
    if !grants.topics.is_empty() {
        let topics = grants.topics.iter().map(|(topic, uses)| {
            let uses: Vec<String> = uses.iter().map(ToString::to_string).collect();
            format!("{topic} {}", uses.join("+"))
        });
        parts.push(format!("topics {}", listed(topics.collect())));
    }
    if !grants.containers.is_empty() {
        let containers = grants
            .containers
            .iter()
            .map(|(name, how)| format!("{name} {}", mode(how)));
        parts.push(format!("containers {}", listed(containers.collect())));
    }
    if parts.is_empty() {
        "nothing".to_owned()
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use expect_test::{Expect, expect};
    use schema::declaration::{Machine, Platform, Use, World};
    use schema::nix::{Derivation, StorePath};

    use super::*;

    /// Returns `lines` as text, without colour.
    fn plain<'a>(lines: impl IntoIterator<Item = &'a Line>) -> String {
        lines
            .into_iter()
            .map(|line| format!("{}\n", anstream::adapter::strip_str(&line.to_string())))
            .collect()
    }

    fn check(lines: &[Line], expected: Expect) {
        expected.assert_eq(&plain(lines));
    }

    fn component(hosts: &[&str]) -> Component {
        Component {
            source: Source::Release,
            world: World::default(),
            hosts: hosts
                .iter()
                .map(|&host| host.parse().expect("a name"))
                .collect(),
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn host(key: u8) -> Host {
        Host {
            id: iroh_base::SecretKey::from_bytes(&[key; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::Aarch64Linux,
            system: None,
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        }
    }

    /// A locket of the host `exeter`, which runs `site` and `log`.
    fn declaration() -> Declaration {
        let mut log = component(&["exeter"]);
        log.source = Source::Native;
        Declaration {
            locket: Name::from_static("home"),
            serial: 1,
            hosts: BTreeMap::from([(Name::from_static("exeter"), host(1))]),
            logs: vec![Name::from_static("exeter")],
            objects: vec![Name::from_static("exeter")],
            builders: Vec::new(),
            edges: Vec::new(),
            components: BTreeMap::from([
                (Name::from_static("log"), log),
                (Name::from_static("site"), component(&["exeter"])),
            ]),
            topics: BTreeMap::from([(
                schema::TopicName::from_static("site:visit@1"),
                Retention::Compact,
            )]),
        }
    }

    // A first declaration is every host, component and topic new; a later one names what
    // changed, by the fields that differ, and counts what did not; serials are not compared.
    #[test]
    fn changes_name_each_host_and_component_by_what_differs() {
        let first = declaration();
        check(
            &changes(None, &first),
            expect![[r#"
                + host exeter: aarch64-linux
                + component log: on exeter
                + component site: on exeter
                + topic site:visit@1: compacted: keeps the newest of each key
            "#]],
        );
        let mut next = first.clone();
        next.serial = 2;
        let machine = Machine {
            provider: Name::from_static("google-cloud"),
            account: "acme".into(),
            settings: r#"{ zone = "europe-west4-a", disk = "50GiB" }"#.into(),
        };
        next.hosts.insert(
            Name::from_static("rome"),
            Host {
                machine: Some(machine),
                ..host(2)
            },
        );
        next.components.remove("log");
        next.edges = vec![Name::from_static("exeter")];
        let exeter = next.hosts.get_mut("exeter").expect("exeter");
        exeter.hostnames = BTreeMap::from([(
            "mail.example.org".to_owned(),
            BTreeMap::from([(25, 10025), (443, 10443)]),
        )]);
        let site = next.components.get_mut("site").expect("site");
        site.hosts.push(Name::from_static("rome"));
        site.memory = 2 << 20;
        check(
            &changes(Some(&first), &next),
            expect![[r#"
                ~ host exeter: hostnames
                + host rome: aarch64-linux, made by `google-cloud` in `acme` { zone = "europe-west4-a", disk = "50GiB" }
                - component log
                ~ component site: hosts, memory
                ~ edges: exeter
                + hostname mail.example.org on exeter: 25 → 10025, 443 → 10443
                = 1 topic unchanged
            "#]],
        );
        let mut same = first.clone();
        same.serial = 2;
        check(
            &changes(Some(&first), &same),
            expect![[r#"
                = 1 host unchanged
                = 2 components unchanged
                = 1 topic unchanged
            "#]],
        );
        assert!(super::same(&first, &same));
    }

    // Each WebAssembly component is shown with what each of its imports reaches.
    #[test]
    fn grants_show_what_each_component_reaches() {
        let mut declaration = declaration();
        let site = declaration.components.get_mut("site").expect("site");
        site.grants.filesystem.insert("/locket".into(), Mode::Read);
        site.grants.proc.push("nix".into());
        site.grants.topics.insert(
            schema::TopicName::from_static("site:visit@1"),
            [Use::Produce, Use::Read].into(),
        );
        site.grants.sockets.listen.push(5000);
        check(
            &grants(None, &declaration),
            expect![[r#"
                + site reaches filesystem /locket read; listen 5000; proc nix; topics site:visit@1 produce+read
            "#]],
        );
    }

    // Each store path the declaration states that the running one does not is built: a host's
    // system or an app's output, by its derivation on its platform.
    #[test]
    fn each_new_store_path_is_a_build() {
        let mut declaration = declaration();
        let built = |name: &str| Built {
            path: StorePath(format!(
                "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-{name}"
            )),
            derivation: Derivation {
                path: StorePath(format!(
                    "/nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-{name}.drv"
                )),
                platform: Platform::Aarch64Linux,
            },
        };
        let exeter = declaration.hosts.get_mut("exeter").expect("exeter");
        exeter.system = Some(built("system"));
        let running = declaration.clone();
        let site = declaration.components.get_mut("site").expect("site");
        site.source = Source::Store(built("site"));
        check(
            &builds(Some(&running), &declaration),
            expect![[r#"
                + build app site: /nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv on aarch64-linux
            "#]],
        );
    }
}
