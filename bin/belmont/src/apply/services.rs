//! [`Services`]: the services section of `apply`, which needs the root seed and `services/`, and
//! for a Google Cloud project the cluster's cloud hosts, which declare its resources, with their
//! boot disks ([`Disks`]). It reads what each account holds, prints under each account's heading what is new,
//! what changes and what is undeclared, with each note of the plan, asks at the terminal of each
//! undeclared resource, each replacement and each change that destroys or discloses something,
//! and makes the changes still as shown. A resource is named below its account: its path with
//! `/` as a space and its kind's `_` as a space, as `dns record TXT example.org`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anstream::println;
use anyhow::{Context as _, Result, bail};
use identity::{Root, Seed};
use nix::Platform;
use provision::{
    Accounts, Change, Entry, Outcome, Provider, Question, Resource, SERVICES, Subject,
};

use crate::create::Disks;
use crate::layout::{Count, Detail, Heading, Layout, Line, Mark, Name, Table};
use crate::live::{Bar, Live};
use crate::terminal::{self, Answer};

/// The services section's plan: the accounts, and what each holds against its declaration.
#[derive(Debug)]
pub(super) struct Services<'a> {
    accounts: Accounts<'a>,
    plan: provision::Plan,
}

/// The services section's plan with its answers: the resources whose removal or replacement was
/// agreed to, and the mark of each question left unanswered or declined.
#[derive(Debug)]
pub(super) struct Agreed<'a> {
    services: Services<'a>,
    agreed: BTreeSet<Resource>,
    left: Vec<Mark>,
}

impl<'a> Services<'a> {
    /// Reads the accounts `services/` declares in the declaration `infrastructure`,
    /// each provider's token opened under `root`, a Google Cloud project's resources declared by
    /// the cloud hosts of `cluster` and their disks given by `disks`, and plans them against what
    /// each account holds. Without a cluster, no project is read. Refuses the plan when this
    /// machine cannot give the image of a cloud host whose instance it creates
    /// ([`Disks::unbuildable`]), so nothing is made in its project.
    ///
    /// # Errors
    ///
    /// `services/` failing to read, an account's files breaking their provider's grammar, a
    /// cloud host naming a project `services/` does not declare, and a cloud host's image this
    /// machine cannot give.
    pub(super) async fn plan(
        infrastructure: &Path,
        root: &Seed<Root>,
        cluster: Option<(&declaration::Declaration, &'a Disks<'a>)>,
        layout: &Layout,
        live: &Live,
    ) -> Result<Services<'a>> {
        let (declared, images): (_, Option<&'a dyn provision::Images>) = match cluster {
            Some((declared, disks)) => (Some(declared), Some(disks)),
            None => (None, None),
        };
        let accounts =
            declaration::services(infrastructure, root, declared, images).with_context(|| {
                format!(
                    "failed to read `{}`",
                    infrastructure.join(SERVICES).display()
                )
            })?;
        let plan = accounts.plan_with(reading(&accounts, layout, live)).await;
        let services = Services { accounts, plan };
        if let Some((_, disks)) = cluster {
            services
                .imaged(async |host| disks.unbuildable(host).await)
                .await?;
        }
        Ok(services)
    }

    /// Returns the cloud hosts whose instance the plan creates: each instance not held.
    pub(super) fn created(&self) -> BTreeSet<identity::Name> {
        self.instances(|change| matches!(change, Change::Create(_)))
    }

    /// Refuses the plan when this machine cannot give the image of a cloud host whose instance
    /// the plan creates or replaces, as `unbuildable` returns the host's platform, naming the
    /// host, the platform and the remedy.
    ///
    /// # Errors
    ///
    /// The first such host, and `unbuildable` failing.
    async fn imaged(
        &self,
        unbuildable: impl AsyncFn(&identity::Name) -> Result<Option<Platform>>,
    ) -> Result<()> {
        let imaged =
            self.instances(|change| matches!(change, Change::Create(_) | Change::Replace { .. }));
        for host in &imaged {
            if let Some(platform) = unbuildable(host).await? {
                bail!(
                    "cannot build the image of cloud host `{host}`: nix on this machine builds \
                     no {platform}; run `apply` on a machine that builds {platform}, or give \
                     this one a builder for it"
                );
            }
        }
        Ok(())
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
    /// between them, or `services  <count> unchanged` when no account has a line; then each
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
                Heading("services")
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

    /// Returns each question of the plan, as `apply` asks it.
    pub(super) fn questions(&self) -> impl Iterator<Item = String> + '_ {
        self.plan.questions().map(|question| asked(&question))
    }

    /// Asks each question of the plan once at the terminal: whether to remove each undeclared
    /// resource, to replace each resource that needs it, and to make each change that destroys or
    /// discloses something; `yes` answers each without asking. A question declined or without a terminal leaves its resource as it
    /// is held, and its line, laid out for `layout`, says so.
    ///
    /// # Errors
    ///
    /// The terminal failing to read.
    pub(super) fn ask(self, layout: &Layout, yes: bool) -> Result<Agreed<'a>> {
        let table = self.table(layout);
        let mut agreed = BTreeSet::new();
        let mut left = Vec::new();
        for question in self.plan.questions() {
            let resource = question.resource();
            let why = match terminal::ask(&asked(&question), yes)? {
                Answer::Yes => {
                    agreed.insert(resource.clone());
                    continue;
                }
                Answer::No => String::from("declined"),
                Answer::Unasked => format!("no terminal to ask whether to {}", question.verb()),
            };
            let line = Line::new(Mark::Left, name(resource)).with(Detail::Text(why));
            left.push(line.mark);
            println!("{}", table.line(&line));
        }
        Ok(Agreed {
            services: self,
            agreed,
            left,
        })
    }
}

impl Agreed<'_> {
    /// Plans again and makes the plan's changes still as shown, each removal and replacement as
    /// agreed, with a bar in `live` while the pass runs, printing a line of each change made and
    /// of each resource changed since the plan, laid out for `layout`. Returns the count of the
    /// questions left and of each change's outcome.
    ///
    /// # Errors
    ///
    /// A change failing, which stops its account at its step; a kind whose plan holds a failure;
    /// an account unread; a resource changed since the plan.
    pub(super) async fn publish(self, layout: &Layout, live: &Live) -> Result<Count> {
        let Agreed {
            services,
            agreed,
            mut left,
        } = self;
        let table = services.table(layout);
        let making = |entry: &Entry| live.bar(table, &name(&entry.resource), phase(&entry.change));
        let report = |resource: &Resource, made: Outcome| {
            let line = outcome(resource, made);
            left.push(line.mark);
            live.print(&table.line(&line));
        };
        services
            .accounts
            .pass_with(
                &services.plan,
                &agreed,
                reading(&services.accounts, layout, live),
                making,
                report,
            )
            .await?;
        Ok(left.into_iter().collect())
    }
}

/// Returns what an account's read holds while it is read: a bar of the account in `live`, named
/// as its heading, among the bars of the accounts `accounts` declares.
fn reading<'a>(
    accounts: &Accounts<'_>,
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
        Change::Undeclared(_) => "removing",
        Change::Unchanged | Change::Failed(_) => "working",
    }
}

impl From<&Change> for Mark {
    fn from(change: &Change) -> Mark {
        match change {
            Change::Unchanged => Mark::Unchanged,
            Change::Create(_) => Mark::New,
            Change::Update { .. } | Change::Replace { .. } => Mark::Change,
            Change::Undeclared(_) => Mark::Ask,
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

/// Returns the line `plan` prints of `entry`: the fields a new resource is created with, each
/// field that changes as held and declared with what the change does, the field's name left out
/// of a resource that holds that field alone, what an undeclared resource holds, or why it
/// fails.
fn planned(entry: &Entry) -> Line {
    let line = Line::new(Mark::from(&entry.change), name(&entry.resource));
    let fields = |fields: &BTreeMap<String, serde_json::Value>| {
        let shown = fields
            .iter()
            .map(|(field, value)| (field.clone(), provision::text(value)));
        Detail::Fields(shown.collect())
    };
    match &entry.change {
        Change::Unchanged => line,
        Change::Create(created) => line.with(fields(created)),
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
            let effect = Detail::text(entry.effect().unwrap_or_default());
            line.with(Detail::Changes(changes.collect())).with(effect)
        }
        Change::Undeclared(held) => line.with(fields(&held.fields)),
        Change::Failed(failure) => line.with(Detail::text(failure.message())),
    }
}

/// Returns `question` as `apply` asks it: its verb, the resource's name and its account, and what
/// agreeing does.
fn asked(question: &Question<'_>) -> String {
    let resource = question.resource();
    format!(
        "{} {} in {} ({})",
        question.verb(),
        name(resource).plain(),
        heading(resource),
        question.detail()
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

    use provision::{
        Declaration, Failure, Held, Kind, Listed, Listing, Provider, Source, cloudflare, github,
        google_cloud,
    };
    use serde_json::{Value as Json, json};

    use super::*;

    fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    /// The zone of the fixtures.
    const ZONE: &str = "esther-research.org";

    /// The TXT record's content, as long as the one that widened every line.
    pub(in crate::apply) const VERIFICATION: &str =
        "\"google-site-verification=NhmJ3sOM0Ewtlb2F9DEd5v85qArUdsqt7BOJXXBYGGI\"";

    /// Returns the zone's resource of `kind`.
    pub(in crate::apply) fn zone(kind: cloudflare::Kind) -> Resource {
        Resource {
            account: String::from(ZONE),
            kind: Kind::Cloudflare(kind),
        }
    }

    /// Returns the zone's setting `id`.
    pub(in crate::apply) fn setting(id: &str) -> Resource {
        zone(cloudflare::Kind::Setting { id: id.into() })
    }

    /// Returns the zone's TXT record at its apex, alone at its type and name, so keyed without
    /// its content, [`VERIFICATION`].
    pub(in crate::apply) fn verification() -> Resource {
        zone(cloudflare::Kind::DnsRecord {
            r#type: "TXT".into(),
            name: ZONE.into(),
            content: None,
        })
    }

    fn fields(value: Json) -> BTreeMap<String, Json> {
        serde_json::from_value(value).expect("fields")
    }

    /// The services of the owner's run: one Cloudflare zone, whose TXT record is new, whose bot
    /// management changes two fields and three settings one each, and two resources unchanged.
    pub(in crate::apply) fn esther() -> Services<'static> {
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
            listed(&record, json!({ "ttl": 1, "proxied": false })),
        ];
        let accounts = BTreeMap::from([(String::from(ZONE), Ok(held.into()))]);
        let held = Held::from([(Provider::Cloudflare, Ok(accounts))]);
        let declaration = Declaration::new([]).expect("no account");
        Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(&declared, &held),
        }
    }

    /// Services with no account.
    pub(in crate::apply) fn empty() -> Services<'static> {
        let declaration = Declaration::new([]).expect("no account");
        Services {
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

    // The section reads `services/` with no cluster beside it: two Cloudflare zones whose
    // provider's token is missing are one failed line under the provider; a GitHub owner's lines
    // stand together under its heading, what is new, what changes with the fields that differ,
    // and what is undeclared with what it holds.
    #[tokio::test]
    async fn the_plan_is_printed_per_account() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        for account in ["cloudflare/012.dev", "cloudflare/cover.dev"] {
            let dir = infrastructure.path().join("services").join(account);
            fs_err::create_dir_all(&dir).expect("the account");
            fs_err::write(dir.join("default.toml"), "").expect("its settings");
        }
        let seed = infrastructure.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        let root = Seed::<Root>::read(&seed).expect("the seed");
        let unread = Services::plan(
            infrastructure.path(),
            &root,
            None,
            &Layout::default(),
            &Live::new(&Layout::default()),
        )
        .await
        .expect("the plan");
        assert_eq!(
            plain(&unread.render(&Layout::default())),
            "cloudflare\n  \
             ✗ secret `services/cloudflare/token.secret` not found; seal it with \
             `belmont seal services/cloudflare/token.secret`\n"
        );

        let declaration = Declaration::new([Source {
            provider: "github",
            account: "012-dev",
            default: "",
            files: BTreeMap::from([
                ("website", "description = \"012.dev\""),
                ("notes", "description = \"Notes\""),
            ]),
        }])
        .expect("the declaration");
        let listed = |name: &str, id: &str, description: &str| Listed {
            kind: Kind::Github(github::Kind::Repository { name: name.into() }),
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
                    "secret `services/cloudflare/token.secret` not found",
                ))),
            ),
            (
                Provider::Github,
                Ok(BTreeMap::from([(
                    String::from("012-dev"),
                    Ok(owner.into()),
                )])),
            ),
        ]);
        let services = Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            plain(&services.render(&Layout::default())),
            "cloudflare\n  \
             ✗ secret `services/cloudflare/token.secret` not found\n\
             \n\
             github · 012-dev\n  \
             + repository notes    description Notes\n  \
             ~ repository website  description  old → 012.dev\n  \
             ? repository old      archived false · description retired\n"
        );
        let questions: Vec<String> = services.questions().collect();
        assert_eq!(
            questions,
            [
                "archive repository old in github · 012-dev (archives the repository; GitHub keeps \
              it)"
            ]
        );
    }

    // A new repository whose fields an undeclared one holds is noted as a possible rename under
    // its line, and what the provider's answers hold that belmont does not read is noted once for
    // the provider, after its accounts.
    #[test]
    fn a_possible_rename_and_unread_members_are_noted() {
        let declaration = Declaration::new([Source {
            provider: "github",
            account: "012-dev",
            default: "",
            files: BTreeMap::from([("site", "description = \"012.dev\"")]),
        }])
        .expect("the declaration");
        let website = Listed {
            kind: Kind::Github(github::Kind::Repository {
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
            Provider::Github,
            Ok(BTreeMap::from([(String::from("012-dev"), Ok(listing))])),
        )]);
        let services = Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            plain(&services.render(&Layout::default())),
            "github · 012-dev\n  \
             + repository site     description 012.dev\n                        \
             may be a rename of github/012-dev/repository/website, which holds its fields\n  \
             ? repository website  archived false · description 012.dev\n\
             \n  \
             · github returns fields belmont does not read: [].topics, [].watchers\n"
        );
    }

    // A section with no change, no question and no failure is one line of its total, with
    // each provider's note below it.
    #[test]
    fn an_unchanged_section_is_one_line() {
        let declaration = Declaration::new([Source {
            provider: "github",
            account: "012-dev",
            default: "",
            files: BTreeMap::from([("site", "description = \"012.dev\"")]),
        }])
        .expect("the declaration");
        let site = Listed {
            kind: Kind::Github(github::Kind::Repository {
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
        let services = |unseen: &[&str]| Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(
                declaration.resources(),
                &Held::from([(
                    Provider::Github,
                    Ok(BTreeMap::from([(
                        String::from("012-dev"),
                        Ok(listing(unseen)),
                    )])),
                )]),
            ),
        };
        assert_eq!(
            plain(&services(&[]).render(&Layout::default())),
            "services  1 unchanged\n"
        );
        assert_eq!(
            plain(&services(&["[].topics"]).render(&Layout::default())),
            "services  1 unchanged\n  · github returns fields belmont does not read: [].topics\n"
        );
    }

    // A plan with one question: whether to remove a repository the declaration does not hold.
    fn removal(declaration: &Declaration) -> Services<'_> {
        let old = Listed {
            kind: Kind::Github(github::Kind::Repository { name: "old".into() }),
            id: "23".into(),
            fields: BTreeMap::from([(String::from("archived"), json!(false))]),
        };
        let held = Held::from([(
            Provider::Github,
            Ok(BTreeMap::from([(
                String::from("012-dev"),
                Ok(vec![old].into()),
            )])),
        )]);
        Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        }
    }

    fn declared_account() -> Declaration {
        Declaration::new([Source {
            provider: "github",
            account: "012-dev",
            default: "",
            files: BTreeMap::new(),
        }])
        .expect("the declaration")
    }

    // Without a terminal nobody answers: each question leaves its resource as held and agrees
    // to nothing.
    #[test]
    fn a_question_nobody_answered_agrees_to_nothing() {
        let declaration = declared_account();
        let services = removal(&declaration);
        assert_eq!(services.questions().count(), 1);
        assert!(!terminal::is_terminal(), "the test runs without a terminal");
        let agreed = services
            .ask(&Layout::default(), false)
            .expect("the answers");
        assert!(agreed.agreed.is_empty(), "{:?}", agreed.agreed);
    }

    // `--yes` agrees to each question without a terminal.
    #[test]
    fn yes_agrees_to_a_removal_without_a_terminal() {
        let declaration = declared_account();
        assert!(!terminal::is_terminal(), "the test runs without a terminal");
        let agreed = removal(&declaration)
            .ask(&Layout::default(), true)
            .expect("the answers");
        assert_eq!(agreed.agreed.len(), 1, "{:?}", agreed.agreed);
        assert!(agreed.left.is_empty());
    }

    // A resource whose plan failed, as a name two held objects share, fails the section, so
    // `plan` exits non-zero when it prints a failed line.
    #[test]
    fn a_failed_resource_fails_the_section() {
        let declaration = Declaration::new([Source {
            provider: "github",
            account: "012-dev",
            default: "",
            files: BTreeMap::new(),
        }])
        .expect("the declaration");
        let old = |id: &str| Listed {
            kind: Kind::Github(github::Kind::Repository { name: "old".into() }),
            id: id.into(),
            fields: BTreeMap::from([(String::from("archived"), json!(false))]),
        };
        let services = |listed: Vec<Listed>| Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(
                declaration.resources(),
                &Held::from([(
                    Provider::Github,
                    Ok(BTreeMap::from([(
                        String::from("012-dev"),
                        Ok(listed.into()),
                    )])),
                )]),
            ),
        };
        assert!(!services(vec![old("23")]).failed());
        assert!(services(vec![old("23"), old("24")]).failed());
    }

    // A Cloudflare account's buckets are laid out under the account's heading as every kind: a
    // new bucket with its fields, a changed storage class, an undeclared bucket with what it
    // holds and its question, and each outcome of the pass.
    #[test]
    fn an_accounts_buckets_are_laid_out_as_every_kind() {
        const ID: &str = "0123456789abcdef0123456789abcdef";
        let declaration = Declaration::new([Source {
            provider: "cloudflare",
            account: ID,
            default: "",
            files: BTreeMap::from([
                ("backups", "location = \"weur\""),
                ("logs", "storage_class = \"InfrequentAccess\""),
            ]),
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
        let services = Services {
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
            plain(&services.render(&Layout::default())),
            format!(
                "cloudflare · {ID}\n  \
                 + r2 bucket backups  jurisdiction default · location weur · storage_class \
                 Standard\n  \
                 ~ r2 bucket logs     storage_class  Standard → InfrequentAccess\n  \
                 ? r2 bucket old      jurisdiction default · location ENAM · storage_class \
                 Standard\n"
            )
        );
        let questions: Vec<String> = services.questions().collect();
        assert_eq!(
            questions,
            [format!(
                "delete r2 bucket old in cloudflare · {ID} (deletes the bucket and every object \
                 in it)"
            )]
        );
        let table = services.table(&Layout::default());
        let outcomes = [
            ("backups", Outcome::Made("created", String::new())),
            ("logs", Outcome::Made("updated", String::new())),
            (
                "old",
                Outcome::Failed(Failure::Refused(String::from(
                    "cannot delete bucket `old`: not empty",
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
                "  ✗ r2 bucket old      refused: cannot delete bucket `old`: not empty",
            ]
        );
    }

    /// The services of the project `acme-infra`, whose one cloud host, `forge`, declares its
    /// address, firewall rule, instance and the network, against `held`.
    fn acme(held: Vec<Listed>) -> Services<'static> {
        let declaration = Declaration::new([Source {
            provider: "google-cloud",
            account: "acme-infra",
            default: "",
            files: BTreeMap::new(),
        }])
        .and_then(|declaration| {
            declaration.with_hosts([google_cloud::Host {
                name: String::from("forge"),
                project: String::from("acme-infra"),
                zone: "us-central1-a".parse().expect("a zone"),
                machine_type: String::from("c4a-standard-4"),
                disk: 100,
                architecture: google_cloud::Architecture::Arm64,
                ports: vec!["23566/udp".parse().expect("a port")],
            }])
        })
        .expect("the declaration");
        let held = Held::from([(
            Provider::GoogleCloud,
            Ok(BTreeMap::from([(
                String::from("acme-infra"),
                Ok(held.into()),
            )])),
        )]);
        Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread")), None),
            plan: provision::Plan::new(declaration.resources(), &held),
        }
    }

    // A Google Cloud project's resources, which its cloud hosts declare, are laid out under the
    // project's heading as every kind: a new host's address, firewall rule and instance with
    // their fields, and what an interrupted creation staged with its question.
    #[test]
    fn a_projects_cloud_hosts_are_laid_out_as_every_kind() {
        let network = Listed {
            kind: Kind::GoogleCloud(google_cloud::Kind::Network),
            id: String::from("belmont"),
            fields: fields(json!({ "autoCreateSubnetworks": true, "mtu": 1500 })),
        };
        let staging = Listed {
            kind: Kind::GoogleCloud(google_cloud::Kind::Staging {
                name: String::from("belmont-old"),
            }),
            id: String::from("belmont-old"),
            fields: fields(json!({ "image": true, "bucket": null })),
        };
        let services = acme(vec![network, staging]);
        assert_eq!(
            plain(&services.render(&Layout::default())),
            "google-cloud · acme-infra\n  \
             + address us-central1 belmont-forge  addressType EXTERNAL · networkTier PREMIUM\n  \
             + firewall belmont-forge             allowed [\"udp:23566\"] · sourceRanges \
             [\"0.0.0.0/0\"] · targetTags [\"belmont-forge\"]\n  \
             + instance belmont-forge             architecture ARM64 · diskSizeGb 100 · \
             machineType c4a-standard-4 · status RUNNING · zone us-central1-a\n  \
             ? staging belmont-old                bucket none · image true\n"
        );
        let questions: Vec<String> = services.questions().collect();
        assert_eq!(
            questions,
            [
                "delete staging belmont-old in google-cloud · acme-infra (deletes the image and \
                 upload an interrupted creation left)"
            ]
        );
    }

    // Where standard output is no terminal, an account's read and a resource's change are bars
    // that draw nothing; the line each would show is the account's heading or the resource's
    // name, in the phase of its work.
    // A cloud host whose instance the plan creates is created by `apply`, and its image is one
    // this machine must give: a plan whose image it cannot is refused by name, platform and
    // remedy, before anything is made; a held instance creates nothing.
    #[tokio::test]
    async fn a_cloud_host_this_machine_cannot_build_is_refused_first() {
        let services = acme(Vec::new());
        let forge: identity::Name = "forge".parse().expect("a name");
        assert_eq!(services.created(), BTreeSet::from([forge.clone()]));
        let refused = services
            .imaged(async |_| Ok(Some(Platform::Aarch64Linux)))
            .await
            .expect_err("no builder");
        assert_eq!(
            refused.to_string(),
            "cannot build the image of cloud host `forge`: nix on this machine builds no \
             aarch64-linux; run `apply` on a machine that builds aarch64-linux, or give this one \
             a builder for it"
        );
        let asked = std::cell::RefCell::new(Vec::new());
        services
            .imaged(async |host| {
                asked.borrow_mut().push(host.clone());
                Ok(None)
            })
            .await
            .expect("a builder");
        assert_eq!(asked.into_inner(), [forge]);

        let instance = Listed {
            kind: Kind::GoogleCloud(google_cloud::Kind::Instance {
                name: String::from("belmont-forge"),
            }),
            id: String::from("us-central1-a/belmont-forge"),
            fields: fields(json!({
                "zone": "us-central1-a",
                "machineType": "c4a-standard-4",
                "diskSizeGb": 100,
                "architecture": "ARM64",
                "status": "RUNNING",
            })),
        };
        let held = acme(vec![instance]);
        assert!(held.created().is_empty());
        held.imaged(async |_| Ok(Some(Platform::Aarch64Linux)))
            .await
            .expect("nothing to build");
    }

    #[test]
    fn work_on_the_services_is_a_bar_named_as_its_line() {
        let layout = Layout::default();
        let live = Live::new(&layout);
        let services = esther();
        let reading = reading(&services.accounts, &layout, &live);
        let read = reading(Provider::Cloudflare, ZONE);
        let printed = plain(&read.printed());
        assert!(
            printed.contains(&format!("cloudflare · {ZONE}")),
            "{printed}"
        );
        assert!(printed.ends_with("reading"), "{printed}");
        let table = services.table(&layout);
        let entry = &services.plan.entries()[0];
        let making = live.bar(table, &name(&entry.resource), phase(&entry.change));
        assert!(
            plain(&making.printed()).ends_with(phase(&entry.change)),
            "{}",
            making.printed()
        );
        assert_eq!(phase(&Change::Unchanged), "working");
    }
}
