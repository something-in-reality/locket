//! `cost` prints the cost of each account, as reported by the vendor's billing.
//!
//! The operator's kernel runs the providers configured in the files, and each provider component
//! that exports `locket:infrastructure/cost` is asked for the cost of each account of its vendor. A
//! vendor with no billing API exports nothing, and its accounts are not queried. An account whose
//! file configures no billing export has no cost; this is printed as a note and is not a failure.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use anyhow::Result;
use kernel::{Kernel, Message};
use manifest::Account;
use schema::Name;
use schema::declaration::Component;
use schema::interface::COST;
use schema::provider::cost::{Charge, Cost, Month};

use crate::deploy::Refusal;
use crate::operator::{ASK, send};
use crate::plan::accounts;
use crate::{Address, Exit, Machine, Operator, Within, key};

/// The smallest charge that is shown, in millionths of a unit (half a cent).
const SHOWN: i64 = 5_000;

/// The cost of each account: `None` if its file configures no billing export, or the error if
/// its provider returned no cost.
type Costs = Vec<(Account, schema::Result<Option<Vec<Month>>>)>;

/// Writes to `out` the cost of each account in the current and previous invoice months, as
/// returned by its provider to the operator's kernel on `machine`, or a note that the account's
/// file configures no billing export. The locket is `locket` among those found by `within`, or
/// the one the files declare. Returns [`Exit::Failed`] if a provider returned no cost.
///
/// # Errors
///
/// Returns an error if reading the key, the files or the release fails, or if the kernel or
/// writing to `out` fails.
pub(crate) async fn cost(
    machine: &Machine,
    within: &Within,
    locket: Option<&Name>,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let root = key::read(machine)?;
    let directory = within.opened(machine, locket).await?;
    let release = machine.release.clone()?.definitions()?;
    let tokens = directory.tokens(&root)?;
    let files = &directory.files;
    let command = manifest::command(files, &release, &tokens).map_err(Refusal::Manifest)?;
    let operator = Operator::new(&root, Address::from(&directory.locket), machine);
    let kernel = operator.kernel(command.clone()).await?;
    let costs = costs(&kernel, &command, &files.accounts).await;
    write!(out, "{}", render(&costs))?;
    let failed = costs.iter().any(|(_, cost)| cost.is_err());
    Ok(if failed {
        Exit::Failed
    } else {
        Exit::Converged
    })
}

/// Returns the cost of each account in `accounts` whose vendor's component in `command` exports
/// `locket:infrastructure/cost`, requested through the operator's kernel `kernel`.
async fn costs(
    kernel: &Kernel,
    command: &BTreeMap<Name, Component>,
    accounts: &BTreeSet<Account>,
) -> Costs {
    let mut costs = Vec::new();
    for asked in self::accounts(command, accounts, COST) {
        let request = Cost {
            account: asked.provided(),
        };
        let message = || Message::from(request.clone());
        let answer = send(kernel, None, &asked.vendor, message, ASK).await;
        costs.push((asked, answer));
    }
    costs
}

/// Formats `micros`, in millionths of a currency unit, with two decimals, rounded half away from
/// zero.
fn money(micros: i64) -> String {
    let cents = (micros + micros.signum() * SHOWN) / 10_000;
    let sign = if cents < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", cents.abs() / 100, cents.abs() % 100)
}

/// One invoice month of a cost, as shown on one line.
struct Row<'a> {
    month: &'a str,
    currency: &'a str,
    total: i64,
    charges: &'a [Charge],
}

/// Returns an indented line for each row in `rows`, with the month, currency and aligned total,
/// followed by each charge of half a cent or more and its amount. If `rows` is empty, returns a
/// line saying there were no charges this invoice month or last.
fn lines(rows: &[Row<'_>]) -> String {
    if rows.is_empty() {
        return "  no charges this invoice month or last\n".to_owned();
    }
    let width = rows
        .iter()
        .map(|row| money(row.total).len())
        .max()
        .unwrap_or_default();
    let mut text = String::new();
    for row in rows {
        let total = money(row.total);
        text.push_str(&format!(
            "  {}  {} {total:>width$}",
            row.month, row.currency
        ));
        let charges: Vec<String> = (row.charges.iter())
            .filter(|charge| charge.micros.abs() >= SHOWN)
            .map(|charge| format!("{} {}", charge.service, money(charge.micros)))
            .collect();
        if !charges.is_empty() {
            text.push_str(&format!("  {}", charges.join(", ")));
        }
        text.push('\n');
    }
    text
}

/// Returns the text printed for `costs`. Each account has a heading followed by one of: its
/// months; a note that its file configures no billing export, naming the file to set it in; or
/// the error its provider returned. If more than one account was read, a `total` heading follows
/// with each month's total across those accounts, per currency, newest first.
fn render(costs: &[(Account, schema::Result<Option<Vec<Month>>>)]) -> String {
    let mut text = String::new();
    let mut totals: BTreeMap<(&str, &str), i64> = BTreeMap::new();
    let mut read = 0;
    for (account, cost) in costs {
        text.push_str(&format!("{account}\n"));
        match cost {
            Ok(None) => text.push_str(&format!(
                "  no billing export configured\n  help: set it in `accounts/{}/{}.toml`\n",
                account.vendor, account.name
            )),
            Ok(Some(months)) => {
                read += 1;
                let rows: Vec<Row<'_>> = (months.iter())
                    .map(|month| Row {
                        month: &month.month,
                        currency: &month.currency,
                        total: month.total(),
                        charges: &month.charges,
                    })
                    .collect();
                text.push_str(&lines(&rows));
                for month in months {
                    *totals.entry((&month.month, &month.currency)).or_default() += month.total();
                }
            }
            Err(error) => text.push_str(&format!("  error: {error}\n")),
        }
    }
    if read > 1 {
        let rows: Vec<Row<'_>> = (totals.into_iter().rev())
            .map(|((month, currency), total)| Row {
                month,
                currency,
                total,
                charges: &[],
            })
            .collect();
        text.push_str("total\n");
        text.push_str(&lines(&rows));
    }
    if costs.is_empty() {
        text.push_str("no accounts report costs\n");
    }
    text
}
