//! The accounts under `accounts/<vendor>/`, each held to its file by its vendor's provider: each
//! component of the command that exports `locket:account/provider` plans each account of its
//! vendor, and a deploy shows the plans with every other and applies them on the same consent.

use std::collections::BTreeMap;
use std::fmt;

use kernel::Kernel;
use schema::Name;
use schema::declaration::Component;
use schema::provider::account::{self, Apply, Change, Plan};

use crate::render::{self, Line, Mark, Planned as _};
use crate::send::{self, ASK};

/// An account: the vendor whose provider holds it, and its name, its file's stem.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Account {
    /// The vendor, whose provider is the component of its name.
    pub(crate) vendor: Name,
    /// The account's name.
    pub(crate) name: String,
}

impl fmt::Display for Account {
    /// Writes the vendor and the account: `cloudflare example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.vendor, self.name)
    }
}

/// Returns each account of `accounts`, each vendor's files by account, whose vendor's component
/// of `command` exports `interface`, with its file's text.
pub(crate) fn answering<'a>(
    command: &BTreeMap<Name, Component>,
    accounts: &'a BTreeMap<Name, BTreeMap<String, String>>,
    interface: &str,
) -> Vec<(Account, &'a str)> {
    let exports = |vendor: &Name| {
        command
            .get(vendor)
            .is_some_and(|component| component.world.exports.iter().any(|e| e == interface))
    };
    accounts
        .iter()
        .filter(|(vendor, _)| exports(vendor))
        .flat_map(|(vendor, files)| {
            files.iter().map(|(name, text)| {
                let account = Account {
                    vendor: vendor.clone(),
                    name: name.clone(),
                };
                (account, text.as_str())
            })
        })
        .collect()
}

/// Each account's plan, or why its provider answered none.
#[derive(Debug, Default)]
pub(crate) struct Plans(Vec<(Account, schema::Result<Vec<Change>>)>);

impl Plans {
    /// Returns the plan of each account of `accounts` whose vendor's component of `command`
    /// exports `locket:account/provider`, asked of the operator's kernel `kernel`.
    pub(crate) async fn read(
        kernel: &Kernel,
        command: &BTreeMap<Name, Component>,
        accounts: &BTreeMap<Name, BTreeMap<String, String>>,
    ) -> Plans {
        let mut plans = Vec::new();
        for (account, text) in answering(command, accounts, account::INTERFACE) {
            let plan = Plan {
                account: account.name.clone(),
                settings: text.to_owned(),
            };
            let answer = send::request(kernel, None, &account.vendor, &plan, ASK).await;
            plans.push((account, answer));
        }
        Plans(plans)
    }

    /// Returns a line for each change of each plan, and one for each account whose provider
    /// answered no plan: none for an account with nothing to change.
    pub(crate) fn lines(&self) -> Vec<Line> {
        let line = |(account, plan): &(Account, schema::Result<Vec<Change>>)| match plan {
            Ok(changes) => render::plan(&account.to_string(), changes),
            Err(error) => vec![Line::new(Mark::Failed, format!("{account}: {error}"))],
        };
        self.0.iter().flat_map(line).collect()
    }

    /// Returns whether a plan changes something.
    pub(crate) fn changes(&self) -> bool {
        let changes =
            |plan: &schema::Result<Vec<Change>>| plan.as_ref().is_ok_and(|c| !c.is_empty());
        self.0.iter().any(|(_, plan)| changes(plan))
    }

    /// Returns whether a provider answered no plan.
    pub(crate) fn failed(&self) -> bool {
        self.0.iter().any(|(_, plan)| plan.is_err())
    }

    /// Has each account's provider make the changes of its plan, through the operator's kernel
    /// `kernel`; returns whether each was made, and a line of the outcome of each.
    pub(crate) async fn apply(&self, kernel: &Kernel) -> (bool, Vec<Line>) {
        let mut made = true;
        let mut lines = Vec::new();
        for (account, plan) in &self.0 {
            let Some(changes) = plan.as_ref().ok().filter(|changes| !changes.is_empty()) else {
                continue;
            };
            let apply = Apply {
                account: account.name.clone(),
                changes: changes.clone(),
            };
            match send::request(kernel, None, &account.vendor, &apply, ASK).await {
                Ok(outcomes) => {
                    made &= outcomes
                        .iter()
                        .all(|outcome| outcome.mark() != Mark::Failed);
                    let label = account.to_string();
                    lines.extend(
                        outcomes
                            .iter()
                            .map(|outcome| render::outcome(&label, outcome)),
                    );
                }
                Err(error) => {
                    made = false;
                    lines.push(Line::new(Mark::Failed, format!("{account}: {error}")));
                }
            }
        }
        (made, lines)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use schema::declaration::{Grants, Source, World};
    use schema::provider::account::{Resource, Update};

    use super::*;

    fn exporting(exports: &[&str]) -> Component {
        Component {
            source: Source::Native,
            world: World {
                imports: Vec::new(),
                exports: exports.iter().map(|&export| export.to_owned()).collect(),
            },
            hosts: Vec::new(),
            names: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        }
    }

    fn account(vendor: &'static str, name: &str) -> Account {
        Account {
            vendor: Name::from_static(vendor),
            name: name.into(),
        }
    }

    // Each account is asked of the component of its vendor that exports the interface; an
    // account of a vendor whose component does not export it is not.
    #[test]
    fn each_account_is_asked_of_its_vendor_s_provider() {
        let command = BTreeMap::from([
            (
                Name::from_static("cloudflare"),
                exporting(&[account::INTERFACE]),
            ),
            (Name::from_static("google-cloud"), exporting(&[])),
        ]);
        let files = |names: &[&str]| -> BTreeMap<String, String> {
            names
                .iter()
                .map(|&name| (name.into(), format!("# {name}")))
                .collect()
        };
        let accounts = BTreeMap::from([
            (
                Name::from_static("cloudflare"),
                files(&["example.org", "example.com"]),
            ),
            (Name::from_static("google-cloud"), files(&["acme"])),
            (Name::from_static("resend"), files(&["mail"])),
        ]);
        let asked = answering(&command, &accounts, account::INTERFACE);
        assert_eq!(
            asked,
            [
                (account("cloudflare", "example.com"), "# example.com"),
                (account("cloudflare", "example.org"), "# example.org"),
            ]
        );
    }

    // A plan is a line for each change under its account, and one for an account whose provider
    // answered none; an account that changes nothing has no line.
    #[test]
    fn a_plan_is_a_line_for_each_change_of_each_account() {
        let setting = |value: &str| Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            value: value.into(),
        };
        let member = Resource {
            kind: "member".into(),
            name: "carol".into(),
            value: r#"{"role":"member"}"#.into(),
        };
        let plans = Plans(vec![
            (
                account("cloudflare", "example.org"),
                Ok(vec![Change::Update(Update {
                    from: setting(r#""off""#),
                    to: setting(r#""strict""#),
                })]),
            ),
            (account("cloudflare", "example.com"), Ok(Vec::new())),
            (
                account("github", "example"),
                Ok(vec![Change::Delete(member)]),
            ),
            (
                account("github", "other"),
                Err(schema::Error::Reject(
                    "`other` is a user, not an organization".into(),
                )),
            ),
        ]);
        assert!(plans.changes());
        assert!(plans.failed());
        let lines: Vec<String> = plans
            .lines()
            .iter()
            .map(|line| anstream::adapter::strip_str(&line.to_string()).to_string())
            .collect();
        expect![[r#"
            ~ cloudflare example.org: setting ssl "off" -> setting ssl "strict"
            - github example: member carol {"role":"member"}
            ✗ github other: `other` is a user, not an organization"#]]
        .assert_eq(&lines.join("\n"));
    }
}
