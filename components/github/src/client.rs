//! GitHub's REST API, called with the provider's token.

use std::fmt;

use bytes::Bytes;
use http::{Method, StatusCode, header};
use locket::http::Answer;
use locket::schema::{Error, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::wire;

/// GitHub's REST API.
const API: &str = "https://api.github.com/";

/// The version of GitHub's REST API every request names.
const VERSION: &str = "2022-11-28";

/// The most objects one page of a list holds.
const PER_PAGE: &str = "100";

/// GitHub's API, reached with a token.
pub(crate) struct Client {
    token: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

/// Returns the URL of the page after the one whose `Link` header is `link`, where it names one.
fn next(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, relation) = part.split_once(';')?;
        (relation.trim() == "rel=\"next\"").then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

impl Client {
    /// Returns the client of the token `token`.
    pub(crate) fn new(token: String) -> Client {
        Client { token }
    }

    /// Sends `method` to `url` with `body` as JSON, and returns the answer, whatever its status.
    async fn send(&self, method: Method, url: &str, body: Option<&Value>) -> Result<Answer> {
        let body = body.map_or_else(Bytes::new, locket::http::json);
        let mut request = locket::http::request(method, url, &self.token, body)?;
        let headers = request.headers_mut();
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            "x-github-api-version",
            header::HeaderValue::from_static(VERSION),
        );
        locket::http::send(request).await
    }

    /// Returns the URL of `route` of the API.
    fn url(route: &str) -> String {
        format!("{API}{route}")
    }

    /// Sends `method` to `route` with `body` as JSON, and returns the answer: `null` where it
    /// holds no body.
    ///
    /// # Errors
    ///
    /// The failure an answer of an error stands for.
    pub(crate) async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        route: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let answer = self.send(method, &Client::url(route), body).await?;
        let answer = answer.success(wire::reason)?;
        if answer.body.is_empty() {
            return serde_json::from_value(Value::Null)
                .map_err(|_| Error::Reject(format!("{} answered no body", answer.host)));
        }
        answer.json()
    }

    /// Returns the object at `route`, or `None` where GitHub holds none.
    pub(crate) async fn find<T: DeserializeOwned>(&self, route: &str) -> Result<Option<T>> {
        let answer = self.send(Method::GET, &Client::url(route), None).await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        answer.success(wire::reason)?.json().map(Some)
    }

    /// Returns every object of the list at `route`, page by page, following each page's `Link`
    /// header.
    pub(crate) async fn list<T: DeserializeOwned>(&self, route: &str) -> Result<Vec<T>> {
        let mut url = url::Url::parse(&Client::url(route))
            .map_err(|_| Error::Reject(format!("invalid route `{route}`")))?;
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        let mut page = Some(url.to_string());
        let mut items = Vec::new();
        while let Some(url) = page {
            let answer = self.send(Method::GET, &url, None).await?;
            let answer = answer.success(wire::reason)?;
            items.extend(answer.json::<Vec<T>>()?);
            let link = answer.headers.get(header::LINK);
            page = link.and_then(|link| next(link.to_str().ok()?));
        }
        Ok(items)
    }

    /// Changes the visibility of the repository at `route` to `visibility`; one it holds
    /// already is changed.
    pub(crate) async fn visibility(&self, route: &str, visibility: &Value) -> Result<()> {
        let body = serde_json::json!({ "visibility": visibility });
        let answer = self
            .send(Method::PATCH, &Client::url(route), Some(&body))
            .await?;
        if answer.status == StatusCode::UNPROCESSABLE_ENTITY && wire::unchanged(&answer.body) {
            return Ok(());
        }
        answer.success(wire::reason).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_page_is_the_link_of_rel_next() {
        let link = "<https://api.github.com/orgs/a/repos?page=2>; rel=\"next\", \
                    <https://api.github.com/orgs/a/repos?page=5>; rel=\"last\"";
        assert_eq!(
            next(link).as_deref(),
            Some("https://api.github.com/orgs/a/repos?page=2")
        );
        assert_eq!(
            next("<https://api.github.com/x?page=1>; rel=\"prev\""),
            None
        );
    }
}
