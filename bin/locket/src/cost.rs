//! `cost`: what each account cost, as its vendor's billing states it.
//!
//! The operator's kernel runs the providers the files state, and each component of them that
//! exports `locket:cost/provider` is asked the cost of each account of its vendor. A vendor with
//! no billing API exports nothing, and its accounts are not asked. An account whose file names no
//! billing export has no cost, which is noted and is no failure.

use std::collections::BTreeMap;
use std::io::Write;

use anyhow::Result;
use kernel::Kernel;
use schema::Name;
use schema::declaration::Component;
use schema::interface::COST;
use schema::provider::cost::{Charge, Cost, Month};

use crate::deploy::{self, Asked, accounts};
use crate::send::{self, ASK};
use crate::{Command, Exit};

/// The least amount a charge is shown of, in millionths: half a cent.
const SHOWN: i64 = 5_000;

/// Each account's cost, `None` where its file names no billing export, or why its provider
/// answered none.
type Costs = Vec<(Asked, schema::Result<Option<Vec<Month>>>)>;

impl Command {
    /// Writes to `out` what each account of the locket's files cost in its current and previous
    /// invoice month, as its provider answers it, or that its file names no billing export.
    /// Exits failed where a provider answered none.
    ///
    /// # Errors
    ///
    /// Returns the errors of the files, the release, the kernel and `out`.
    pub async fn cost(self, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let opened = self.open()?;
        let (_, _, declared) = self.before(&opened)?;
        let _held = deploy::lock(&self.directories, &opened.locket.name)?;
        let Command {
            root,
            release,
            directories,
            operator,
            clock,
            ..
        } = self;
        let command = declared.command;
        let kernel = deploy::start(
            &root,
            &deploy::Reach::from(&opened.locket),
            operator,
            directories,
            Some(&release),
            clock,
            command.clone(),
        )
        .await?;
        let costs = costs(&kernel, &command, &opened.directory.files.accounts).await;
        write!(out, "{}", render(&costs))?;
        let failed = costs.iter().any(|(_, cost)| cost.is_err());
        Ok(if failed {
            Exit::Failed
        } else {
            Exit::Converged
        })
    }
}

/// Returns the cost of each account of `accounts` whose vendor's component of `command` exports
/// `locket:cost/provider`, asked of the operator's kernel `kernel`.
async fn costs(
    kernel: &Kernel,
    command: &BTreeMap<Name, Component>,
    accounts: &BTreeMap<Name, BTreeMap<String, String>>,
) -> Costs {
    let mut costs = Vec::new();
    for asked in self::accounts(command, accounts, COST) {
        let request = Cost {
            account: asked.account.clone(),
        };
        let answer = send::request(kernel, None, &asked.provider, &request, ASK).await;
        costs.push((asked, answer));
    }
    costs
}

/// Returns `micros`, millionths of a currency's unit, as money: two decimals, rounded half away
/// from zero.
fn money(micros: i64) -> String {
    let cents = (micros + micros.signum() * SHOWN) / 10_000;
    let sign = if cents < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", cents.abs() / 100, cents.abs() % 100)
}

/// One invoice month of a cost, as a line shows it.
struct Row<'a> {
    month: &'a str,
    currency: &'a str,
    total: i64,
    charges: &'a [Charge],
}

/// Returns a line per row of `rows`, indented: the month, the currency and the total aligned,
/// then each charge of half a cent or more with its amount; with no row,
/// `none this invoice month or the last`.
fn lines(rows: &[Row<'_>]) -> String {
    if rows.is_empty() {
        return "  none this invoice month or the last\n".to_owned();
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

/// Returns what a person reads of `costs`: each account's heading, then each of its months, that
/// its file names no billing export with the file that names one, or why its provider answered
/// none; then, with several accounts read, a `total` heading with each month's total across them,
/// in each currency, newest first.
fn render(costs: &[(Asked, schema::Result<Option<Vec<Month>>>)]) -> String {
    let mut text = String::new();
    let mut totals: BTreeMap<(&str, &str), i64> = BTreeMap::new();
    let mut read = 0;
    for (account, cost) in costs {
        text.push_str(&format!("{account}\n"));
        match cost {
            Ok(None) => text.push_str(&format!(
                "  no billing export\n  help: name it in `accounts/{}/{}.toml`\n",
                account.provider, account.account.name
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
            Err(error) => text.push_str(&format!("  failed: {error}\n")),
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
        text.push_str("no account's provider answers its cost\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    fn month(month: &str, charges: &[(&str, i64)]) -> Month {
        Month {
            month: month.into(),
            currency: "AUD".into(),
            charges: charges
                .iter()
                .map(|&(service, micros)| Charge {
                    service: service.into(),
                    micros,
                })
                .collect(),
        }
    }

    fn account(name: &str) -> Asked {
        Asked {
            provider: Name::from_static("google-cloud"),
            account: schema::provider::Account {
                name: name.into(),
                file: String::new(),
            },
        }
    }

    // Each account's months show their totals aligned and each charge of half a cent or more;
    // several accounts read are totalled by month; an account whose file names no billing export
    // says so with the file that names one; a provider that answered none says why.
    #[test]
    fn a_cost_is_each_invoice_month_by_service() {
        let web = vec![
            month(
                "2026-12",
                &[
                    ("Compute Engine", 10_000_000),
                    ("Cloud Storage", 2_350_000),
                    ("Networking", 1_000),
                ],
            ),
            month("2026-11", &[("Compute Engine", 130_100_000)]),
        ];
        let costs = vec![
            (account("web"), Ok(Some(web))),
            (account("idle"), Ok(Some(Vec::new()))),
            (account("plain"), Ok(None)),
            (
                account("mail"),
                Ok(Some(vec![month(
                    "2026-12",
                    &[("Compute Engine", 5_005_000)],
                )])),
            ),
            (
                account("other"),
                Err(schema::Error::Reject("answered 403: access denied".into())),
            ),
        ];
        expect![[r#"
            google-cloud web
              2026-12  AUD  12.35  Compute Engine 10.00, Cloud Storage 2.35
              2026-11  AUD 130.10  Compute Engine 130.10
            google-cloud idle
              none this invoice month or the last
            google-cloud plain
              no billing export
              help: name it in `accounts/google-cloud/plain.toml`
            google-cloud mail
              2026-12  AUD 5.01  Compute Engine 5.01
            google-cloud other
              failed: answered 403: access denied
            total
              2026-12  AUD  17.36
              2026-11  AUD 130.10
        "#]]
        .assert_eq(&render(&costs));
        assert_eq!(money(-1_234_567), "-1.23");
        assert_eq!(money(4_999), "0.00");
    }
}
