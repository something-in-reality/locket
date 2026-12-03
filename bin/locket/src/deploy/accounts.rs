//! [`Accounts`]: the accounts section of `deploy`, which needs the root seed and `accounts/`, and
//! for a Google Cloud project or a zone the locket's evaluated hosts, which declare their
//! objects, with the cloud hosts' boot disks ([`Disks`]). It reads what each account holds,
//! prints under each account's heading what is new, what changes and what is deleted, with each
//! note of the plan, and makes the changes still as shown. An object is named below its account:
//! its kind with `_` as a space, then its key with `/` as a space, as `dns record TXT example.org`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};
use declaration::ACCOUNTS;
use identity::{Root, Seed};
use provision::engine::Provider as _;
use provision::{Address, Change, Entry, Outcome};

use crate::create::Disks;
use crate::layout::{Count, Detail, Heading, Layout, Line, Mark, Name, Table};
use crate::live::Live;

mod open;

pub(super) use open::Evaluated;

/// What the locket's evaluation gives the accounts section: the records the locket's modules
/// state, and what each host requires of the accounts, by name.
#[derive(Debug, Default)]
pub(super) struct Required {
    pub(super) records: declaration::dns::Records,
    pub(super) requirements: BTreeMap<identity::Name, declaration::Requirements>,
}

/// The accounts section's plan: the accounts, and what each holds against its declaration.
#[derive(Debug)]
pub(super) struct Accounts<'a> {
    accounts: provision::Accounts<'a>,
    plan: provision::Plan,
}

impl<'a> Accounts<'a> {
    /// Reads the accounts `accounts/` declares in the declaration `infrastructure`, each
    /// provider's token opened under `root`, with the objects the hosts of `evaluated` declare
    /// and their disks given by `disks`, and plans them against what each account holds. Without
    /// the evaluated hosts no project or zone is read. Refuses the plan when it fails the
    /// instance of a cloud host, as the project does when it keeps no image the host boots and
    /// this machine cannot build one ([`Disks::unbuildable`]), so nothing is made in its project.
    ///
    /// # Errors
    ///
    /// `accounts/` failing to read, an account's file breaking its provider's grammar, and a
    /// cloud host's instance the plan fails.
    pub(super) async fn plan(
        infrastructure: &Path,
        root: &Seed<Root>,
        evaluated: Option<Evaluated<'_>>,
        disks: Option<&'a Disks<'a>>,
        layout: &Layout,
        live: &Live,
    ) -> Result<Accounts<'a>> {
        let images = disks.map(|disks| disks as &'a dyn provision::Images);
        let accounts = open::open(infrastructure, root, evaluated, images).with_context(|| {
            format!(
                "failed to read `{}`",
                infrastructure.join(ACCOUNTS).display()
            )
        })?;
        let observed = {
            let name = Name::from("accounts");
            let _bar = live.bar(layout.table([&name]), &name, "reading");
            provision::observe(&accounts).await
        };
        let plan = provision::plan(&accounts, &observed);
        let accounts = Accounts { accounts, plan };
        accounts.imaged()?;
        Ok(accounts)
    }

    /// Returns the cloud hosts whose instance the plan creates.
    pub(super) fn created(&self) -> BTreeSet<identity::Name> {
        self.hosts(|change| *change == Change::Create)
    }

    /// Returns the cloud hosts whose instance the plan creates, replaces or sets: each may be
    /// down or booting while its change is made, and answers once it runs.
    pub(super) fn restarted(&self) -> BTreeSet<identity::Name> {
        self.hosts(|change| {
            matches!(
                change,
                Change::Create | Change::Update(_) | Change::Replace(_)
            )
        })
    }

    /// Returns the cloud hosts whose instance's change `of` holds.
    fn hosts(&self, of: impl Fn(&Change) -> bool) -> BTreeSet<identity::Name> {
        self.instances()
            .filter(|entry| of(&entry.change))
            .filter_map(|entry| entry.address.key.parse().ok())
            .collect()
    }

    /// Refuses the plan when it fails the instance of a cloud host: the project's provider says
    /// why, as when this machine cannot give the image the host boots.
    ///
    /// # Errors
    ///
    /// The first such instance, with why it fails.
    fn imaged(&self) -> Result<()> {
        let failed = self.instances().find_map(|entry| match &entry.change {
            Change::Failed(failure) => Some(failure),
            _ => None,
        });
        match failed {
            Some(failure) => bail!("{}", failure.message()),
            None => Ok(()),
        }
    }

    /// Returns the entries of the plan of a cloud host's instance.
    fn instances(&self) -> impl Iterator<Item = &Entry> {
        self.plan.entries.iter().filter(|entry| {
            entry.address.provider == provision::google_cloud::GoogleCloud::NAME
                && entry.address.kind == "instance"
        })
    }

    /// Returns the lines of each account, by its heading, `<provider> · <account>`: each object
    /// that is new, changes, is deleted or failed, ordered by mark and name; why an account could
    /// not be planned; and each note of an account. An account with no change, failure or note
    /// has no lines.
    fn accounts(&self) -> BTreeMap<String, Vec<Line>> {
        let mut accounts: BTreeMap<String, Vec<Line>> = BTreeMap::new();
        for entry in &self.plan.entries {
            accounts
                .entry(heading(entry.address.provider, &entry.address.account))
                .or_default()
                .push(planned(entry));
        }
        for failed in &self.plan.failed {
            let line = Line::new(Mark::Failed, Name::default())
                .with(Detail::text(failed.failure.message()));
            accounts
                .entry(heading(failed.provider, &failed.account))
                .or_default()
                .push(line);
        }
        for note in self.plan.notes.iter() {
            let name = Name::new(note.kind.replace('_', " "), "");
            let line = Line::new(Mark::Left, name).with(Detail::text(&note.text));
            accounts
                .entry(heading(note.provider, &note.account))
                .or_default()
                .push(line);
        }
        for lines in accounts.values_mut() {
            lines.sort_by(|one, two| (one.mark, &one.name).cmp(&(two.mark, &two.name)));
        }
        accounts
    }

    /// Returns the table of every account's lines, laid out for `layout`.
    pub(super) fn table(&self, layout: &Layout) -> Table {
        let accounts = self.accounts();
        layout.table(accounts.values().flatten().map(|line| &line.name))
    }

    /// Returns the section's count: the mark of each object, and a failure for each account
    /// that could not be planned.
    pub(super) fn count(&self) -> Count {
        let entries = self.plan.entries.iter();
        let marks = entries.map(|entry| Mark::from(&entry.change));
        let failed = self.plan.failed.iter().map(|_| Mark::Failed);
        let unchanged = std::iter::repeat_n(Mark::Unchanged, self.plan.unchanged);
        marks.chain(failed).chain(unchanged).collect()
    }

    /// Returns the section laid out for `layout`: each account's heading and lines, a blank line
    /// between them, or `accounts  <count> unchanged` when no account has a line. Nothing when no
    /// account holds an object.
    pub(super) fn render(&self, layout: &Layout) -> String {
        let accounts = self.accounts();
        if accounts.is_empty() {
            let unchanged = self.plan.unchanged;
            if unchanged == 0 {
                return String::new();
            }
            return format!("{}  {unchanged} unchanged\n", Heading("accounts"));
        }
        let table = self.table(layout);
        let accounts: Vec<String> = accounts
            .iter()
            .map(|(heading, lines)| {
                let lines: String = lines.iter().map(|line| table.line(line) + "\n").collect();
                format!("{}\n{lines}", Heading(heading))
            })
            .collect();
        accounts.join("\n")
    }

    /// Returns whether the section printed a failed line: an account that could not be planned,
    /// or an object whose plan failed.
    pub(super) fn failed(&self) -> bool {
        !self.plan.failed.is_empty()
            || (self.plan.entries.iter()).any(|entry| matches!(entry.change, Change::Failed(_)))
    }

    /// Plans again and makes the plan's changes still as shown, with a bar in `live` while it
    /// runs, printing a line of each change made and of each object changed since the plan,
    /// laid out for `layout`. Returns the count of each change's outcome.
    ///
    /// # Errors
    ///
    /// A change failing, which stops its account; an object left, as one changed since the plan
    /// or of an account stopped.
    pub(super) async fn publish(self, layout: &Layout, live: &Live) -> Result<Count> {
        let table = self.table(layout);
        let mut marks = Vec::new();
        let mut stopped = Vec::new();
        let report = |address: &Address, made: &Outcome| {
            if matches!(made, Outcome::Failed(_) | Outcome::Left(_)) {
                stopped.push(format!("{address} {made}"));
            }
            let line = outcome(address, made.clone());
            marks.push(line.mark);
            live.print(&table.line(&line));
        };
        {
            let name = Name::from("accounts");
            let _bar = live.bar(layout.table([&name]), &name, "applying");
            provision::apply(&self.accounts, &self.plan, report).await;
        }
        if !stopped.is_empty() {
            return Err(anyhow!("stopped: {}", stopped.join("; ")));
        }
        Ok(marks.into_iter().collect())
    }
}

impl From<&Change> for Mark {
    fn from(change: &Change) -> Mark {
        match change {
            Change::Create | Change::Pending(_) => Mark::New,
            Change::Update(_) | Change::Replace(_) => Mark::Change,
            Change::Delete | Change::Retire => Mark::Remove,
            Change::Failed(_) => Mark::Failed,
        }
    }
}

/// Returns an account's heading: `<provider> · <account>`.
fn heading(provider: &str, account: &str) -> String {
    format!("{provider} · {account}")
}

/// Returns the name of the object at `address` below its account: its kind with `_` as a space,
/// then its key with `/` as a space, none where the key is the account's own name.
fn name(address: &Address) -> Name {
    let kind = address.kind.replace('_', " ");
    if address.key == address.account {
        return Name::new(kind, "");
    }
    Name::new(kind, address.key.replace('/', " "))
}

/// Returns the line `diff` prints of `entry`: the fields a new object is created with, each
/// field that changes as held and declared, the field's name left out of an object that holds
/// that field alone, the fields a deleted object holds, what a pending one waits on, or why it
/// fails, a field that is none left out, as is a record's mark; then `from <host>` of a record a
/// host states or derives, or `from the locket` of one the locket states, as its mark says; then
/// what the change does.
fn planned(entry: &Entry) -> Line {
    let mark = entry
        .fields
        .get("comment")
        .and_then(serde_json::Value::as_str)
        .and_then(provision::marked);
    let fields = || {
        let shown = (entry.fields.iter())
            .filter(|(field, value)| !value.is_null() && (*field != "comment" || mark.is_none()))
            .map(|(field, value)| (field.clone(), provision::text(value)));
        Detail::Fields(shown.collect())
    };
    let shown = match &entry.change {
        Change::Create | Change::Delete => Some(fields()),
        Change::Update(differences) | Change::Replace(differences) => {
            let single = entry.fields.len() == 1 && differences.len() == 1;
            let changes = differences.iter().map(|difference| {
                let field = if single { "" } else { &difference.field };
                let held = provision::text(&difference.held);
                let declared = provision::text(&difference.declared);
                (field.to_owned(), held, declared)
            });
            Some(Detail::Changes(changes.collect()))
        }
        Change::Retire => None,
        Change::Pending(awaited) => Some(Detail::text(format!("waits on {awaited}"))),
        Change::Failed(failure) => Some(Detail::text(failure.message())),
    };
    let from = mark.map(|(_, host)| match host {
        Some(host) => Detail::text(format!("from {host}")),
        None => Detail::text("from the locket"),
    });
    let effect = entry.effect.map(Detail::text);
    [shown, from, effect].into_iter().flatten().fold(
        Line::new(Mark::from(&entry.change), name(&entry.address)),
        Line::with,
    )
}

/// Returns the line of a change the apply reports as `made`: failed with why; left with why;
/// absent, its deletion found made, left with `absent` before why; and done for a change made.
pub(super) fn outcome(address: &Address, made: Outcome) -> Line {
    let name = name(address);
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

    use provision::engine::Failed;
    use provision::{Difference, Failure, Note, Plan};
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

    /// Returns the address of the object of `kind` at `key` in `account` of `provider`.
    fn at(provider: &'static str, account: &str, kind: &'static str, key: &str) -> Address {
        Address {
            provider,
            account: account.to_owned(),
            kind,
            key: key.to_owned(),
        }
    }

    /// Returns the zone's setting `id`.
    pub(in crate::deploy) fn setting(id: &str) -> Address {
        at("cloudflare", ZONE, "setting", id)
    }

    /// Returns the zone's TXT record at its apex, the one of its type at its name.
    pub(in crate::deploy) fn verification() -> Address {
        at("cloudflare", ZONE, "dns_record", &format!("TXT/{ZONE}"))
    }

    /// Returns the zone's bot management.
    pub(in crate::deploy) fn bot() -> Address {
        at("cloudflare", ZONE, "bot_management", ZONE)
    }

    fn fields(value: Json) -> BTreeMap<String, Json> {
        serde_json::from_value(value).expect("fields")
    }

    fn difference(field: &str, held: &str, declared: &str) -> Difference {
        Difference {
            field: field.to_owned(),
            held: json!(held),
            declared: json!(declared),
        }
    }

    /// Returns the accounts section of `plan`, over no account.
    fn section(plan: Plan) -> Accounts<'static> {
        Accounts {
            accounts: provision::Accounts::new(None),
            plan,
        }
    }

    /// The accounts of the owner's run: one Cloudflare zone, whose TXT record is new, whose bot
    /// management changes two fields and three settings one each, and two objects unchanged.
    pub(in crate::deploy) fn esther() -> Accounts<'static> {
        let value = |value: &str| fields(json!({ "value": value }));
        let update = |address, held, declared| {
            Entry::shown(
                address,
                Change::Update(vec![difference("value", held, declared)]),
                None,
                value(declared),
            )
        };
        let record = json!({
            "content": VERIFICATION, "proxied": false, "ttl": 3600, "priority": null,
            "comment": null,
        });
        let entries = vec![
            Entry::shown(verification(), Change::Create, None, fields(record)),
            Entry::shown(
                bot(),
                Change::Update(vec![
                    difference("ai_training", "disabled", "disallow"),
                    difference("ai_user", "disabled", "only_on_ad_pages"),
                ]),
                None,
                fields(json!({ "ai_training": "disallow", "ai_user": "only_on_ad_pages" })),
            ),
            update(setting("always_use_https"), "off", "on"),
            update(setting("min_tls_version"), "1.0", "1.2"),
            update(setting("ssl"), "full", "strict"),
        ];
        section(Plan {
            entries,
            unchanged: 2,
            ..Plan::default()
        })
    }

    /// Accounts of one GitHub owner whose plan creates a repository and whose token does not
    /// open, so an apply of them reads nothing and fails the section.
    pub(in crate::deploy) fn unopened() -> Accounts<'static> {
        let files = BTreeMap::from([(
            (String::from("github"), String::from("012-dev")),
            "[repositories.website]\ndescription = \"012.dev\""
                .parse()
                .expect("TOML"),
        )]);
        let unread = |_: &str| Err(Failure::Refused(String::from("unread")));
        let accounts = provision::open(&files, None, unread, None).expect("the accounts");
        let created = Entry::shown(
            at("github", "012-dev", "repository", "website"),
            Change::Create,
            None,
            fields(json!({ "description": "012.dev" })),
        );
        Accounts {
            accounts,
            plan: Plan {
                entries: vec![created],
                ..Plan::default()
            },
        }
    }

    /// Accounts with no account.
    pub(in crate::deploy) fn empty() -> Accounts<'static> {
        section(Plan::default())
    }

    // An object is named below its account, its kind's `_` and its key's `/` as spaces, and
    // with no key where its key is its account's name.
    #[test]
    fn an_object_is_named_below_its_account() {
        assert_eq!(
            name(&verification()).plain(),
            format!("dns record TXT {ZONE}")
        );
        assert_eq!(name(&setting("ssl")).plain(), "setting ssl");
        assert_eq!(name(&bot()).plain(), "bot management");
    }

    // An account whose token does not open is one failed line under its heading; an account's
    // lines stand together, what is new with its fields, what changes with the fields that
    // differ, what is deleted with what it holds and what retires with what that does.
    #[tokio::test]
    async fn the_plan_is_printed_per_account() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let github = infrastructure.path().join("accounts/github");
        fs_err::create_dir_all(&github).expect("the provider");
        fs_err::write(github.join("012-dev.toml"), "").expect("the account");
        let seed = infrastructure.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        let root = Seed::<Root>::read(&seed).expect("the seed");
        let layout = Layout::default();
        let unread = Accounts::plan(
            infrastructure.path(),
            &root,
            None,
            None,
            &layout,
            &Live::new(&layout),
        )
        .await
        .expect("the plan");
        expect_test::expect![[r#"
            github · 012-dev
              ✗ secret `accounts/github/token.secret` not found; seal it with `locket seal accounts/github/token.secret`
        "#]]
        .assert_eq(&plain(&unread.render(&layout)));

        let repository = |name: &str| at("github", "012-dev", "repository", name);
        let entries = vec![
            Entry::shown(
                repository("notes"),
                Change::Create,
                None,
                fields(json!({ "description": "Notes", "homepage": null })),
            ),
            Entry::shown(
                repository("website"),
                Change::Update(vec![difference("description", "old", "012.dev")]),
                None,
                fields(json!({ "description": "012.dev", "archived": false })),
            ),
            Entry::shown(
                repository("old"),
                Change::Retire,
                Some("read-only once archived"),
                fields(json!({ "archived": true })),
            ),
            Entry::shown(
                at("github", "012-dev", "membership", "someone"),
                Change::Delete,
                None,
                fields(json!({ "role": "member" })),
            ),
        ];
        let failed = Failed {
            provider: "cloudflare",
            account: String::from("012.dev"),
            failure: Failure::Refused(String::from("secret not found")),
        };
        let accounts = section(Plan {
            entries,
            failed: vec![failed],
            ..Plan::default()
        });
        expect_test::expect![[r#"
            cloudflare · 012.dev
              ✗ secret not found

            github · 012-dev
              + repository notes    description Notes
              ~ repository website  description  old → 012.dev
              - membership someone  role member
              - repository old      read-only once archived
        "#]]
        .assert_eq(&plain(&accounts.render(&layout)));
    }

    // A record's mark is not printed: a host's record is printed from the host and the locket's
    // from the locket, and a record that waits on another account's object names it.
    #[test]
    fn a_records_source_is_printed_from_its_mark() {
        let id = "8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34";
        let record = |key: &str, comment: String| {
            Entry::shown(
                at("cloudflare", "example.com", "dns_record", key),
                Change::Create,
                None,
                fields(json!({
                    "content": "mail.example.com", "ttl": 1, "proxied": false,
                    "priority": 10, "comment": comment,
                })),
            )
        };
        let address = at("google-cloud", "acme-infra", "address", "us-central1/mail");
        let entries = vec![
            record("MX/example.com", format!("locket {id} mail")),
            record("MX/other.example.com", format!("locket {id}")),
            Entry::shown(
                at(
                    "cloudflare",
                    "example.com",
                    "dns_record",
                    "A/mail.example.com",
                ),
                Change::Pending(address),
                None,
                BTreeMap::new(),
            ),
        ];
        let accounts = section(Plan {
            entries,
            ..Plan::default()
        });
        expect_test::expect![[r#"
            cloudflare · example.com
              + dns record A mail.example.com    waits on google-cloud/acme-infra/address/us-central1/mail
              + dns record MX example.com        content mail.example.com · priority 10 · proxied false · ttl 1
                                                 from mail
              + dns record MX other.example.com  content mail.example.com · priority 10 · proxied false · ttl 1
                                                 from the locket
        "#]]
        .assert_eq(&plain(&accounts.render(&Layout::default())));
    }

    // A section with no change, failure or note is one line of its total; an account's note
    // prints under its heading.
    #[test]
    fn an_unchanged_section_is_one_line() {
        let accounts = section(Plan {
            unchanged: 1,
            ..Plan::default()
        });
        assert_eq!(
            plain(&accounts.render(&Layout::default())),
            "accounts  1 unchanged\n"
        );
        let note = Note {
            provider: "github",
            account: String::from("012-dev"),
            kind: "repository",
            text: String::from("`notes` is held and not declared, and kept"),
        };
        let accounts = section(Plan {
            notes: vec![note],
            unchanged: 1,
            ..Plan::default()
        });
        assert_eq!(
            plain(&accounts.render(&Layout::default())),
            "github · 012-dev\n  · repository  `notes` is held and not declared, and kept\n"
        );
    }

    // An object whose plan failed, or an account that could not be planned, fails the section,
    // so `diff` exits non-zero when it prints a failed line.
    #[test]
    fn a_failed_object_fails_the_section() {
        let old = at("github", "012-dev", "repository", "old");
        let refused = Change::Failed(Failure::Refused(String::from("`old` is held twice")));
        assert!(!empty().failed());
        let failing = section(Plan {
            entries: vec![Entry::shown(old, refused, None, BTreeMap::new())],
            ..Plan::default()
        });
        assert!(failing.failed());
    }

    // The cloud hosts whose instance the plan creates are those it creates, and those it
    // restarts are those it creates, replaces or sets; an instance the plan fails, as one whose
    // image this machine cannot give, refuses the plan with why.
    #[test]
    fn a_cloud_host_whose_instance_fails_is_refused_first() {
        let instance = at("google-cloud", "acme-infra", "instance", "forge");
        let creating = section(Plan {
            entries: vec![Entry::shown(
                instance.clone(),
                Change::Create,
                None,
                BTreeMap::new(),
            )],
            ..Plan::default()
        });
        let forge: identity::Name = "forge".parse().expect("a name");
        assert_eq!(creating.created(), BTreeSet::from([forge.clone()]));
        assert_eq!(creating.restarted(), BTreeSet::from([forge.clone()]));
        let setting = section(Plan {
            entries: vec![
                Entry::shown(
                    instance.clone(),
                    Change::Update(Vec::new()),
                    None,
                    BTreeMap::new(),
                ),
                Entry::shown(
                    at("google-cloud", "acme-infra", "instance", "old"),
                    Change::Delete,
                    None,
                    BTreeMap::new(),
                ),
            ],
            ..Plan::default()
        });
        assert!(setting.created().is_empty());
        assert_eq!(setting.restarted(), BTreeSet::from([forge]));
        creating.imaged().expect("nothing fails");
        let why = "cannot give the image of host `forge`";
        let failing = section(Plan {
            entries: vec![Entry::shown(
                instance,
                Change::Failed(Failure::Refused(why.to_owned())),
                None,
                BTreeMap::new(),
            )],
            ..Plan::default()
        });
        assert!(failing.created().is_empty());
        assert_eq!(failing.imaged().expect_err("no image").to_string(), why);
    }
}
