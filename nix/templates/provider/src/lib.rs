//! `paper`: a provider that is made up, which keeps sheets of text on desks. A place is a
//! desk, and a sheet has a field for the locket's mark.

use std::collections::BTreeMap;

use controller::{Change, Controller, Facts, Found, Permit, Resources};
use http::{Method, StatusCode};
use locket::controller::Part;
use locket::schema::{Error, Result};
use provider::http::{Answer, Client, Means, Reason, url};
use serde::Deserialize;
use serde_json::{Value, json};

const API: &str = "https://api.paper.example/";

controller::export!(Paper);

struct Paper;

/// What the name of a resource begins with that is a sheet, `sheet <name>`.
const SHEET: &str = "sheet ";

/// The text of each sheet of a desk, by its name as a resource.
type Desk = BTreeMap<String, String>;

/// A desk that is open.
struct Place {
    client: Client,
    desk: String,
    mark: String,
}

#[derive(Debug, Deserialize)]
struct Sheet {
    text: String,
    owner: String,
}

#[derive(Debug, Clone)]
enum Step {
    Write { sheet: String, text: String },
    Burn { sheet: String },
}

impl Controller for Paper {
    type Place = Place;
    type Wanted = Desk;
    type State = String;
    type Step = Step;

    async fn wanted(&self, part: &Part, _: &Facts) -> Result<BTreeMap<String, Desk>> {
        provider::wanted(part)
    }

    async fn open(&self, desk: &str) -> Result<Place> {
        Ok(Place {
            client: Client::new(provider::token().await?, reason),
            desk: desk.to_owned(),
            mark: provider::mark()?,
        })
    }

    async fn find(&self, place: &Place, _: &Desk) -> Result<Resources<String>> {
        let Place { client, desk, mark } = place;
        let sheets = client.find(url(API, &[desk], &[]).as_str()).await?;
        let sheets: BTreeMap<String, Sheet> =
            sheets.ok_or_else(|| Error::Reject(format!("there is no desk `{desk}`")))?;
        let found = sheets.into_iter().map(|(name, sheet)| {
            let found = match sheet.owner == *mark {
                true => Found::ours(sheet.text),
                false => Found::theirs(sheet.text),
            };
            (format!("{SHEET}{name}"), found)
        });
        Ok(found.collect())
    }

    fn plan(desk: &Desk, found: &Resources<String>) -> Vec<Change<String, Step>> {
        let sheet = |resource: &String| Some(resource.strip_prefix(SHEET)?.to_owned());
        let written = desk.iter().filter_map(|(resource, text)| {
            let (sheet, text) = (sheet(resource)?, text.clone());
            let found = found.get(resource).map(|found| &found.state);
            let write = Step::Write {
                sheet,
                text: text.clone(),
            };
            (found != Some(&text)).then(|| Change::to(resource, text, vec![write]))
        });
        let burnt = found.keys().filter_map(|resource| {
            let sheet = sheet(resource).filter(|_| !desk.contains_key(resource))?;
            let change = Change::delete(resource, vec![Step::Burn { sheet }]);
            Some(change.losing("what is written on it"))
        });
        written.chain(burnt).collect()
    }

    async fn make(&self, place: &Place, step: &Step, permit: &Permit) -> Result<()> {
        let Place { client, desk, mark } = place;
        let (method, sheet, body) = match step {
            Step::Write { sheet, text } => {
                let body = json!({ "text": text, "owner": mark });
                (Method::PUT, sheet, Some(body))
            }
            Step::Burn { sheet } => (Method::DELETE, sheet, None),
        };
        let url = url(API, &[desk, sheet], &[]);
        client
            .write(permit, method, url.as_str(), body.as_ref())
            .await?;
        Ok(())
    }
}

/// Returns what Paper says in an error response. A sheet that is burnt already leaves nothing to do, so the
/// step that burns it is done.
fn reason(answer: &Answer) -> Option<Reason> {
    let error: Value = serde_json::from_slice(&answer.body).ok()?;
    let message = error["error"].as_str()?.to_owned();
    let means = match answer.status {
        StatusCode::GONE => Means::Done,
        _ => Means::Failed,
    };
    Some(Reason { message, means })
}

#[cfg(test)]
mod tests;
