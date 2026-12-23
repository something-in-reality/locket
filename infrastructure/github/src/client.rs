//! GitHub's REST API.

use http::header::{HeaderName, HeaderValue};
use http::{StatusCode, header};
use infrastructure::http::{self as api, Answer, Means, Reason, Write, url};
use locket::schema::Result;
use maker::Permit;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The API.
const API: &str = "https://api.github.com/";

/// The header that names the version of the API, and the version.
const VERSION: (HeaderName, HeaderValue) = (
    HeaderName::from_static("x-github-api-version"),
    HeaderValue::from_static("2022-11-28"),
);

/// The most objects that one page of a list may have.
const PER_PAGE: &str = "100";

/// The header that counts the requests left until the primary rate limit resets.
const REMAINING: &str = "x-ratelimit-remaining";

/// An error response: its message, and each error it lists.
#[derive(Debug, Deserialize)]
struct Failure {
    message: String,
    #[serde(default)]
    errors: Vec<Value>,
}

/// Returns the reason in the error response `answer`. A 403 or 429 is a rate limit if it says when to
/// send the request again, or that none is left. A 422 says of a visibility that it was set before.
fn reason(answer: &Answer) -> Option<Reason> {
    let failure: Option<Failure> = serde_json::from_slice(&answer.body).ok();
    let message = failure.map(|failure| {
        let errors = failure.errors.iter().map(|error| match error {
            Value::String(text) => text.clone(),
            error => (error["message"].as_str()).map_or_else(|| error.to_string(), str::to_owned),
        });
        [failure.message.clone()]
            .into_iter()
            .chain(errors)
            .collect::<Vec<_>>()
            .join("; ")
    });
    let statuses = [StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS];
    let none_left = answer
        .headers
        .get(REMAINING)
        .is_some_and(|left| left == "0");
    let later = answer.headers.contains_key(header::RETRY_AFTER) || none_left;
    if statuses.contains(&answer.status) && later {
        let message = message.unwrap_or_else(|| "rate limit exceeded".to_owned());
        let means = Means::Refused;
        return Some(Reason { message, means });
    }
    let message = message?;
    let set = message.to_lowercase().contains("visibility is already");
    let means = if set { Means::Done } else { Means::Failed };
    Some(Reason { message, means })
}

/// Returns the URL of the next page that the `Link` header `link` names, if there is one.
fn next(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, relation) = part.split_once(';')?;
        let next = relation.trim() == "rel=\"next\"";
        next.then(|| url.trim().trim_matches(['<', '>']).to_owned())
    })
}

/// The API, called with the token that the declaration seals to the component.
#[derive(Debug)]
pub(crate) struct Client(api::Client);

impl Client {
    /// Creates a client with the token the declaration has now.
    pub(crate) async fn open() -> Result<Client> {
        let token = infrastructure::token().await?;
        let accept = HeaderValue::from_static("application/vnd.github+json");
        let client = api::Client::new(token, reason).header(header::ACCEPT, accept);
        Ok(Client(client.header(VERSION.0, VERSION.1)))
    }

    /// Returns the object at `path`, or `None` if it does not exist.
    pub(crate) async fn find<T: DeserializeOwned>(&self, path: &[&str]) -> Result<Option<T>> {
        Ok(self.0.find(url(API, path, &[]).as_str()).await?)
    }

    /// Returns every object of the list at `path` that `query` selects.
    pub(crate) async fn list<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: (&str, &str),
    ) -> Result<Vec<T>> {
        let first = url(API, path, &[query, ("per_page", PER_PAGE)]);
        let mut page = Some(first.to_string());
        let mut items = Vec::new();
        while let Some(url) = page {
            let answer = self.0.read(&url).await?;
            items.extend(answer.json::<Vec<T>>()?);
            let link = answer.headers.get(header::LINK);
            page = link.and_then(|link| next(link.to_str().ok()?));
        }
        Ok(items)
    }

    /// Makes `write`.
    pub(crate) async fn write(&self, permit: &Permit, write: &Write) -> Result<()> {
        let url = url(API, &write.path, &[]);
        let body = write.body.as_ref();
        self.0
            .write(permit, write.method.clone(), url.as_str(), body)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::HeaderMap;

    use super::*;

    /// Returns what GitHub's response with `status`, `headers` and `message` means.
    fn means(status: StatusCode, headers: &[(&'static str, &str)], message: &str) -> Means {
        let headers = headers.iter().map(|&(name, value)| {
            let value = HeaderValue::from_str(value).expect("a value");
            (HeaderName::from_static(name), value)
        });
        let answer = Answer {
            host: "api.github.com".to_owned(),
            status,
            headers: headers.collect::<HeaderMap>(),
            body: Bytes::from(serde_json::json!({ "message": message }).to_string()),
        };
        reason(&answer).expect("a reason").means
    }

    #[test]
    fn a_rate_limit_is_read_by_its_headers_not_its_message() {
        let limited = "API rate limit exceeded";
        let forbidden = StatusCode::FORBIDDEN;
        assert_eq!(
            means(forbidden, &[(REMAINING, "0")], limited),
            Means::Refused
        );
        assert_eq!(
            means(forbidden, &[("retry-after", "60")], limited),
            Means::Refused
        );
        assert_eq!(
            means(forbidden, &[(REMAINING, "4999")], limited),
            Means::Failed
        );
        assert_eq!(means(forbidden, &[], limited), Means::Failed);
    }

    #[test]
    fn a_visibility_that_was_set_before_is_done() {
        let message = "Visibility is already private.";
        assert_eq!(
            means(StatusCode::UNPROCESSABLE_ENTITY, &[], message),
            Means::Done
        );
    }

    #[test]
    fn a_list_is_followed_by_the_link_to_its_next_page() {
        let link = r#"<https://api.github.com/x?page=2>; rel="next", <https://api.github.com/x?page=9>; rel="last""#;
        assert_eq!(
            next(link).as_deref(),
            Some("https://api.github.com/x?page=2")
        );
        assert_eq!(
            next(r#"<https://api.github.com/x?page=1>; rel="prev""#),
            None
        );
    }
}
