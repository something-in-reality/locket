//! GitHub's REST API.

use controller::Permit;
use http::header::{HeaderName, HeaderValue};
use http::{StatusCode, header};
use locket::schema::Result;
use provider::http::{self as api, Answer, Means, Reason, Write, url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const API: &str = "https://api.github.com/";

const VERSION: (HeaderName, HeaderValue) = (
    HeaderName::from_static("x-github-api-version"),
    HeaderValue::from_static("2022-11-28"),
);

/// The most objects that a page of a list may have.
const PER_PAGE: &str = "100";

/// The header that counts the requests left until the rate limit resets.
const REMAINING: &str = "x-ratelimit-remaining";

#[derive(Debug, Deserialize)]
struct Failure {
    message: String,
    #[serde(default)]
    errors: Vec<Value>,
}

/// Returns the reason in the error response `answer`. A 403 or 429 is a rate limit if it says when to send
/// the request again, or that none is left. A 422 says of a visibility that it was set before.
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

#[derive(Debug)]
pub(crate) struct Client(api::Client);

impl Client {
    pub(crate) async fn open() -> Result<Client> {
        let token = provider::token().await?;
        let accept = HeaderValue::from_static("application/vnd.github+json");
        let client = api::Client::new(token, reason).header(header::ACCEPT, accept);
        Ok(Client(client.header(VERSION.0, VERSION.1)))
    }

    pub(crate) async fn find<T: DeserializeOwned>(&self, path: &[&str]) -> Result<Option<T>> {
        Ok(self.0.find(url(API, path, &[]).as_str()).await?)
    }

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

    use super::*;

    #[test]
    fn a_rate_limit_is_read_by_its_headers_and_a_visibility_set_before_by_its_message() {
        let means = |status, header: Option<(HeaderName, u64)>, message: &str| {
            let headers = header.map(|(name, value)| (name, HeaderValue::from(value)));
            let answer = Answer {
                host: "api.github.com".to_owned(),
                status,
                headers: headers.into_iter().collect(),
                body: Bytes::from(serde_json::json!({ "message": message }).to_string()),
            };
            reason(&answer).expect("a reason").means
        };
        let limited = |header| means(StatusCode::FORBIDDEN, header, "API rate limit exceeded");
        let remaining = |left| (HeaderName::from_static(REMAINING), left);
        assert_eq!(limited(Some(remaining(0))), Means::Refused);
        assert_eq!(limited(Some((header::RETRY_AFTER, 60))), Means::Refused);
        assert_eq!(limited(Some(remaining(4999))), Means::Failed);
        assert_eq!(limited(None), Means::Failed);
        let set = "Visibility is already private.";
        assert_eq!(
            means(StatusCode::UNPROCESSABLE_ENTITY, None, set),
            Means::Done
        );
    }

    #[test]
    fn a_list_is_followed_by_the_link_to_its_next_page() {
        let (page, last) = (
            "https://api.github.com/x?page=2",
            "https://api.github.com/x?page=9",
        );
        let link = format!(r#"<{page}>; rel="next", <{last}>; rel="last""#);
        assert_eq!(next(&link).as_deref(), Some(page));
        assert_eq!(next(&format!(r#"<{page}>; rel="prev""#)), None);
    }
}
