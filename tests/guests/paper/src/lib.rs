//! `paper`: a provider of a vendor that is made up, which keeps sheets of text on desks. A place is a
//! desk, and a sheet has a field for the locket's mark.

use std::collections::{BTreeMap, BTreeSet};

use controller::{Change, Controller, Found, Permit, Things};
use http::Method;
use locket::Declared;
use locket::schema::{Error, Name, Result};
use provider::http::{Answer, Client, Means, Reason, url};
use serde::Deserialize;
use serde_json::{Value, json};

const API: &str = "https://api.paper.example/";

controller::export!(Paper);

struct Paper;

/// What `accounts.paper.<desk>` configures.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Desk {
    /// The text of each sheet, by its name.
    sheets: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct Sheet {
    text: String,
    owner: String,
}

#[derive(Debug, Clone)]
enum Step {
    Write { name: String, text: String },
    Burn { name: String },
}

impl Controller for Paper {
    const NAME: Name = Name::from_static("paper");

    type Wanted = Desk;
    type State = String;
    type Step = Step;

    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Desk>> {
        let desks = declared.declaration.accounts.get(&Paper::NAME);
        let desks = desks.into_iter().flatten().map(|(desk, settings)| {
            let settings = provider::settings(&format!("desk `{desk}`"), settings)?;
            Ok((desk.clone(), settings))
        });
        desks.collect()
    }

    async fn find(&self, desk: &str, _: &Desk, _: &BTreeSet<String>) -> Result<Things<String>> {
        let (client, url) = (client().await?, url(API, &[desk], &[]));
        let sheets: Option<BTreeMap<String, Sheet>> = client.find(url.as_str()).await?;
        let sheets = sheets.ok_or_else(|| Error::Reject(format!("there is no desk `{desk}`")))?;
        let mark = provider::mark()?;
        let found = sheets.into_iter().map(|(name, sheet)| {
            let found = match sheet.owner == mark {
                true => Found::ours(sheet.text),
                false => Found::theirs(sheet.text),
            };
            (format!("sheet {name}"), found)
        });
        Ok(found.collect())
    }

    fn plan(desk: &Desk, found: &Things<String>) -> Vec<Change<Step>> {
        let written = desk.sheets.iter().filter_map(|(name, text)| {
            let thing = format!("sheet {name}");
            let same = found.get(&thing).is_some_and(|found| found.state == *text);
            let (name, text) = (name.clone(), text.clone());
            (!same).then(|| Change::to(thing, &text.clone(), vec![Step::Write { name, text }]))
        });
        let burnt = found.keys().filter_map(|thing| {
            let name = thing.strip_prefix("sheet ")?.to_owned();
            let burn = (!desk.sheets.contains_key(&name)).then_some(Step::Burn { name })?;
            Some(Change::delete(thing, vec![burn]).losing("what is written on it"))
        });
        written.chain(burnt).collect()
    }

    fn remains(_: &str) -> Option<&'static str> {
        Some("gathers dust")
    }

    async fn make(&self, desk: &str, step: &Step, permit: &Permit) -> Result<()> {
        let at = |name: &str| url(API, &[desk, name], &[]);
        let client = client().await?;
        match step {
            Step::Write { name, text } => {
                let sheet = json!({ "text": text, "owner": provider::mark()? });
                let url = at(name);
                client
                    .write(permit, Method::PUT, url.as_str(), Some(&sheet))
                    .await?;
            }
            Step::Burn { name } => {
                let url = at(name);
                client
                    .write(permit, Method::DELETE, url.as_str(), None)
                    .await?;
            }
        }
        Ok(())
    }
}

async fn client() -> Result<Client> {
    Ok(Client::new(provider::token().await?, reason))
}

fn reason(answer: &Answer) -> Option<Reason> {
    let error: Value = serde_json::from_slice(&answer.body).ok()?;
    let message = error["error"].as_str()?.to_owned();
    let means = Means::Failed;
    Some(Reason { message, means })
}
