//! [`Accounts`]: the accounts section of `deploy`, which needs the root seed and `accounts/`, and
//! for a Google Cloud project the locket's cloud hosts, which declare its resources, with their
//! boot disks ([`Disks`]). It reads what each account holds, prints under each account's heading
//! what is new, what changes and what is removed, with each note of the plan, and makes the
//! changes still as shown. A resource is named below its account: its path with `/` as a space
//! and its kind's `_` as a space, as `dns record TXT example.org`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use identity::{Root, Seed};
use provision::{ACCOUNTS, Change, Entry, Outcome, Provider, Resource, Subject};

use crate::create::Disks;
use crate::layout::{Count, Detail, Heading, Layout, Line, Mark, Name, Table};
use crate::live::{Bar, Live};

/// What the locket's evaluation and the log give the accounts section: the records the locket's
/// modules state, what each host requires of the accounts, and the Resend domains each host's
/// previous system sent from, by name.
#[derive(Debug, Default)]
pub(super) struct Required {
    pub(super) records: provision::dns::Records,
    pub(super) requirements: BTreeMap<identity::Name, provision::Requirements>,
    pub(super) previous: declaration::Previous,
}

/// The accounts section's plan: the accounts, and what each holds against its declaration.
#[derive(Debug)]
pub(super) struct Accounts<'a> {
    accounts: provision::Accounts<'a>,
    plan: provision::Plan,
}

impl<'a> Accounts<'a> {
    /// Reads the accounts `accounts/` declares in the declaration `infrastructure`,
    /// each provider's token opened under `root`, the resources `hosts` declare,
    /// with their disks given by `disks`, and plans them against what each account holds.
    /// Without an evaluated locket, no project is read. Refuses the plan when it fails
    /// the instance of a cloud host, as the project does when it keeps no image the host boots
    /// and this machine cannot build one ([`Disks::unbuildable`]), so nothing is made in its
    /// project.
    ///
    /// # Errors
    ///
    /// `accounts/` failing to read, an account's files breaking their provider's grammar, a
    /// cloud host naming a project `accounts/` does not declare, and a cloud host's instance the
    /// plan fails.
    pub(super) async fn plan(
        infrastructure: &Path,
        root: &Seed<Root>,
        hosts: declaration::Hosts<'_>,
        disks: Option<&'a Disks<'a>>,
        layout: &Layout,
        live: &Live,
    ) -> Result<Accounts<'a>> {
        let images = disks.map(|disks| disks as &'a dyn provision::Images);
        let accounts =
            declaration::accounts(infrastructure, root, hosts, images).with_context(|| {
                format!(
                    "failed to read `{}`",
                    infrastructure.join(ACCOUNTS).display()
                )
            })?;
        let plan = accounts.plan_with(reading(&accounts, layout, live)).await;
        let accounts = Accounts { accounts, plan };
        accounts.imaged()?;
        Ok(accounts)
    }

    /// Returns the cloud hosts whose instance the plan creates: each instance not held.
    pub(super) fn created(&self) -> BTreeSet<identity::Name> {
        self.instances(|change| matches!(change, Change::Create(_)))
    }

    /// Returns the cloud hosts whose instance the plan creates, replaces or sets: each is down
    /// or booting while its change is made, and answers once it runs.
    pub(super) fn restarted(&self) -> BTreeSet<identity::Name> {
        self.instances(|change| {
            matches!(
                change,
                Change::Create(_) | Change::Update { .. } | Change::Replace { .. }
            )
        })
    }

    /// Refuses the plan when it fails the instance of a cloud host: the project's provider says
    /// why, as when this machine cannot give the image the host boots.
    ///
    /// # Errors
    ///
    /// The first such instance, with why it fails.
    fn imaged(&self) -> Result<()> {
        let failed = self.plan.entries().iter().find_map(|entry| {
            let Change::Failed(failure) = &entry.change else {
                return None;
            };
            let provision::Kind::GoogleCloud(kind) = &entry.resource.kind else {
                return None;
            };
            kind.host().map(|_| failure)
        });
        match failed {
            Some(failure) => bail!("{}", failure.message()),
            None => Ok(()),
        }
    }

    /// Returns the cloud hosts whose instance imports the image this machine gives.
    pub(super) fn imports(&self) -> BTreeSet<identity::Name> {
        let imports = self.plan.imports().iter();
        imports
            .filter_map(|kind| match kind {
                provision::Kind::GoogleCloud(kind) => kind.host()?.parse().ok(),
                _ => None,
            })
            .collect()
    }

    /// Returns the cloud hosts whose instance's change `changes` holds of.
    fn instances(&self, changes: impl Fn(&Change) -> bool) -> BTreeSet<identity::Name> {
        let entries = self.plan.entries().iter();
        entries
            .filter(|entry| changes(&entry.change))
            .filter_map(|entry| match &entry.resource.kind {
                provision::Kind::GoogleCloud(kind) => kind.host()?.parse().ok(),
                _ => None,
            })
            .collect()
    }

    /// Returns the lines of each account, by its heading, `<provider> · <account>`: each
    /// resource that is new, changes, is undeclared or failed, with its notes, ordered by mark
    /// and name; why a provider or an account could not be read; and each note of an account, or
    /// of a resource otherwise unchanged. An account whose resources are all unchanged and that
    /// holds no note has no lines. Returns beside them the line of each note of a provider.
    fn accounts(&self) -> (BTreeMap<String, Vec<Line>>, Vec<Line>) {
        let providers = self
            .plan
            .notes()
            .iter()
            .filter(|(subject, _)| matches!(subject, Subject::Provider(_)))
            .map(|(_, text)| Line::new(Mark::Left, Name::default()).with(Detail::text(text)))
            .collect();
        let mut notes: BTreeMap<&Subject, Vec<&str>> = BTreeMap::new();
        for (subject, text) in self.plan.notes() {
            if !matches!(subject, Subject::Provider(_)) {
                notes.entry(subject).or_default().push(text);
            }
        }
        let mut accounts: BTreeMap<String, Vec<Line>> = BTreeMap::new();
        let entries = self.plan.entries().iter();
        for entry in entries.filter(|entry| entry.change != Change::Unchanged) {
            let noted = notes.remove(&Subject::Resource(entry.resource.clone()));
            let line = noted
                .into_iter()
                .flatten()
                .fold(planned(entry), |line, text| line.with(Detail::text(text)));
            accounts
                .entry(heading(&entry.resource))
                .or_default()
                .push(line);
        }
        let unread = self.plan.unread().iter();
        let unread = unread.map(|(subject, why)| (subject, Mark::Failed, why.message()));
        let notes = notes.into_iter().flat_map(|(subject, texts)| {
            texts
                .into_iter()
                .map(move |text| (subject, Mark::Left, text))
        });
        for (subject, mark, text) in unread.chain(notes) {
            let (heading, name) = place(subject);
            let line = Line::new(mark, name).with(Detail::text(text));
            accounts.entry(heading).or_default().push(line);
        }
        for lines in accounts.values_mut() {
            lines.sort_by(|one, two| (one.mark, &one.name).cmp(&(two.mark, &two.name)));
        }
        (accounts, providers)
    }

    /// Returns the table of every account's lines, laid out for `layout`.
    pub(super) fn table(&self, layout: &Layout) -> Table {
        let (accounts, providers) = self.accounts();
        let lines = accounts.values().flatten().chain(&providers);
        layout.table(lines.map(|line| &line.name))
    }

    /// Returns the section's count: the mark of each resource, and a failure for each provider or
    /// account that could not be read.
    pub(super) fn count(&self) -> Count {
        let entries = self.plan.entries().iter();
        let marks = entries.map(|entry| Mark::from(&entry.change));
        let unread = self.plan.unread().iter().map(|_| Mark::Failed);
        marks.chain(unread).collect()
    }

    /// Returns the section laid out for `layout`: each account's heading and lines, a blank line
    /// between them, or `accounts  <count> unchanged` when no account has a line; then each
    /// provider's note. Nothing when no account is declared.
    pub(super) fn render(&self, layout: &Layout) -> String {
        if self.plan.entries().is_empty() && self.plan.unread().is_empty() {
            return String::new();
        }
        let table = self.table(layout);
        let (accounts, providers) = self.accounts();
        let lines = |lines: &[Line]| -> String {
            lines.iter().map(|line| table.line(line) + "\n").collect()
        };
        let providers = lines(&providers);
        if accounts.is_empty() {
            let unchanged = self.count().of(Mark::Unchanged);
            return format!(
                "{}  {unchanged} unchanged\n{providers}",
                Heading("accounts")
            );
        }
        let accounts: Vec<String> = accounts
            .iter()
            .map(|(heading, account)| format!("{}\n{}", Heading(heading), lines(account)))
            .collect();
        let providers = if providers.is_empty() {
            providers
        } else {
            format!("\n{providers}")
        };
        format!("{}{providers}", accounts.join("\n"))
    }

    /// Returns whether the section printed a failed line: a provider or an account that could
    /// not be read, or a resource whose plan failed.
    pub(super) fn failed(&self) -> bool {
        !self.plan.unread().is_empty()
            || self
                .plan
                .entries()
                .iter()
                .any(|entry| matches!(entry.change, Change::Failed(_)))
    }

    /// Plans again and makes the plan's changes still as shown, with a bar in `live` while the
    /// pass runs, printing a line of each change made and of each resource changed since the
    /// plan, laid out for `layout`. Returns the count of each change's outcome, and each Resend
    /// domain whose planned removal the pass did not make: a domain only a host's previous system
    /// sends from is removed with that system's key, which the next `Declaration` no longer holds.
    ///
    /// # Errors
    ///
    /// A change failing, which stops its account at its step; a kind whose plan holds a failure;
    /// an account unread; a resource changed since the plan.
    pub(super) async fn publish(
        self,
        layout: &Layout,
        live: &Live,
    ) -> (Result<Count>, Vec<Resource>) {
        let table = self.table(layout);
        let making = |entry: &Entry| live.bar(table, &name(&entry.resource), phase(&entry.change));
        let mut removals: BTreeSet<Resource> = self
            .plan
            .entries()
            .iter()
            .filter(|entry| {
                matches!(entry.change, Change::Remove(_))
                    && entry.resource.kind.provider() == Provider::Resend
            })
            .map(|entry| entry.resource.clone())
            .collect();
        let mut marks = Vec::new();
        let report = |resource: &Resource, made: Outcome| {
            if matches!(made, Outcome::Made(..) | Outcome::Absent(_)) {
                removals.remove(resource);
            }
            let line = outcome(resource, made);
            marks.push(line.mark);
            live.print(&table.line(&line));
        };
        let reading = reading(&self.accounts, layout, live);
        let passed = self
            .accounts
            .pass_with(&self.plan, reading, making, report)
            .await;
        let count = passed
            .map(|()| marks.into_iter().collect())
            .map_err(Into::into);
        (count, removals.into_iter().collect())
    }
}

/// Returns what an account's read holds while it is read: a bar of the account in `live`, named
/// as its heading, among the bars of the accounts `accounts` declares.
fn reading<'a>(
    accounts: &provision::Accounts<'_>,
    layout: &Layout,
    live: &'a Live,
) -> impl Fn(Provider, &str) -> Bar + use<'a> {
    let named =
        |provider: Provider, account: &str| Name::from(format!("{provider} · {account}").as_str());
    let names: Vec<Name> = accounts
        .accounts()
        .map(|(provider, account)| named(provider, account))
        .collect();
    let table = layout.table(&names);
    move |provider, account| live.bar(table, &named(provider, account), "reading")
}

/// Returns the phase of a resource whose `change` is being made.
fn phase(change: &Change) -> &'static str {
    match change {
        Change::Create(_) => "creating",
        Change::Update { .. } => "updating",
        Change::Replace { .. } => "replacing",
        Change::Remove(_) => "removing",
        Change::Pending { .. } | Change::Unchanged | Change::Failed(_) => "working",
    }
}

impl From<&Change> for Mark {
    fn from(change: &Change) -> Mark {
        match change {
            Change::Unchanged => Mark::Unchanged,
            Change::Create(_) | Change::Pending { held: None, .. } => Mark::New,
            Change::Update { .. } | Change::Replace { .. } | Change::Pending { .. } => Mark::Change,
            Change::Remove(_) => Mark::Remove,
            Change::Failed(_) => Mark::Failed,
        }
    }
}

/// Returns the heading and the name of the plan's subject `subject`: the heading `<provider>`,
/// or `<provider> · <account>`; the name below it, empty for a provider or an account, and a
/// resource's as [`name`] names it.
fn place(subject: &Subject) -> (String, Name) {
    match subject {
        Subject::Provider(provider) => (provider.to_string(), Name::default()),
        Subject::Account(provider, account) => (format!("{provider} · {account}"), Name::default()),
        Subject::Resource(resource) => (heading(resource), name(resource)),
    }
}

/// Returns `resource`'s account heading: `<provider> · <account>`.
fn heading(resource: &Resource) -> String {
    format!("{} · {}", resource.kind.provider(), resource.account)
}

/// Returns `resource`'s name below its account: its kind's name with `_` as a space, and its key
/// with `/` as a space.
fn name(resource: &Resource) -> Name {
    let kind = &resource.kind;
    Name::new(kind.name().replace('_', " "), kind.key().replace('/', " "))
}

/// Returns the line `diff` prints of `entry`: the fields a new resource is created with, each
/// field that changes as held and declared, the field's name left out of a resource that holds
/// that field alone, what a removed resource holds, the known fields of a pending one, or why it
/// fails, a field that is none left out, as is a record's comment from a host or the locket;
/// then `from <host>` of a record a host states or derives, or `from the locket` of one the
/// locket's modules state, whose mark the fields leave out; then what the change does, or what
/// a pending one waits on.
fn planned(entry: &Entry) -> Line {
    let fields = |fields: &BTreeMap<String, serde_json::Value>| {
        let shown = fields
            .iter()
            .filter(|(field, value)| {
                !value.is_null() && (*field != "comment" || entry.origin().is_none())
            })
            .map(|(field, value)| (field.clone(), provision::text(value)));
        Detail::Fields(shown.collect())
    };
    let effect = || entry.effect().map(Detail::text);
    let (shown, then) = match &entry.change {
        Change::Unchanged => (None, None),
        Change::Create(created) => (Some(fields(created)), None),
        Change::Update { held, differences }
        | Change::Replace {
            held, differences, ..
        } => {
            let single = match differences.as_slice() {
                [difference] => held.fields.keys().all(|field| *field == difference.field),
                _ => false,
            };
            let changes = differences.iter().map(|difference| {
                let field = if single { "" } else { &difference.field };
                let held = provision::text(&difference.held);
                let declared = provision::text(&difference.declared);
                (field.to_owned(), held, declared)
            });
            (Some(Detail::Changes(changes.collect())), effect())
        }
        Change::Remove(held) => (Some(fields(&held.fields)), effect()),
        Change::Pending { fields: known, .. } => {
            (Some(fields(known)), Some(Detail::text(entry.detail())))
        }
        Change::Failed(failure) => (Some(Detail::text(failure.message())), None),
    };
    let from = entry
        .origin()
        .map(|origin| Detail::text(format!("from {origin}")));
    [shown, from, then].into_iter().flatten().fold(
        Line::new(Mark::from(&entry.change), name(&entry.resource)),
        Line::with,
    )
}

/// Returns the line of a change the pass reports as `made`: failed with why; left with why;
/// absent, its removal found made, left with `absent` before why; and done for a change made.
pub(super) fn outcome(resource: &Resource, made: Outcome) -> Line {
    let name = name(resource);
    match made {
        Outcome::Failed(failure) => {
            Line::new(Mark::Failed, name).with(Detail::Text(failure.to_string()))
        }
        Outcome::Left(why) => Line::new(Mark::Left, name).with(Detail::Text(why)),
        Outcome::Absent(why) => {
            Line::new(Mark::Left, name).with(Detail::Text(format!("absent {why}")))
        }
        Outcome::Made(..) => Line::new(Mark::Done, name),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::BTreeMap;
    use std::io;

    use provision::forge::{self, Forge};
    use provision::{
        Declared, Failure, Held, Kind, Listed, Listing, Provider, Source, cloudflare, google_cloud,
    };
    use serde_json::{Value as Json, json};

    use super::*;

    fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    /// The zone of the fixtures.
    const ZONE: &str = "esther-research.org";

    /// The TXT record's content, as long as the one that widened every line.
    pub(in crate::deploy) const VERIFICATION: &str =
        "\"google-site-verification=NhmJ3sOM0Ewtlb2F9DEd5v85qArUdsqt7BOJXXBYGGI\"";

    /// Returns the zone's resource of `kind`.
    pub(in crate::deploy) fn zone(kind: cloudflare::Kind) -> Resource {
        Resource {
            account: String::from(ZONE),
            kind: Kind::Cloudflare(kind),
        }
    }

    /// Returns the zone's setting `id`.
    pub(in crate::deploy) fn setting(id: &str) -> Resource {
        zone(cloudflare::Kind::Setting { id: id.into() })
    }

    /// Returns the zone's TXT record at its apex, alone at its type and name, so keyed without
    /// its content, [`VERIFICATION`].
    pub(in crate::deploy) fn verification() -> Resource {
        zone(cloudflare::Kind::DnsRecord {
            r#type: "TXT".into(),
            name: ZONE.into(),
            content: None,
        })
    }

    fn fields(value: Json) -> BTreeMap<String, Json> {
        serde_json::from_value(value).expect("fields")
    }

    /// The accounts of the owner's run: one Cloudflare zone, whose TXT record is new, whose bot
    /// management changes two fields and three settings one each, and two resources unchanged.
    pub(in crate::deploy) fn esther() -> Accounts<'static> {
        let record = zone(cloudflare::Kind::DnsRecord {
            r#type: "A".into(),
            name: ZONE.into(),
            content: Some("192.0.2.1".into()),
        });
        let bot = zone(cloudflare::Kind::BotManagement);
        let declared = BTreeMap::from([
            (
                verification(),
                fields(json!({ "content": VERIFICATION, "proxied": false, "ttl": 3600 })),
            ),
            (
                bot.clone(),
                fields(json!({ "ai_training": "disallow", "ai_user": "only_on_ad_pages" })),
            ),
            (
                setting("always_use_https"),
                fields(json!({ "value": "on" })),
            ),
            (
                setting("min_tls_version"),
                fields(json!({ "value": "1.2" })),
            ),
            (setting("ssl"), fields(json!({ "value": "strict" }))),
            (setting("brotli"), fields(json!({ "value": "on" }))),
            (record.clone(), BTreeMap::new()),
        ]);
        let listed = |resource: &Resource, value: Json| Listed {
            kind: resource.kind.clone(),
            id: resource.to_string(),
            fields: fields(value),
        };
        let held = vec![
            listed(
                &bot,
                json!({ "ai_training": "disabled", "ai_user": "disabled" }),
            ),
            listed(&setting("always_use_https"), json!({ "value": "off" })),
            listed(&setting("min_tls_version"), json!({ "value": "1.0" })),
            listed(&setting("ssl"), json!({ "value": "full" })),
            listed(&setting("brotli"), json!({ "value": "on" })),
            listed(
                &record,
                json!({ "ttl": 1, "proxied": false, "comment": null }),
            ),
        ];
        let accounts = BTreeMap::from([(String::from(ZONE), Ok(held.into()))]);
        let held = Held::from([(Provider::Cloudflare, Ok(accounts))]);
        let declaration = Declared::new([]).expect("no account");
        Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(&declared, &held),
        }
    }

    /// Accounts of one GitHub owner whose plan creates a repository and whose token does not
    /// open, so a pass of them reads nothing and fails the section.
    pub(in crate::deploy) fn unopened() -> Accounts<'static> {
        let declaration = Declared::new([Source {
            provider: "github",
            account: "012-dev",
            text: "[repositories.website]\ndescription = \"012.dev\"",
        }])
        .expect("the declaration");
        let held = Held::from([(
            Provider::Forge(Forge::Github),
            Ok(BTreeMap::from([(
                String::from("012-dev"),
                Ok(Listing::default()),
            )])),
        )]);
        Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        }
    }

    /// Accounts with no account.
    pub(in crate::deploy) fn empty() -> Accounts<'static> {
        let declaration = Declared::new([]).expect("no account");
        Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::default(),
        }
    }

    // A resource is named below its account, its kind's `_` and its path's `/` as spaces.
    #[test]
    fn a_resource_is_named_below_its_account() {
        assert_eq!(
            name(&verification()).plain(),
            format!("dns record TXT {ZONE}")
        );
        assert_eq!(name(&setting("ssl")).plain(), "setting ssl");
        let bot = zone(cloudflare::Kind::BotManagement);
        assert_eq!(name(&bot).plain(), "bot management");
    }

    // The section reads `accounts/` with no locket beside it: two Cloudflare zones whose
    // provider's token is missing are one failed line under the provider; a GitHub owner's lines
    // stand together under its heading, what is new, what changes with the fields that differ,
    // and what is undeclared with what it holds.
    #[tokio::test]
    async fn the_plan_is_printed_per_account() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let cloudflare = infrastructure.path().join("accounts/cloudflare");
        fs_err::create_dir_all(&cloudflare).expect("the provider");
        for zone in ["012.dev", "cover.dev"] {
            fs_err::write(cloudflare.join(format!("{zone}.toml")), "").expect("the account");
        }
        let seed = infrastructure.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        let root = Seed::<Root>::read(&seed).expect("the seed");
        let unread = Accounts::plan(
            infrastructure.path(),
            &root,
            declaration::Hosts::Absent,
            None,
            &Layout::default(),
            &Live::new(&Layout::default()),
        )
        .await
        .expect("the plan");
        assert_eq!(
            plain(&unread.render(&Layout::default())),
            "cloudflare\n  \
             ✗ secret `accounts/cloudflare/token.secret` not found; seal it with \
             `locket seal accounts/cloudflare/token.secret`\n"
        );

        let declaration = Declared::new([Source {
            provider: "github",
            account: "012-dev",
            text: "[repositories.website]\ndescription = \"012.dev\"\n[repositories.notes]\ndescription = \"Notes\"",
        }])
        .expect("the declaration");
        let listed = |name: &str, id: &str, description: &str| Listed {
            kind: Kind::Forge(forge::Kind::Repository { name: name.into() }),
            id: id.into(),
            fields: BTreeMap::from([
                (String::from("description"), json!(description)),
                (String::from("archived"), json!(false)),
            ]),
        };
        let owner = vec![
            listed("website", "21", "old"),
            listed("old", "23", "retired"),
        ];
        let held = Held::from([
            (
                Provider::Cloudflare,
                Err(Failure::Refused(String::from(
                    "secret `accounts/cloudflare/token.secret` not found",
                ))),
            ),
            (
                Provider::Forge(Forge::Github),
                Ok(BTreeMap::from([(
                    String::from("012-dev"),
                    Ok(owner.into()),
                )])),
            ),
        ]);
        let accounts = Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            plain(&accounts.render(&Layout::default())),
            "cloudflare\n  \
             ✗ secret `accounts/cloudflare/token.secret` not found\n\
             \n\
             github · 012-dev\n  \
             + repository notes    description Notes\n  \
             ~ repository website  description  old → 012.dev\n  \
             - repository old      archived false · description retired\n                        \
             archive\n"
        );
    }

    // A record a host derives is printed from the host: a host gaining a module that names it
    // and lists a record gains an address record of its address and the record, marked as its
    // own; one losing it loses them. A new cloud host's address record waits on its address.
    #[test]
    fn a_hosts_records_are_printed_from_it_and_pending_on_its_address() {
        let declaration = Declared::new([
            Source {
                provider: "cloudflare",
                account: "example.com",
                text: "",
            },
            Source {
                provider: "google-cloud",
                account: "acme-infra",
                text: "number = 123456789012",
            },
        ])
        .expect("the accounts");
        let locket = google_cloud::Locket {
            name: String::from("dev"),
            id: String::from("8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"),
            chain: BTreeSet::new(),
        };
        let mail = google_cloud::Host {
            name: String::from("mail"),
            project: String::from("acme-infra"),
            zone: "us-central1-a".parse().expect("a zone"),
            machine_type: String::from("c4a-standard-4"),
            disk: 100,
            architecture: google_cloud::Architecture::Arm64,
            ports: Vec::new(),
            store: false,
            snapshots: None,
            restore: None,
        };
        let declaration = declaration
            .with_hosts(&locket, [mail])
            .expect("the cloud host");
        let module: provision::Requirements = serde_json::from_value(json!({
            "names": ["mail.example.com"],
            "dns": { "example.com": [
                { "type": "MX", "name": null, "content": "mail.example.com", "priority": 10 },
            ] },
            "ports": [],
            "resend": {},
            "buckets": {},
        }))
        .expect("the requirements");
        let required = |module: Option<&provision::Requirements>| {
            let required = module.map(|module| {
                (
                    "mail".parse::<identity::Name>().expect("a name"),
                    module.clone(),
                )
            });
            let required = required.into_iter().collect();
            declaration
                .clone()
                .with_requirements(
                    &locket,
                    &provision::dns::Records::new(),
                    &required,
                    &provision::Keys::default(),
                )
                .expect("the requirements")
        };
        let project = |address: Option<&str>| -> Vec<Listed> {
            declaration
                .resources()
                .iter()
                .filter(|(resource, _)| matches!(resource.kind, Kind::GoogleCloud(_)))
                .filter(|(resource, _)| {
                    address.is_some()
                        || !matches!(
                            resource.kind,
                            Kind::GoogleCloud(google_cloud::Kind::Address { .. })
                        )
                })
                .map(|(resource, fields)| {
                    let mut fields = fields.clone();
                    if let Kind::GoogleCloud(google_cloud::Kind::Address { .. }) = resource.kind {
                        fields.insert(String::from("address"), json!(address));
                    }
                    Listed {
                        kind: resource.kind.clone(),
                        id: resource.to_string(),
                        fields,
                    }
                })
                .collect()
        };
        let mark = format!("locket {} mail", locket.id);
        let marked = |r#type: &str, content: &str, extra: Json| {
            let mut fields = fields(json!({
                "content": content, "ttl": 1, "proxied": false, "comment": mark,
            }));
            fields.extend(self::fields(extra));
            Listed {
                kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
                    r#type: r#type.into(),
                    name: if r#type == "MX" {
                        "example.com"
                    } else {
                        "mail.example.com"
                    }
                    .into(),
                    content: Some(content.into()),
                }),
                id: format!("{type}1", type = r#type),
                fields,
            }
        };
        let held = |zone: Vec<Listed>, project: Vec<Listed>| {
            Held::from([
                (
                    Provider::Cloudflare,
                    Ok(BTreeMap::from([(
                        String::from("example.com"),
                        Ok(zone.into()),
                    )])),
                ),
                (
                    Provider::GoogleCloud,
                    Ok(BTreeMap::from([(
                        String::from("acme-infra"),
                        Ok(project.into()),
                    )])),
                ),
            ])
        };
        let render = |declaration: &Declared, held: &Held| {
            let accounts = Accounts {
                accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
                plan: declaration.plan(held),
            };
            plain(&accounts.render(&Layout::default())).replace(&locket.id, "<id>")
        };

        let gaining = held(Vec::new(), project(Some("203.0.113.7")));
        let losing = held(
            vec![
                marked("A", "203.0.113.7", json!({})),
                marked("MX", "mail.example.com", json!({ "priority": 10 })),
            ],
            project(Some("203.0.113.7")),
        );
        let new = held(Vec::new(), project(None));
        let pad = " ".repeat(35);
        let lines = |lines: &[&str]| {
            lines
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>()
        };
        let from = format!("{pad}from mail");
        assert_eq!(
            render(&required(Some(&module)), &gaining),
            lines(&[
                "cloudflare · example.com",
                "  + dns record A mail.example.com  content 203.0.113.7 · proxied false · ttl 1",
                &from,
                "  + dns record MX example.com      content mail.example.com · priority 10 · \
                 proxied false · ttl 1",
                &from,
            ])
        );
        assert_eq!(
            render(&required(None), &losing),
            lines(&[
                "cloudflare · example.com",
                "  - dns record A mail.example.com  content 203.0.113.7 · proxied false · ttl 1",
                &from,
                "  - dns record MX example.com      content mail.example.com · priority 10 · \
                 proxied false · ttl 1",
                &from,
            ])
        );
        assert_eq!(
            render(&required(Some(&module)), &new),
            lines(&[
                "cloudflare · example.com",
                "  + dns record A mail.example.com  proxied false · ttl 1",
                &from,
                &format!("{pad}known once google-cloud/acme-infra/address/us-central1/mail exists"),
                "  + dns record MX example.com      content mail.example.com · priority 10 · \
                 proxied false · ttl 1",
                &from,
                "",
                "google-cloud · acme-infra",
                "  + address us-central1 mail       addressType EXTERNAL · networkTier PREMIUM",
            ])
        );
    }

    // A new repository whose fields an undeclared one holds is noted as a possible rename under
    // its line, and what the provider's answers hold that locket does not read is noted once for
    // the provider, after its accounts.
    #[test]
    fn a_possible_rename_and_unread_members_are_noted() {
        let declaration = Declared::new([Source {
            provider: "github",
            account: "012-dev",
            text: "[repositories.site]\ndescription = \"012.dev\"",
        }])
        .expect("the declaration");
        let website = Listed {
            kind: Kind::Forge(forge::Kind::Repository {
                name: "website".into(),
            }),
            id: "21".into(),
            fields: BTreeMap::from([
                (String::from("description"), json!("012.dev")),
                (String::from("archived"), json!(false)),
            ]),
        };
        let listing = Listing {
            listed: vec![website],
            unseen: ["[].topics", "[].watchers"].map(String::from).into(),
            ..Listing::default()
        };
        let held = Held::from([(
            Provider::Forge(Forge::Github),
            Ok(BTreeMap::from([(String::from("012-dev"), Ok(listing))])),
        )]);
        let accounts = Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            plain(&accounts.render(&Layout::default())),
            "github · 012-dev\n  \
             + repository site     description 012.dev\n                        \
             may rename github/012-dev/repository/website\n  \
             - repository website  archived false · description 012.dev\n                        \
             archive\n\
             \n  \
             · github returns unread fields: [].topics, [].watchers\n"
        );
    }

    // A section with no change and no failure is one line of its total, with
    // each provider's note below it.
    #[test]
    fn an_unchanged_section_is_one_line() {
        let declaration = Declared::new([Source {
            provider: "github",
            account: "012-dev",
            text: "[repositories.site]\ndescription = \"012.dev\"",
        }])
        .expect("the declaration");
        let site = Listed {
            kind: Kind::Forge(forge::Kind::Repository {
                name: "site".into(),
            }),
            id: "21".into(),
            fields: BTreeMap::from([
                (String::from("description"), json!("012.dev")),
                (String::from("archived"), json!(false)),
            ]),
        };
        let listing = |unseen: &[&str]| Listing {
            listed: vec![site.clone()],
            unseen: unseen.iter().copied().map(String::from).collect(),
            ..Listing::default()
        };
        let accounts = |unseen: &[&str]| Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(
                declaration.resources(),
                &Held::from([(
                    Provider::Forge(Forge::Github),
                    Ok(BTreeMap::from([(
                        String::from("012-dev"),
                        Ok(listing(unseen)),
                    )])),
                )]),
            ),
        };
        assert_eq!(
            plain(&accounts(&[]).render(&Layout::default())),
            "accounts  1 unchanged\n"
        );
        assert_eq!(
            plain(&accounts(&["[].topics"]).render(&Layout::default())),
            "accounts  1 unchanged\n  · github returns unread fields: [].topics\n"
        );
    }

    // A removal is marked `-` with what it does, and a replacement and a change that discloses
    // something are changes with what each does, beside a creation and a plain update.
    #[test]
    fn removals_and_replacements_are_shown_with_what_they_do() {
        let repository = |name: &str, id: &str, fields: Json| Listed {
            kind: Kind::Forge(forge::Kind::Repository { name: name.into() }),
            id: id.into(),
            fields: self::fields(fields),
        };
        let listed = vec![
            repository(
                "website",
                "21",
                json!({ "description": "012.dev", "visibility": "public", "archived": false }),
            ),
            repository(
                "notes",
                "22",
                json!({ "description": "old", "visibility": "private", "archived": false }),
            ),
            Listed {
                kind: Kind::Forge(forge::Kind::DeployKey {
                    repository: "notes".into(),
                    title: "read".into(),
                }),
                id: "41".into(),
                fields: fields(json!({ "key": "ssh-ed25519 AAAA", "read_only": true })),
            },
            repository("old", "23", json!({ "archived": false })),
        ];
        let declaration = Declared::new([Source {
            provider: "github",
            account: "012-dev",
            text: "[repository]\nvisibility = \"private\"\n[repositories.website]\ndescription = \"012.dev\"\n[repositories.notes]\ndescription = \"Notes\"\n[repositories.notes.deploy-keys.read]\nkey = \"ssh-ed25519 BBBB\"\n\
                     read_only = true\n[repositories.fresh]",
        }])
        .expect("the declaration");
        let held = Held::from([(
            Provider::Forge(Forge::Github),
            Ok(BTreeMap::from([(
                String::from("012-dev"),
                Ok(listed.into()),
            )])),
        )]);
        let accounts = Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            plain(&accounts.render(&Layout::default())),
            "github · 012-dev\n  \
             + repository fresh       visibility private\n  \
             ~ deploy key notes read  key  ssh-ed25519 AAAA → ssh-ed25519 \
             BBBB\n                           \
             replace\n  \
             ~ repository notes       description  old → Notes\n  \
             ~ repository website     visibility  public → private\n  \
             - repository old         archived false\n                           \
             archive\n"
        );
    }

    // A resource whose plan failed, as a name two held objects share, fails the section, so
    // `diff` exits non-zero when it prints a failed line.
    #[test]
    fn a_failed_resource_fails_the_section() {
        let declaration = Declared::new([Source {
            provider: "github",
            account: "012-dev",
            text: "",
        }])
        .expect("the declaration");
        let old = |id: &str| Listed {
            kind: Kind::Forge(forge::Kind::Repository { name: "old".into() }),
            id: id.into(),
            fields: BTreeMap::from([(String::from("archived"), json!(false))]),
        };
        let accounts = |listed: Vec<Listed>| Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(
                declaration.resources(),
                &Held::from([(
                    Provider::Forge(Forge::Github),
                    Ok(BTreeMap::from([(
                        String::from("012-dev"),
                        Ok(listed.into()),
                    )])),
                )]),
            ),
        };
        assert!(!accounts(vec![old("23")]).failed());
        assert!(accounts(vec![old("23"), old("24")]).failed());
    }

    // A Cloudflare account's buckets are laid out under the account's heading as every kind: a
    // new bucket with its fields, a changed storage class, an undeclared bucket removed with what
    // it holds, and each outcome of the pass.
    #[test]
    fn an_accounts_buckets_are_laid_out_as_every_kind() {
        const ID: &str = "0123456789abcdef0123456789abcdef";
        let declaration = Declared::new([Source {
            provider: "cloudflare",
            account: ID,
            text: "[buckets.backups]\nlocation = \"weur\"\n[buckets.logs]\nstorage_class = \"InfrequentAccess\"",
        }])
        .expect("the declaration");
        let bucket = |name: &str| Resource {
            account: String::from(ID),
            kind: Kind::R2(cloudflare::r2::Kind::Bucket { name: name.into() }),
        };
        let held = |name: &str, location: &str| Listed {
            kind: bucket(name).kind,
            id: format!("default/{name}"),
            fields: fields(json!({
                "jurisdiction": "default", "location": location, "storage_class": "Standard",
            })),
        };
        let listed = vec![held("logs", "WEUR"), held("old", "ENAM")];
        let accounts = Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(
                declaration.resources(),
                &Held::from([(
                    Provider::Cloudflare,
                    Ok(BTreeMap::from([(String::from(ID), Ok(listed.into()))])),
                )]),
            ),
        };
        assert_eq!(
            plain(&accounts.render(&Layout::default())),
            format!(
                "cloudflare · {ID}\n  \
                 + r2 bucket backups  jurisdiction default · location weur · storage_class \
                 Standard\n  \
                 ~ r2 bucket logs     storage_class  Standard → InfrequentAccess\n  \
                 - r2 bucket old      jurisdiction default · location ENAM · storage_class \
                 Standard\n                       deleting its objects\n"
            )
        );
        let table = accounts.table(&Layout::default());
        let outcomes = [
            ("backups", Outcome::Made("created", String::new())),
            ("logs", Outcome::Made("updated", String::new())),
            (
                "old",
                Outcome::Failed(Failure::Refused(String::from(
                    "failed to delete bucket `old`: not empty",
                ))),
            ),
        ];
        let lines: Vec<String> = outcomes
            .into_iter()
            .map(|(name, made)| plain(&table.line(&outcome(&bucket(name), made))))
            .collect();
        assert_eq!(
            lines,
            [
                "  ✓ r2 bucket backups",
                "  ✓ r2 bucket logs",
                "  ✗ r2 bucket old      refused: failed to delete bucket `old`: not empty",
            ]
        );
    }

    /// The accounts of the project `acme-infra`, whose one cloud host, `forge`, declares its
    /// address, firewall rule, instance and the network, against `held`.
    fn acme(held: impl Into<Listing>) -> Accounts<'static> {
        let home = google_cloud::Locket {
            name: String::from("home"),
            id: String::from("8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"),
            chain: BTreeSet::new(),
        };
        let project = Source {
            provider: "google-cloud",
            account: "acme-infra",
            text: "number = 123456789012",
        };
        let declaration = Declared::new([project])
            .expect("the project")
            .with_hosts(
                &home,
                [google_cloud::Host {
                    name: String::from("forge"),
                    project: String::from("acme-infra"),
                    zone: "us-central1-a".parse().expect("a zone"),
                    machine_type: String::from("c4a-standard-4"),
                    disk: 100,
                    architecture: google_cloud::Architecture::Arm64,
                    ports: vec!["23566/udp".parse().expect("a port")],
                    store: false,
                    snapshots: None,
                    restore: None,
                }],
            )
            .expect("the declaration");
        let held = Held::from([(
            Provider::GoogleCloud,
            Ok(BTreeMap::from([(
                String::from("acme-infra"),
                Ok(held.into()),
            )])),
        )]);
        Accounts {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        }
    }

    // A Google Cloud project's resources, which its cloud hosts declare, are laid out under the
    // project's heading as every kind: a new host's address, firewall rule and instance with
    // their fields, and what an interrupted creation staged, removed.
    #[test]
    fn a_projects_cloud_hosts_are_laid_out_as_every_kind() {
        let network = Listed {
            kind: Kind::GoogleCloud(google_cloud::Kind::Network),
            id: String::from("home"),
            fields: fields(json!({ "autoCreateSubnetworks": true, "mtu": 1500 })),
        };
        let staging = Listed {
            kind: Kind::GoogleCloud(google_cloud::Kind::Staging {
                host: String::from("old"),
            }),
            id: String::from("old"),
            fields: fields(json!({ "image": "home-old", "bucket": null })),
        };
        let accounts = acme(vec![network, staging]);
        assert_eq!(
            plain(&accounts.render(&Layout::default())),
            "google-cloud · acme-infra\n  \
             + address us-central1 forge  addressType EXTERNAL · networkTier PREMIUM\n  \
             + firewall forge             allowed [\"udp:23566\"] · sourceRanges \
             [\"0.0.0.0/0\"] · targetTags [\"home-forge\"]\n  \
             + instance forge             architecture ARM64 · diskSizeGb 100 · \
             machineType c4a-standard-4 · resourcePolicies [] · status RUNNING · zone \
             us-central1-a\n  \
             - staging old                image home-old\n"
        );
    }

    // Where standard output is no terminal, an account's read and a resource's change are bars
    // that draw nothing; the line each would show is the account's heading or the resource's
    // name, in the phase of its work.
    // A cloud host whose instance the plan creates is created by `deploy`; a plan that fails the
    // instance, as the project does when it keeps no image the host boots and this machine
    // cannot build one, is refused with why, before anything is made.
    #[test]
    fn a_cloud_host_whose_instance_fails_is_refused_first() {
        let accounts = acme(Vec::new());
        let forge: identity::Name = "forge".parse().expect("a name");
        assert_eq!(accounts.created(), BTreeSet::from([forge]));
        accounts.imaged().expect("nothing fails");
        let why = "cannot give the image of host `forge`: project `acme-infra` keeps no \
                   `home-0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb` of locket `home`, and nix on this \
                   machine builds no aarch64-linux; run `deploy` on a machine that builds \
                   aarch64-linux, or give this one a builder for it";
        let instance = Kind::GoogleCloud(google_cloud::Kind::Instance {
            host: String::from("forge"),
        });
        let failing = acme(Listing {
            failed: vec![(instance, Failure::Refused(why.to_owned()))],
            ..Listing::default()
        });
        assert!(failing.created().is_empty());
        let refused = failing.imaged().expect_err("no image");
        assert_eq!(refused.to_string(), why);
    }

    #[test]
    fn work_on_the_services_is_a_bar_named_as_its_line() {
        let layout = Layout::default();
        let live = Live::new(&layout);
        let accounts = esther();
        let reading = reading(&accounts.accounts, &layout, &live);
        let read = reading(Provider::Cloudflare, ZONE);
        let printed = plain(&read.printed());
        assert!(
            printed.contains(&format!("cloudflare · {ZONE}")),
            "{printed}"
        );
        assert!(printed.ends_with("reading"), "{printed}");
        let table = accounts.table(&layout);
        let entry = &accounts.plan.entries()[0];
        let making = live.bar(table, &name(&entry.resource), phase(&entry.change));
        assert!(
            plain(&making.printed()).ends_with(phase(&entry.change)),
            "{}",
            making.printed()
        );
        assert_eq!(phase(&Change::Unchanged), "working");
    }
}
