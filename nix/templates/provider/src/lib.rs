//! `paper`: a provider that is made up, which keeps sheets of text on desks. A place is a
//! desk, and a sheet has a field for the locket's mark.

use std::collections::BTreeMap;

use controller::{Change, Controller, Facts, Found, Permit, Resources};
use http::Method;
use locket::controller::Part;
use locket::schema::{Error, Result};
use provider::http::{Answer, Client, Means, Reason, url};
use serde::Deserialize;
use serde_json::{Value, json};

const API: &str = "https://api.paper.example/";

controller::export!(Paper);

struct Paper;

/// The text of each sheet of a desk, by its name as a resource, `sheet <name>`.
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
    Write(String, String),
    Burn(String),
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
            (format!("sheet {name}"), found)
        });
        Ok(found.collect())
    }

    fn plan(desk: &Desk, found: &Resources<String>) -> Vec<Change<String, Step>> {
        let written = desk.iter().filter_map(|(resource, text)| {
            let same = found
                .get(resource)
                .is_some_and(|found| found.state == *text);
            let write = Step::Write(resource.clone(), text.clone());
            (!same).then(|| Change::to(resource, text.clone(), vec![write]))
        });
        let burnt = found
            .keys()
            .filter(|resource| !desk.contains_key(*resource));
        let burnt = burnt.map(|resource| {
            let change = Change::delete(resource, vec![Step::Burn(resource.clone())]);
            change.losing("what is written on it")
        });
        written.chain(burnt).collect()
    }

    async fn make(&self, place: &Place, step: &Step, permit: &Permit) -> Result<()> {
        let Place { client, desk, mark } = place;
        let (method, name, body) = match step {
            Step::Write(name, text) => {
                let sheet = json!({ "text": text, "owner": mark });
                (Method::PUT, name, Some(sheet))
            }
            Step::Burn(name) => (Method::DELETE, name, None),
        };
        let url = url(API, &[desk, name.trim_start_matches("sheet ")], &[]);
        client
            .write(permit, method, url.as_str(), body.as_ref())
            .await?;
        Ok(())
    }
}

fn reason(answer: &Answer) -> Option<Reason> {
    let error: Value = serde_json::from_slice(&answer.body).ok()?;
    let message = error["error"].as_str()?.to_owned();
    let means = Means::Failed;
    Some(Reason { message, means })
}

#[cfg(test)]
mod tests;
