//! [`Services`]: the services section of `apply`, which needs the root seed and `services/`
//! alone. It reads what each account holds, prints per account what is new, what changes and
//! what is undeclared, with a note of a creation that may be a rename and of what the provider's
//! answers hold that belmont does not read; asks at the terminal of each undeclared resource,
//! each replacement and each change that destroys or discloses something; and makes the changes
//! still as shown.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use anstream::println;
use anyhow::{Context as _, Result};
use identity::{Root, Seed};
use provision::{Accounts, Change, Resource, SERVICES};

use super::{WORD, changes, line};
use crate::columns::Columns;
use crate::style::Heading;
use crate::terminal::{self, Answer};

/// The services section's plan: the accounts, and what each holds against its declaration. Its
/// `Display` is the section on standard output: its heading, its lines, each account's together,
/// and its count.
#[derive(Debug)]
pub(super) struct Services {
    accounts: Accounts,
    plan: provision::Plan,
}

/// The services section's plan with its answers: the resources whose removal or replacement was
/// agreed to.
#[derive(Debug)]
pub(super) struct Agreed {
    services: Services,
    agreed: BTreeSet<Resource>,
}

impl Services {
    /// Reads the accounts `services/` declares in the infrastructure directory `infrastructure`,
    /// each provider's token opened under `root`, and plans them against what each account holds.
    ///
    /// # Errors
    ///
    /// `services/` failing to read, or an account's files breaking their provider's grammar.
    pub(super) async fn plan(infrastructure: &Path, root: &Seed<Root>) -> Result<Services> {
        #[expect(clippy::disallowed_methods, reason = "apply reads the accounts")]
        let accounts = declaration::services(infrastructure, root)
            .with_context(|| format!("reading {}", infrastructure.join(SERVICES).display()))?;
        let plan = accounts.plan().await;
        Ok(Services { accounts, plan })
    }

    /// Returns each line: `<subject> <word> <detail>`, a resource that changes, is new, undeclared
    /// or failed; a provider or an account that could not be read, failed; and each note of the
    /// plan, of an account or a resource, in the order of their subjects, so each account's lines
    /// stand together.
    fn lines(&self) -> Vec<(String, &'static str, String)> {
        let entries = self
            .plan
            .entries()
            .iter()
            .filter(|entry| entry.change != Change::Unchanged)
            .map(|entry| (entry.resource.to_string(), entry.word(), entry.detail()));
        let unread = self
            .plan
            .unread()
            .iter()
            .map(|(subject, why)| (subject.clone(), "failed", why.message().to_owned()));
        let notes = self
            .plan
            .notes()
            .iter()
            .map(|(subject, text)| (subject.clone(), "note", text.clone()));
        let mut lines: Vec<_> = entries.chain(unread).chain(notes).collect();
        lines.sort();
        lines
    }

    /// Returns the columns of the section's lines: the subject's as wide as the longest, the
    /// word's as wide as [`WORD`].
    fn columns(&self) -> Columns {
        let lines = self.lines();
        Columns::fit(lines.iter().map(|(subject, ..)| [subject.as_str(), WORD]))
    }

    /// Returns the section's closing line: how many resources are new, change, are undeclared,
    /// are unchanged and failed, with each provider or account that could not be read.
    fn count(&self) -> String {
        let entries = self.plan.entries();
        let count =
            |of: fn(&Change) -> bool| entries.iter().filter(|entry| of(&entry.change)).count();
        let failed = count(|change| matches!(change, Change::Failed(_))) + self.plan.unread().len();
        format!(
            "{} new, {}, {} undeclared, {} unchanged, {failed} failed",
            count(|change| matches!(change, Change::Create(_))),
            changes(count(|change| {
                matches!(change, Change::Update { .. } | Change::Replace { .. })
            })),
            count(|change| matches!(change, Change::Undeclared(_))),
            count(|change| matches!(change, Change::Unchanged)),
        )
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

    /// Returns each question of the plan, as `apply` asks it: what agreeing does, with what it
    /// changes.
    pub(super) fn questions(&self) -> impl Iterator<Item = String> + '_ {
        self.plan
            .questions()
            .map(|question| format!("{question} ({})", question.detail()))
    }

    /// Asks each question of the plan once at the terminal, by its resource's name: whether to
    /// remove each undeclared resource, to replace each resource that needs it, and to make each
    /// change that destroys or discloses something. A question not agreed to leaves its resource
    /// as it is held; without a terminal, its line says so.
    ///
    /// # Errors
    ///
    /// The terminal failing to read.
    pub(super) fn ask(self) -> Result<Agreed> {
        let columns = self.columns();
        let mut agreed = BTreeSet::new();
        for question in self.plan.questions() {
            let resource = question.resource();
            let asked = format!("{question} ({})", question.detail());
            match terminal::ask(&asked)? {
                Answer::Yes => {
                    agreed.insert(resource.clone());
                }
                Answer::No => {}
                Answer::Unasked => {
                    let detail = format!("answer at a terminal to {question}");
                    println!("{}", line(&columns, &resource.to_string(), "left", detail));
                }
            }
        }
        Ok(Agreed {
            services: self,
            agreed,
        })
    }
}

impl fmt::Display for Services {
    /// Writes the section: its heading, each line in columns, and its count.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(formatter, "{}", Heading("services"))?;
        let columns = self.columns();
        for (subject, word, detail) in self.lines() {
            writeln!(formatter, "{}", line(&columns, &subject, word, detail))?;
        }
        writeln!(formatter, "{}", self.count())
    }
}

impl Agreed {
    /// Plans again and makes the plan's changes still as shown, each removal and replacement as
    /// agreed, printing a line of each change made and of each resource changed since the plan.
    ///
    /// # Errors
    ///
    /// A change failing, which stops its account at its step; a kind whose plan holds a failure;
    /// an account unread; a resource changed since the plan.
    pub(super) async fn publish(self) -> Result<()> {
        let Agreed { services, agreed } = self;
        let columns = services.columns();
        let report = |resource: &Resource, word: &str, detail: String| {
            println!("{}", line(&columns, &resource.to_string(), word, detail));
        };
        services
            .accounts
            .pass(&services.plan, &agreed, report)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io;

    use provision::{Declaration, Failure, Held, Kind, Listed, Listing, Provider, Source, github};
    use serde_json::json;

    use super::*;

    fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    // The section reads `services/` with no cluster beside it: two Cloudflare zones whose
    // provider's token is missing are one failed line; a GitHub owner's lines stand together,
    // what is new, what changes with the fields that differ, and what is undeclared with what it
    // holds; the closing line counts them.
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
        let unread = Services::plan(infrastructure.path(), &root)
            .await
            .expect("the plan");
        assert_eq!(
            plain(&unread.to_string()),
            "services\n\
             cloudflare  failed      expected the secret services/cloudflare/token.secret, found \
             none; seal it with `belmont secret services/cloudflare/token.secret`\n\
             0 new, 0 changes, 0 undeclared, 0 unchanged, 1 failed\n"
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
                    "expected the secret services/cloudflare/token.secret, found none",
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
            accounts: declaration.open(|_| Err(io::Error::other("unread"))),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            plain(&services.to_string()),
            "services\n\
             cloudflare                         failed      expected the secret \
             services/cloudflare/token.secret, found none\n\
             github/012-dev/repository/notes    new         description: Notes\n\
             github/012-dev/repository/old      undeclared  archived: false, description: retired\n\
             github/012-dev/repository/website  changes     description: old -> 012.dev\n\
             1 new, 1 change, 1 undeclared, 0 unchanged, 1 failed\n"
        );
        let questions: Vec<String> = services.questions().collect();
        assert!(
            questions
                .iter()
                .any(|question| question.starts_with("archive github/012-dev/repository/old (")),
            "{questions:?}"
        );
    }

    // A new repository whose fields an undeclared one holds is noted as a possible rename, and
    // what the owner's answers hold that belmont does not read is noted once for the account.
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
            accounts: declaration.open(|_| Err(io::Error::other("unread"))),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            plain(&services.to_string()),
            "services\n\
             github/012-dev                     note        the provider's answers hold what \
             belmont does not read: [].topics, [].watchers\n\
             github/012-dev/repository/site     new         description: 012.dev\n\
             github/012-dev/repository/site     note        may be a rename of \
             github/012-dev/repository/website, which holds its fields\n\
             github/012-dev/repository/website  undeclared  archived: false, description: 012.dev\n\
             1 new, 0 changes, 1 undeclared, 0 unchanged, 0 failed\n"
        );
    }

    // Without a terminal nobody answers: each question leaves its resource as held and agrees
    // to nothing.
    #[test]
    fn a_question_nobody_answered_agrees_to_nothing() {
        let declaration = Declaration::new([Source {
            provider: "github",
            account: "012-dev",
            default: "",
            files: BTreeMap::new(),
        }])
        .expect("the declaration");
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
        let services = Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread"))),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(services.questions().count(), 1);
        assert!(!terminal::is_terminal(), "the test runs without a terminal");
        let agreed = services.ask().expect("the answers");
        assert!(agreed.agreed.is_empty(), "{:?}", agreed.agreed);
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
            accounts: declaration.open(|_| Err(io::Error::other("unread"))),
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
}
