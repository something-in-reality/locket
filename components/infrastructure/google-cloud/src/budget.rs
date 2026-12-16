//! The project's budget: a Cloud Billing budget of the project's billing account, which tracks
//! the project's cost each calendar month, emails the billing account's administrators when the
//! cost passes each of its alerts, and shows the cost against the amount in Google's console.
//!
//! The project's file configures it ([`Budget`]); a file with no `[budget]` configures none. The
//! billing account is the one Cloud Billing names for the project. A budget is the project's
//! when its display name is the locket's [owner](infrastructure::owner) text and its filter
//! names the project alone, as `projects/<number>`: a plan reads, updates and deletes no other
//! budget of the billing account.

use std::fmt;
use std::str::FromStr;

use http::Method;
use infrastructure::{Held, Kind};
use locket::schema::provider::Resource;
use locket::schema::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::DeserializeFromStr;

use crate::client::BUDGETS;
use crate::file::File;
use crate::project::Project;
use crate::wire;

/// The kind of a budget, as a plan names it.
const KIND: &str = "budget";

/// Cloud Billing's API.
const BILLING: &str = "https://cloudbilling.googleapis.com/v1/";

/// `budget`: the amount the project is expected to cost each calendar month, and the
/// percentages of it at which the billing account's administrators are emailed.
///
/// ```toml
/// [budget]
/// amount = "20 AUD"
/// alerts = [50, 90, 100]
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Budget {
    /// The project whose cost it tracks.
    #[serde(skip)]
    project: String,
    /// Its name in the billing account, `billingAccounts/<id>/budgets/<id>`, or empty for the
    /// budget a file configures.
    #[serde(skip)]
    name: String,
    /// The amount each month.
    amount: Amount,
    /// The percentages of the amount at which an alert is sent, lowest first.
    alerts: Vec<u32>,
}

/// An amount of money in a currency, `20 AUD` or `12.50 AUD`, as Google's `Money` holds it.
#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr)]
pub(crate) struct Amount {
    /// The whole units.
    units: u64,
    /// The billionths of a unit.
    nanos: u32,
    /// The currency's ISO 4217 code.
    currency: String,
}

impl FromStr for Amount {
    type Err = Error;

    /// Parses `<amount> <currency>`: a decimal number with at most nine places, and an ISO 4217
    /// code.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if `text` is not of that form.
    fn from_str(text: &str) -> Result<Amount> {
        let invalid = || Error::Reject(format!("expected `<amount> <currency>`, found `{text}`"));
        let (number, currency) = text.split_once(' ').ok_or_else(invalid)?;
        let (units, fraction) = number.split_once('.').unwrap_or((number, ""));
        let code = currency.len() == 3 && currency.bytes().all(|byte| byte.is_ascii_uppercase());
        if !code || fraction.len() > 9 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        Ok(Amount {
            units: units.parse().map_err(|_| invalid())?,
            nanos: format!("{fraction:0<9}").parse().map_err(|_| invalid())?,
            currency: currency.to_owned(),
        })
    }
}

impl fmt::Display for Amount {
    /// Writes the number with no trailing zeros, then the currency: `12.5 AUD`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let number = format!("{}.{:09}", self.units, self.nanos);
        let number = number.trim_end_matches('0').trim_end_matches('.');
        write!(f, "{number} {}", self.currency)
    }
}

/// Returns the budget `file` configures for `project`: one, or none.
pub(crate) fn stated(file: &File, project: &str) -> Vec<Budget> {
    let budget = file.budget.clone().map(|mut budget| {
        budget.project = project.to_owned();
        budget.alerts.sort_unstable();
        budget
    });
    budget.into_iter().collect()
}

/// Returns `budget`, a budget of the billing account, as a budget of `project`.
fn held(budget: wire::Budget, project: &str) -> Budget {
    let money = budget.amount.specified_amount;
    let percent = |rule: &wire::ThresholdRule| (rule.threshold_percent * 100.0).round() as u32;
    let mut alerts: Vec<u32> = budget.threshold_rules.iter().map(percent).collect();
    alerts.sort_unstable();
    Budget {
        project: project.to_owned(),
        name: budget.name,
        amount: Amount {
            units: money.units,
            nanos: money.nanos,
            currency: money.currency_code,
        },
        alerts,
    }
}

/// The billing account of a project, as one request reaches it.
#[derive(Debug)]
pub(crate) struct Billing {
    project: Project,
    /// The billing account, `billingAccounts/<id>`.
    account: String,
    /// The project as a budget's filter names it, `projects/<number>`.
    filter: String,
}

impl Billing {
    /// Returns the billing account of `project`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if the project has no billing account.
    pub(crate) async fn of(project: Project) -> Result<Billing> {
        let client = project.client();
        let url = format!("{BILLING}projects/{}/billingInfo", client.project());
        let info: wire::BillingInfo = client.call(Method::GET, &url, None).await?;
        let account = info
            .billing_account_name
            .filter(|account| !account.is_empty());
        let account = account.ok_or_else(|| {
            Error::Reject(format!(
                "project `{}` has no billing account",
                client.project()
            ))
        })?;
        let filter = format!("projects/{}", project.number().await?);
        Ok(Billing {
            project,
            account,
            filter,
        })
    }

    /// Returns the request body that makes `budget` the project's budget.
    fn body(&self, budget: &Budget) -> Value {
        let alert = |percent: &u32| json!({ "thresholdPercent": f64::from(*percent) / 100.0 });
        json!({
            "displayName": self.project.locket().owner(),
            "budgetFilter": { "projects": [self.filter], "calendarPeriod": "MONTH" },
            "amount": { "specifiedAmount": {
                "currencyCode": budget.amount.currency,
                "units": budget.amount.units.to_string(),
                "nanos": budget.amount.nanos,
            } },
            "thresholdRules": budget.alerts.iter().map(alert).collect::<Vec<_>>(),
        })
    }
}

/// The project's budget.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budgets;

impl Kind for Budgets {
    type Account = Billing;
    type Resource = Budget;
    type Content = ();

    fn resource(budget: &Budget) -> Resource {
        let alerts: Vec<String> = budget
            .alerts
            .iter()
            .map(|alert| format!("{alert}%"))
            .collect();
        Resource {
            kind: KIND.to_owned(),
            name: budget.project.clone(),
            state: format!("{} a month, alerts at {}", budget.amount, alerts.join(" ")),
        }
    }

    async fn list(billing: &Billing, _: &[Budget]) -> Result<Vec<Held<Budget>>> {
        let budgets = billing.project.client().budgets(&billing.account).await?;
        let project = billing.project.client().project();
        let locket = billing.project.locket();
        let own = budgets.into_iter().filter(|budget| {
            locket.marks(budget.display_name.as_deref())
                && budget.budget_filter.projects == [billing.filter.as_str()]
        });
        Ok(own
            .map(|budget| Held::owned(held(budget, project)))
            .collect())
    }

    async fn create(billing: &Billing, budget: &Budget, (): ()) -> Result<Budget> {
        let url = format!("{BUDGETS}{}/budgets", billing.account);
        let body = billing.body(budget);
        let client = billing.project.client();
        Ok(held(
            client.call(Method::POST, &url, Some(&body)).await?,
            client.project(),
        ))
    }

    async fn update(billing: &Billing, from: &Budget, to: &Budget) -> Result<Budget> {
        let url = format!("{BUDGETS}{}?updateMask=amount,thresholdRules", from.name);
        let body = billing.body(to);
        let client = billing.project.client();
        Ok(held(
            client.call(Method::PATCH, &url, Some(&body)).await?,
            client.project(),
        ))
    }

    async fn delete(billing: &Billing, budget: &Budget) -> Result<()> {
        let url = format!("{BUDGETS}{}", budget.name);
        billing.project.client().remove(&url).await
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use locket::schema::provider::Change;

    use super::*;

    /// Returns the budget of the project `acme` that `table`, the body of `[budget]`, configures.
    fn configured(table: &str) -> Budget {
        let file: File = format!("[budget]\n{table}")
            .parse()
            .expect("a project's file");
        stated(&file, "acme").remove(0)
    }

    /// Returns `budget` as the billing account holds it.
    fn owned(budget: &Budget) -> Held<Budget> {
        let name = "billingAccounts/012345-6789AB-CDEF01/budgets/1".to_owned();
        Held::owned(Budget {
            name,
            ..budget.clone()
        })
    }

    #[test]
    fn a_budget_is_created_changed_in_place_and_deleted_with_its_table() {
        let budget = configured("amount = \"20 AUD\"\nalerts = [100, 50, 90]");
        let shown = Budgets::resource(&budget).to_string();
        assert_eq!(shown, "budget acme 20 AUD a month, alerts at 50% 90% 100%");
        let made = infrastructure::changes::<Budgets>(std::slice::from_ref(&budget), Vec::new());
        assert_matches!(made.expect("a plan").as_slice(), [Change::Create(_)]);
        let raised = configured("amount = \"30.50 AUD\"\nalerts = [50]");
        let changed = infrastructure::changes::<Budgets>(&[raised], vec![owned(&budget)]);
        assert_matches!(changed.expect("a plan").as_slice(), [Change::Update(_)]);
        let deleted = infrastructure::changes::<Budgets>(&[], vec![owned(&budget)]);
        assert_matches!(deleted.expect("a plan").as_slice(), [Change::Delete(_)]);
    }

    #[test]
    fn a_held_budget_is_read_in_the_form_of_its_file() {
        let budget = configured("amount = \"12.50 AUD\"\nalerts = [50, 90, 100]");
        let read: wire::Budget = serde_json::from_value(json!({
            "name": "billingAccounts/012345-6789AB-CDEF01/budgets/1",
            "budgetFilter": { "projects": ["projects/123456789"], "calendarPeriod": "MONTH" },
            "amount": { "specifiedAmount": {
                "currencyCode": "AUD", "units": "12", "nanos": 500_000_000,
            } },
            "thresholdRules": [
                { "thresholdPercent": 1.0 }, { "thresholdPercent": 0.9 }, { "thresholdPercent": 0.5 },
            ],
        }))
        .expect("a budget");
        let listed = vec![Held::owned(held(read, "acme"))];
        let changes = infrastructure::changes::<Budgets>(&[budget], listed);
        assert_eq!(changes.expect("a plan"), Vec::new());
    }

    #[test]
    fn an_amount_is_a_decimal_number_and_a_currency_code() {
        let amount: Amount = "12.50 AUD".parse().expect("an amount");
        assert_eq!(amount.to_string(), "12.5 AUD");
        for refused in ["20", "20 aud", "20 AUD ", "-1 AUD", "0.0000000001 AUD"] {
            assert_matches!(refused.parse::<Amount>(), Err(Error::Reject(_)));
        }
    }
}
