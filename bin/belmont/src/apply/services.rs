//! [`Services`]: the services section of `apply`, which needs the root seed and `services/`
//! alone. It reads what each account holds, prints per account what is new, what changes and
//! what is undeclared, asks of each undeclared resource and each replacement by name, and makes
//! the changes.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use identity::{Root, Seed};
use provision::{Accounts, Change, Resource, SERVICES};

use super::answers::{ask, terminal};
use super::line;
use crate::columns::Columns;

/// The longest word of the section's lines.
const WORD: &str = "undeclared";

/// The services section's plan: the accounts, and what each holds against its declaration. Its
/// `Display` is the section's lines on standard output, each account's together; [`Services::
/// summary`] is its closing line on standard error.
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
    /// Reads the accounts `services/` declares in the declaration at `infra`, each provider's
    /// token opened under `root`, and plans them against what each account holds.
    ///
    /// # Errors
    ///
    /// `services/` failing to read, or an account's files breaking their provider's grammar.
    pub(super) async fn plan(infra: &Path, root: &Seed<Root>) -> Result<Services> {
        #[expect(clippy::disallowed_methods, reason = "apply reads the accounts")]
        let accounts = lock::services(infra, root)
            .with_context(|| format!("reading {}", infra.join(SERVICES).display()))?;
        let plan = accounts.plan().await;
        Ok(Services { accounts, plan })
    }

    /// Returns each line: `<subject> <word> <detail>`, a resource that changes, is new, undeclared
    /// or failed, and a provider or an account that could not be read, failed, in the order of
    /// their subjects, so each account's lines stand together.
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
        let mut lines: Vec<_> = entries.chain(unread).collect();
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
    pub(super) fn summary(&self) -> String {
        let entries = self.plan.entries();
        let count =
            |of: fn(&Change) -> bool| entries.iter().filter(|entry| of(&entry.change)).count();
        let failed = count(|change| matches!(change, Change::Failed(_))) + self.plan.unread().len();
        format!(
            "services: {} new, {} change, {} undeclared, {} unchanged, {failed} failed",
            count(|change| matches!(change, Change::Create(_))),
            count(|change| matches!(change, Change::Update { .. } | Change::Replace { .. })),
            count(|change| matches!(change, Change::Undeclared(_))),
            count(|change| matches!(change, Change::Unchanged)),
        )
    }

    /// Returns whether a provider or an account could not be read.
    pub(super) fn unread(&self) -> bool {
        !self.plan.unread().is_empty()
    }

    /// Refuses each name of `delete` that names no resource the plan asks of.
    ///
    /// # Errors
    ///
    /// `delete` naming a resource the plan asks nothing of.
    pub(super) fn named(&self, delete: &BTreeSet<String>) -> Result<()> {
        let asked: BTreeSet<String> = self
            .plan
            .questions()
            .map(|question| question.resource().to_string())
            .collect();
        if let Some(unknown) = delete.difference(&asked).next() {
            bail!(
                "--delete names `{unknown}`, of which the plan asks nothing; nothing was changed"
            );
        }
        Ok(())
    }

    /// Asks each question of the plan once, by its resource's name: whether to remove each
    /// undeclared resource, to replace each resource that needs it, and to make each change that
    /// destroys or discloses something. A resource `delete` names is agreed to, and the question
    /// with what agreeing does is printed; any other is asked at a terminal. A question not agreed
    /// to leaves its resource as it is held.
    ///
    /// # Errors
    ///
    /// `delete` naming a resource the plan asks nothing of, and the terminal failing to read.
    pub(super) fn ask(self, delete: &BTreeSet<String>) -> Result<Agreed> {
        self.named(delete)?;
        let mut agreed = BTreeSet::new();
        for question in self.plan.questions() {
            let resource = question.resource();
            let detail = question.detail();
            let agree = if delete.contains(&resource.to_string()) {
                eprintln!("{question} ({detail}): agreed by --delete");
                true
            } else if terminal() {
                ask(&format!("{question} ({detail})? [y/N]"))? == 'y'
            } else {
                eprintln!(
                    "left as it is: {question}; standard input is no terminal to ask at; pass \
                     --delete '{resource}' to agree"
                );
                false
            };
            if agree {
                agreed.insert(resource.clone());
            }
        }
        Ok(Agreed {
            services: self,
            agreed,
        })
    }
}

impl fmt::Display for Services {
    /// Writes each line, in columns.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let columns = self.columns();
        for (subject, word, detail) in self.lines() {
            writeln!(formatter, "{}", line(&columns, &subject, word, detail))?;
        }
        Ok(())
    }
}

impl Agreed {
    /// Makes the plan's changes, each removal and replacement as agreed, printing a line of each
    /// change made.
    ///
    /// # Errors
    ///
    /// A change failing: the pass stops at its step.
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

    use provision::{Declaration, Failure, Held, Kind, Listed, Provider, Source, github};
    use serde_json::json;

    use super::*;

    // The section reads `services/` with no cluster beside it: two Cloudflare zones whose
    // provider's token is missing are one failed line; a GitHub owner's lines stand together,
    // what is new, what changes with the fields that differ, and what is undeclared with what it
    // holds; the closing line counts them.
    #[tokio::test]
    async fn the_plan_is_printed_per_account() {
        let infra = tempfile::tempdir().expect("a directory");
        for account in ["cloudflare/012.dev", "cloudflare/cover.dev"] {
            let dir = infra.path().join("services").join(account);
            fs_err::create_dir_all(&dir).expect("the account");
            fs_err::write(dir.join("default.toml"), "").expect("its settings");
        }
        let seed = infra.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        let root = Seed::<Root>::read(&seed).expect("the seed");
        let unread = Services::plan(infra.path(), &root).await.expect("the plan");
        assert_eq!(
            unread.to_string(),
            "cloudflare  failed      expected the secret services/cloudflare/token.secret, found \
             none; seal it with `belmont secret services/cloudflare/token.secret`\n"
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
                Ok(BTreeMap::from([(String::from("012-dev"), Ok(owner))])),
            ),
        ]);
        let services = Services {
            accounts: declaration.open(|_| Err(io::Error::other("unread"))),
            plan: provision::Plan::new(declaration.resources(), &held),
        };
        assert_eq!(
            services.to_string(),
            "cloudflare                         failed      expected the secret \
             services/cloudflare/token.secret, found none\n\
             github/012-dev/repository/notes    new         description: Notes\n\
             github/012-dev/repository/old      undeclared  archived: false, description: retired\n\
             github/012-dev/repository/website  changes     description: old -> 012.dev\n"
        );
        assert_eq!(
            services.summary(),
            "services: 1 new, 1 change, 1 undeclared, 0 unchanged, 1 failed"
        );
    }
}
