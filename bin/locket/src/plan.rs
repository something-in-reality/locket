//! [`Plan`]: the changes a deploy will make, shown to the person before consent, and the
//! providers' changes it applies after consent.
//!
//! A plan contains the declaration's changes from the one the hosts run, every connection, each
//! provider's plan for the machines and buckets the files configure in its accounts, and each store
//! path a builder will build. The plan's [`Display`](fmt::Display) output is what the person reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::Result;
use identity::{Root, Seed};
use kernel::{Kernel, Message};
use manifest::{Account, Declared, Note};
use schema::Request;
use schema::declaration::{Built, Component, Declaration, Forward, Host, Source};
use schema::interface::infrastructure::BUCKET;
use schema::provider::{self, Change, bucket};
use schema::{Interface, Name, Retention};
use serde::Serialize;

use crate::Refusal;
use crate::deploy::{Observed, Prepared};
use crate::line::{Line, Mark, counted};
use crate::operator::{ASK, send};

/// Returns each account in `accounts` whose vendor's component in `command` exports `interface`.
pub(crate) fn accounts(
    command: &BTreeMap<Name, Component>,
    accounts: &BTreeSet<Account>,
    interface: &Interface,
) -> Vec<Account> {
    let exports = |vendor: &Name| {
        (command.get(vendor)).is_some_and(|component| component.instance.world.exports(interface))
    };
    (accounts.iter())
        .filter(|account| exports(&account.vendor))
        .cloned()
        .collect()
}

/// An account's plan for the buckets configured in it, or the error its provider returned instead.
#[derive(Debug, Clone)]
pub(crate) struct Planned {
    /// The account.
    pub(crate) asked: Account,
    /// The buckets configured in it.
    pub(crate) buckets: Vec<bucket::Bucket>,
    /// The provider's plan, or the error it returned instead.
    pub(crate) plan: schema::Result<Vec<Change>>,
}

impl Planned {
    /// Returns the changes of the plan: none if the provider returned an error instead.
    pub(crate) fn changes(&self) -> &[Change] {
        self.plan.as_deref().unwrap_or_default()
    }
}

/// The providers the operator's kernel asks: the kernel, the components it runs, and the
/// accounts the locket configures.
#[derive(Clone, Copy)]
pub(crate) struct Providers<'a> {
    /// The operator's kernel.
    pub(crate) kernel: &'a Kernel,
    /// The components it runs.
    pub(crate) command: &'a BTreeMap<Name, Component>,
    /// Each account the locket configures.
    pub(crate) accounts: &'a BTreeSet<Account>,
}

impl Providers<'_> {
    /// Returns the response of the provider of `asked` to `request`.
    async fn ask<R: Request + Clone>(
        &self,
        asked: &Account,
        request: &R,
    ) -> schema::Result<R::Response> {
        let message = || Message::from(request.clone());
        send(self.kernel, None, &asked.vendor, message, ASK).await
    }

    /// Returns the plan of each account in `configured` for the buckets configured in it.
    async fn plan(&self, configured: Vec<(Account, Vec<bucket::Bucket>)>) -> Vec<Planned> {
        let mut plans = Vec::with_capacity(configured.len());
        for (asked, buckets) in configured {
            let request = bucket::Plan {
                account: asked.provided(),
                buckets: buckets.clone(),
            };
            let plan = self.ask(&asked, &request).await;
            plans.push(Planned {
                asked,
                buckets,
                plan,
            });
        }
        plans
    }

    /// Returns each account in `configured` with the buckets configured in it, and each other
    /// account whose vendor's component in the command exports [`BUCKET`], with none.
    fn configured(
        &self,
        configured: &BTreeMap<Account, Vec<bucket::Bucket>>,
    ) -> Vec<(Account, Vec<bucket::Bucket>)> {
        let listed = accounts(self.command, self.accounts, &BUCKET).into_iter();
        let mut buckets: BTreeMap<Account, Vec<bucket::Bucket>> =
            listed.map(|asked| (asked, Vec::new())).collect();
        buckets.extend(configured.clone());
        buckets.into_iter().collect()
    }

    /// Returns `declared` as a declaration of serial 0, completed with the access that each
    /// bucket's provider returns for its writers, and each account whose provider returned an
    /// error, with the error.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Manifest`] if the access does not complete the declaration.
    pub(crate) async fn declaration(
        &self,
        root: &Seed<Root>,
        declared: &Declared,
    ) -> Result<(Declaration, Vec<(Account, schema::Error)>), Refusal> {
        let configured = self.configured(&declared.buckets);
        let (accessed, unaccessed) = self.access(&configured).await;
        let declaration = declared.declaration(root, &accessed);
        Ok((declaration.map_err(Refusal::Manifest)?, unaccessed))
    }

    /// Returns the access each bucket's writer needs, for each account in `buckets` that
    /// configures a bucket, and each account whose provider returned an error, with the error.
    async fn access(
        &self,
        buckets: &[(Account, Vec<bucket::Bucket>)],
    ) -> (Vec<bucket::BucketAccess>, Vec<(Account, schema::Error)>) {
        let mut accessed = Vec::new();
        let mut unaccessed = Vec::new();
        for (asked, buckets) in buckets.iter().filter(|(_, buckets)| !buckets.is_empty()) {
            let request = bucket::Access {
                account: asked.provided(),
                buckets: buckets.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(access) => accessed.extend(access),
                Err(error) => unaccessed.push((asked.clone(), error)),
            }
        }
        (accessed, unaccessed)
    }

    /// Asks the provider of `planned`'s account to plan again and apply `change`, and returns its
    /// answer.
    pub(crate) async fn apply(
        &self,
        planned: &Planned,
        change: &Change,
    ) -> schema::Result<provider::Outcome> {
        let request = bucket::Apply {
            account: planned.asked.provided(),
            buckets: planned.buckets.clone(),
            consented: change.clone(),
        };
        self.ask(&planned.asked, &request).await
    }
}

/// The changes a deploy will make, shown to the person before consent.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    /// The notes from the files, shown to the person.
    pub(crate) notes: Vec<Note>,
    /// The declaration the hosts run; `None` before the locket's first deploy.
    pub(crate) running: Option<Declaration>,
    /// The new declaration.
    pub(crate) declaration: Declaration,
    /// Each provider's plan of an account's buckets.
    pub(crate) planned: Vec<Planned>,
    /// Each account whose provider returned an error for its buckets' access, with the error.
    pub(crate) unaccessed: Vec<(Account, schema::Error)>,
}

impl Plan {
    /// Returns the plan for the files `prepared` and the state `observed`, with the root key
    /// `root`, asking each provider through `providers`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Manifest`] before any provider is asked if the files do not continue
    /// the database's history ([`Locket::continues`](manifest::Locket::continues)), and if the
    /// buckets' access does not complete the declaration.
    pub(crate) async fn ask(
        providers: Providers<'_>,
        root: &Seed<Root>,
        observed: &Observed,
        prepared: &Prepared,
    ) -> Result<Plan, Refusal> {
        (prepared.directory.files.locket)
            .continues(observed.declaration())
            .map_err(Refusal::Manifest)?;
        let declared = &prepared.declared;
        let configured = providers.configured(&declared.buckets);
        let planned = providers.plan(configured).await;
        let (mut declaration, unaccessed) = providers.declaration(root, declared).await?;
        declaration.serial = (observed.declaration()).map_or(1, |running| running.serial + 1);
        Ok(Plan {
            notes: declared.notes.clone(),
            running: observed.declaration().cloned(),
            declaration,
            planned,
            unaccessed,
        })
    }

    /// Returns whether the declaration differs from the one the hosts run, ignoring the serial.
    #[must_use]
    pub(crate) fn declares(&self) -> bool {
        !self
            .running
            .as_ref()
            .is_some_and(|running| same(running, &self.declaration))
    }

    /// Returns whether the plan changes anything: the declaration, or a provider's account.
    #[must_use]
    pub(crate) fn changes(&self) -> bool {
        self.declares()
            || self
                .planned
                .iter()
                .any(|planned| !planned.changes().is_empty())
    }

    /// Returns whether a provider failed to return a plan or a bucket's access.
    #[must_use]
    pub(crate) fn failed(&self) -> bool {
        !self.unaccessed.is_empty() || self.planned.iter().any(|planned| planned.plan.is_err())
    }

    /// Returns the confirmation question for the plan, naming each machine that a host no longer has,
    /// or has elsewhere.
    #[must_use]
    pub(crate) fn question(&self) -> String {
        let running = self.running.iter().flat_map(|running| &running.hosts);
        let deleted = running.filter(|(name, host)| {
            let place = |host: &Host| {
                let machine = host.machine.as_ref()?;
                Some((
                    machine.provider.clone(),
                    machine.place.clone(),
                    host.platform,
                ))
            };
            let (before, after) = (
                place(host),
                self.declaration.hosts.get(*name).and_then(place),
            );
            before.is_some() && before != after
        });
        let deleted: Vec<String> = deleted.map(|(name, _)| format!("`{name}`")).collect();
        match deleted.as_slice() {
            [] => "apply these changes?".to_owned(),
            deleted => format!(
                "apply these changes and delete the machines {}, with their disks?",
                deleted.join(", ")
            ),
        }
    }
}

impl fmt::Display for Plan {
    /// Writes the plan, one item per line: the notes from the files, each component that
    /// becomes `root` on its hosts, the declaration's changes, each provider's changes or its
    /// error, and each store path a builder will build.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut lines: Vec<Line> = self
            .notes
            .iter()
            .map(|note| Line::warning(note.to_string()))
            .collect();
        lines.extend(roots(self.running.as_ref(), &self.declaration));
        lines.extend(changes(self.running.as_ref(), &self.declaration));
        lines.extend(self.unaccessed.iter().map(|(asked, error)| {
            Line::error(format!("failed to get bucket access in {asked}: {error}"))
        }));
        lines.extend(self.planned.iter().flat_map(planned));
        lines.extend(builds(self.running.as_ref(), &self.declaration));
        for line in lines {
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

/// Returns a line for each change in `planned`, or one line with its provider's error.
pub(crate) fn planned(planned: &Planned) -> Vec<Line> {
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
                Line::change(mark, format!("{account}: {subject}"))
            })
            .collect(),
        Err(error) => vec![Line::error(format!("failed to plan {account}: {error}"))],
    }
}

/// Returns whether `a` and `b` are equal, ignoring their serials.
fn same(a: &Declaration, b: &Declaration) -> bool {
    Declaration {
        serial: b.serial,
        ..a.clone()
    } == *b
}

/// Returns a line for each store path in `declaration` that a builder builds and `running` does
/// not contain: each host's system and each app's output, with the derivation and its platform.
fn builds(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let outputs = |declaration: &Declaration| -> BTreeMap<String, Built> {
        let systems = (declaration.hosts.iter())
            .filter_map(|(name, host)| Some((format!("system for {name}"), host.system.clone()?)));
        let apps = (declaration.components.iter()).filter_map(|(name, component)| match &component
            .instance
            .source
        {
            Source::Store(built) => Some((format!("app {name}"), built.clone())),
            Source::Native | Source::Release => None,
        });
        systems.chain(apps).collect()
    };
    let existing: BTreeSet<Built> = running
        .map(outputs)
        .unwrap_or_default()
        .into_values()
        .collect();
    outputs(declaration)
        .into_iter()
        .filter(|(_, built)| !existing.contains(built))
        .map(|(of, built)| {
            let derivation = &built.derivation;
            Line::change(
                Mark::New,
                format!("build {of}: {} on {}", derivation.path, derivation.platform),
            )
        })
        .collect()
}

/// Returns the changes from `running`, the declaration the hosts run (if any), to `declaration`, as
/// one diff of their [`parts`]: each part added, with its text; removed; or changed, with the
/// fields that differ, or its new text if it has none. The unchanged parts are counted by kind.
/// Serials are not compared.
fn changes(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let (old, new) = (running.map(parts).unwrap_or_default(), parts(declaration));
    let keys: BTreeSet<&(Kind, String)> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    let mut unchanged = BTreeMap::<Kind, usize>::new();
    for key @ (kind, name) in keys {
        let label = kind
            .noun()
            .map_or_else(|| name.clone(), |noun| format!("{noun} {name}"));
        let line = match (old.get(key), new.get(key)) {
            (None, Some(new)) => Line::change(Mark::New, format!("{label}: {}", new.text)),
            (Some(_), None) => Line::change(Mark::Remove, label),
            (Some(was), Some(new)) if was != new => {
                let differ: Vec<&str> = (new.fields.iter())
                    .filter(|(field, value)| was.fields.get(*field) != Some(*value))
                    .map(|(field, _)| field.as_str())
                    .collect();
                let text = if differ.is_empty() {
                    new.text.clone()
                } else {
                    differ.join(", ")
                };
                Line::change(Mark::Change, format!("{label}: {text}"))
            }
            _ => {
                *unchanged.entry(*kind).or_default() += 1;
                continue;
            }
        };
        lines.push(line);
    }
    for (kind, count) in unchanged {
        if let Some(noun) = kind.noun() {
            let text = format!("{} unchanged", counted(count, noun));
            lines.push(Line::change(Mark::Same, text));
        }
    }
    lines
}

/// Returns a line for each component that is `root` on its hosts in `declaration`
/// ([`World::is_root`](schema::declaration::World::is_root)), and is not in `running`, the declaration
/// the hosts run (if any).
fn roots(running: Option<&Declaration>, declaration: &Declaration) -> Vec<Line> {
    let root = |declaration: &Declaration, name: &Name| {
        let component = declaration.components.get(name);
        component.is_some_and(|component| component.instance.world.is_root())
    };
    (declaration.components.keys())
        .filter(|name| root(declaration, name) && !running.is_some_and(|old| root(old, name)))
        .map(|name| Line::change(Mark::New, format!("component {name}: root")))
        .collect()
}

/// A kind of part of a declaration, in the order a plan shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Host,
    Component,
    Account,
    Topic,
    /// The hosts that a part of the locket runs on.
    Place,
    Hostname,
}

impl Kind {
    /// Returns the noun that names a part of this kind before its name, and counts the unchanged
    /// ones, or `None` for a place, which is named alone and not counted.
    fn noun(self) -> Option<&'static str> {
        match self {
            Kind::Host => Some("host"),
            Kind::Component => Some("component"),
            Kind::Account => Some("account"),
            Kind::Topic => Some("topic"),
            Kind::Place => None,
            Kind::Hostname => Some("hostname"),
        }
    }
}

/// A part of a declaration as a plan shows it: the text a person reads, and, for a host or a
/// component, its fields by name, so that a change names the fields that differ.
#[derive(Debug, PartialEq)]
struct Part {
    text: String,
    fields: serde_json::Map<String, serde_json::Value>,
}

impl Part {
    /// Returns a part that is shown as `text` and has no fields.
    fn text(text: String) -> Part {
        Part {
            text,
            fields: serde_json::Map::new(),
        }
    }
}

/// Returns each part of `declaration` that a plan shows, by kind and name: each host, component,
/// account of a vendor and topic; the hosts of the database, the builder and the edge; and each
/// hostname a host serves, named with its host.
fn parts(declaration: &Declaration) -> BTreeMap<(Kind, String), Part> {
    let mut parts = BTreeMap::new();
    for (name, host) in &declaration.hosts {
        let part = Part {
            text: host_summary(host),
            fields: fields(host),
        };
        parts.insert((Kind::Host, name.to_string()), part);
        for (hostname, ports) in &host.serve {
            let served = format!("{hostname} on {name}");
            parts.insert((Kind::Hostname, served), Part::text(forwards(ports)));
        }
    }
    for (name, component) in &declaration.components {
        let mut named = fields(component);
        named.remove("instance");
        named.remove("topics");
        named.extend(fields(&component.instance));
        let part = Part {
            text: placement(component),
            fields: named,
        };
        parts.insert((Kind::Component, name.to_string()), part);
    }
    for (vendor, accounts) in &declaration.accounts {
        for (name, settings) in accounts {
            let part = Part {
                text: settings.clone(),
                fields: serde_json::from_str(settings).unwrap_or_default(),
            };
            parts.insert((Kind::Account, format!("{vendor} {name}")), part);
        }
    }
    for (topic, kept) in declaration.topics() {
        parts.insert(
            (Kind::Topic, topic.to_string()),
            Part::text(retention(&kept)),
        );
    }
    let places = [
        ("database", Some(&declaration.database)),
        ("builder", Some(&declaration.builder.host)),
        ("edge", declaration.edge.as_ref()),
    ];
    let placed = places
        .into_iter()
        .filter_map(|(place, host)| Some((place, host?)));
    parts.extend(placed.map(|(place, host)| {
        (
            (Kind::Place, place.to_owned()),
            Part::text(host.to_string()),
        )
    }));
    parts
}

/// Returns the fields of `value` by name, or none if it is not a struct.
///
/// # Panics
///
/// Panics if `value` does not serialize to JSON, which only a map whose keys are not strings or
/// numbers causes.
fn fields(value: &impl Serialize) -> serde_json::Map<String, serde_json::Value> {
    let value = serde_json::to_value(value).expect("a declaration's maps are keyed by names");
    match value {
        serde_json::Value::Object(fields) => fields,
        _ => serde_json::Map::new(),
    }
}

/// Returns each public port of a hostname mapped to the host's port, with where TLS ends, and
/// `proxy` where a PROXY header comes first: `25 → 10025 raw proxy, 993 → 1993 terminate proxy`.
fn forwards(ports: &BTreeMap<u16, Forward>) -> String {
    let forward = |(port, to): (&u16, &Forward)| {
        let proxy = if to.proxy { " proxy" } else { "" };
        format!("{port} → {} {}{proxy}", to.port, to.tls)
    };
    ports.iter().map(forward).collect::<Vec<_>>().join(", ")
}

/// Returns a new host's platform, and the provider, account and settings of its machine.
fn host_summary(host: &Host) -> String {
    let platform = host.platform.as_str();
    let Some(machine) = &host.machine else {
        return platform.to_owned();
    };
    let (provider, place) = (&machine.provider, &machine.place);
    format!("{platform} on {provider} {place} {}", machine.settings)
}

/// Returns where a new component runs: on its hosts, and at the operator's site.
fn placement(component: &Component) -> String {
    let hosts = (!component.hosts.is_empty()).then(|| format!("on {}", component.hosts.join(", ")));
    let operator = component.operator.then_some("at the operator's site");
    match (hosts, operator) {
        (Some(hosts), Some(operator)) => format!("{hosts} and {operator}"),
        (Some(hosts), None) => hosts,
        (None, Some(operator)) => operator.to_owned(),
        (None, None) => "on no host".to_owned(),
    }
}

/// Returns a topic's retention as display text.
fn retention(retention: &Retention) -> String {
    match retention {
        Retention::Forever => "kept forever".to_owned(),
        Retention::Compact => "compacted to the newest event per key".to_owned(),
        Retention::Period(seconds) => format!("kept {} days", seconds / (24 * 60 * 60)),
    }
}

#[cfg(test)]
mod tests {
    use schema::Name;
    use schema::interface::programs::UNSAFE;
    use schema::test::{GUEST, LAPTOP, SITE};

    use super::{changes, roots};
    use crate::line::{Line, Mark};

    #[test]
    fn a_plan_says_which_component_becomes_root() {
        let running = schema::test::declaration();
        let mut declaration = running.clone();
        let site = declaration.components.get_mut(&SITE).expect("site");
        site.instance.world.imports.push(UNSAFE);
        let root = Line::change(Mark::New, "component site: root");
        assert_eq!(roots(Some(&running), &declaration), [root]);
        assert_eq!(roots(Some(&declaration), &declaration), []);
        assert_eq!(roots(Some(&declaration), &running), []);
    }

    #[test]
    fn the_declarations_diff_names_each_changed_field_and_part() {
        let account = |settings: &str| {
            let zone = [("example.org".to_owned(), settings.to_owned())];
            [(Name::from_static("cloudflare"), zone.into())].into()
        };
        let mut running = schema::test::declaration();
        running.accounts = account(r#"{"bot-management":{},"settings":{"ssl":"full"}}"#);
        let mut declaration = running.clone();
        declaration.accounts = account(r#"{"bot-management":{},"settings":{"ssl":"strict"}}"#);
        let guest = declaration.hosts.get_mut(&GUEST).expect("guest");
        guest.system = None;
        declaration.builder.host = LAPTOP;
        let lines = changes(Some(&running), &declaration);
        let changed: Vec<&Line> = (lines.iter())
            .filter(|line| !matches!(line, Line::Change(Mark::Same, _)))
            .collect();
        let expected = [
            Line::change(Mark::Change, "host guest: system"),
            Line::change(Mark::Change, "account cloudflare example.org: settings"),
            Line::change(Mark::Change, "builder: laptop"),
        ];
        assert_eq!(changed, expected.iter().collect::<Vec<_>>());
    }
}
