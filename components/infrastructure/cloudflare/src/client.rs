//! Cloudflare's API, version 4.

use infrastructure::http::{self, Answer, Means, Reason, Write, url};
use locket::schema::{Error, Result};
use maker::Permit;
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// The API.
const API: &str = "https://api.cloudflare.com/client/v4/";

/// The most zones that one page of a list may have, asked of every list.
const PER_PAGE: &str = "50";

/// The code of the error for a record that exists as it is to be created.
const IDENTICAL: i64 = 81058;

/// A response: its result, and for a list, how many pages it has.
#[derive(Debug, Deserialize)]
struct Envelope<T> {
    result: T,
    #[serde(default)]
    result_info: Pages,
}

/// How many pages a list has.
#[derive(Debug, Default, Deserialize)]
struct Pages {
    #[serde(default)]
    total_pages: u32,
}

/// An error response.
#[derive(Debug, Deserialize)]
struct Failure {
    errors: Vec<Message>,
}

/// One error.
#[derive(Debug, Deserialize)]
struct Message {
    code: i64,
    message: String,
}

/// A zone.
#[derive(Debug, Deserialize)]
struct Zone {
    id: String,
    name: String,
}

/// Returns the reason in the error response `answer`: `<code>: <message>` of each error.
fn reason(answer: &Answer) -> Option<Reason> {
    let errors = serde_json::from_slice::<Failure>(&answer.body).ok()?.errors;
    let identical = errors.iter().any(|error| error.code == IDENTICAL);
    let messages = errors
        .iter()
        .map(|error| format!("{}: {}", error.code, error.message));
    let message = messages.collect::<Vec<_>>().join("; ");
    let means = if identical {
        Means::Done
    } else {
        Means::Failed
    };
    (!message.is_empty()).then_some(Reason { message, means })
}

/// The API, called with the token that the declaration seals to the component.
#[derive(Debug)]
pub(crate) struct Client(http::Client);

impl Client {
    /// Creates a client with the token the declaration has now.
    pub(crate) async fn open() -> Result<Client> {
        let token = infrastructure::token().await?;
        Ok(Client(http::Client::new(token, reason)))
    }

    /// Returns the object at `path`, or `None` if it does not exist.
    pub(crate) async fn find<T: DeserializeOwned>(&self, path: &[&str]) -> Result<Option<T>> {
        let found: Option<Envelope<T>> = self.0.find(url(API, path, &[]).as_str()).await?;
        Ok(found.map(|found| found.result))
    }

    /// Returns every object of the list at `path` that `query` selects.
    pub(crate) async fn list<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Vec<T>> {
        let mut items = Vec::new();
        for page in 1u32.. {
            let number = page.to_string();
            let paged = [("per_page", PER_PAGE), ("page", number.as_str())];
            let url = url(API, path, &[query, &paged].concat());
            let answer: Envelope<Vec<T>> = self.0.read(url.as_str()).await?.json()?;
            items.extend(answer.result);
            if page >= answer.result_info.total_pages {
                break;
            }
        }
        Ok(items)
    }

    /// Returns the id of the zone `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the token has no access to a zone of that name.
    pub(crate) async fn zone(&self, name: &str) -> Result<String> {
        let zones: Vec<Zone> = self.list(&["zones"], &[("name", name)]).await?;
        let zone = zones
            .into_iter()
            .find(|zone| zone.name.eq_ignore_ascii_case(name));
        let zone = zone
            .ok_or_else(|| Error::Reject(format!("the token has no access to a zone `{name}`")))?;
        Ok(zone.id)
    }

    /// Makes `write` in the zone with the id `zone`.
    pub(crate) async fn write(&self, permit: &Permit, zone: &str, write: &Write) -> Result<()> {
        let within = write.path.iter().map(String::as_str);
        let path: Vec<&str> = ["zones", zone].into_iter().chain(within).collect();
        let url = url(API, &path, &[]);
        let body = write.body.as_ref();
        self.0
            .write(permit, write.method.clone(), url.as_str(), body)
            .await?;
        Ok(())
    }
}
