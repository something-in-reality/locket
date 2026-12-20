//! GitHub's REST API, called with the provider's token.

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue};
use http::{Method, StatusCode, header};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::wire;

/// GitHub's REST API.
const API: &str = "https://api.github.com/";

/// The header that names the version of GitHub's REST API.
const VERSION_HEADER: HeaderName = HeaderName::from_static("x-github-api-version");

/// The version of GitHub's REST API that every request specifies.
const VERSION: &str = "2022-11-28";

/// The number of objects requested per page of a list.
const PER_PAGE: &str = "100";

/// A client for GitHub's API, authenticated with a token.
#[derive(Debug)]
pub(crate) struct Client {
    api: infrastructure::http::Client,
}

/// Returns the URL of the next page named by the `Link` header `link`, or `None` if it names
/// none.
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
    /// Creates a client that authenticates with the token `token`.
    pub(crate) fn new(token: String) -> Client {
        let accept = HeaderValue::from_static("application/vnd.github+json");
        let api = infrastructure::http::Client::new(token, wire::reason)
            .header(header::ACCEPT, accept)
            .header(VERSION_HEADER, HeaderValue::from_static(VERSION));
        Client { api }
    }

    /// Returns the URL of `route` of the API.
    fn url(route: &str) -> String {
        format!("{API}{route}")
    }

    /// Sends `method` to `route` with `body` as JSON, and returns the decoded response, or `null`
    /// if the response has no body.
    ///
    /// # Errors
    ///
    /// The failure that an error response represents.
    pub(crate) async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        route: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let body = body.map_or_else(Bytes::new, infrastructure::http::json);
        Ok(self.api.call(method, &Client::url(route), body).await?)
    }

    /// Returns the object at `route`, or `None` if it does not exist on GitHub.
    pub(crate) async fn find<T: DeserializeOwned>(&self, route: &str) -> Result<Option<T>> {
        Ok(self.api.find(&Client::url(route)).await?)
    }

    /// Deletes the object at `route`. Succeeds if it does not exist.
    pub(crate) async fn remove(&self, route: &str) -> Result<()> {
        Ok(self.api.remove(&Client::url(route)).await?)
    }

    /// Returns every object of the list at `route`, page by page, following each page's `Link`
    /// header.
    pub(crate) async fn list<T: DeserializeOwned>(&self, route: &str) -> Result<Vec<T>> {
        let mut url = url::Url::parse(&Client::url(route)).map_err(|source| Error::Route {
            route: route.to_owned(),
            source,
        })?;
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        let mut page = Some(url.to_string());
        let mut items = Vec::new();
        while let Some(url) = page {
            let answer = self.api.send(Method::GET, &url, Bytes::new()).await?;
            let answer = answer.success(wire::reason)?;
            items.extend(answer.json::<Vec<T>>()?);
            let link = answer.headers.get(header::LINK);
            page = link.and_then(|link| next(link.to_str().ok()?));
        }
        Ok(items)
    }

    /// Changes the visibility of the repository at `route` to `visibility`. If the repository
    /// already has that visibility, the change counts as applied.
    pub(crate) async fn visibility(&self, route: &str, visibility: &Value) -> Result<()> {
        let body = infrastructure::http::json(&serde_json::json!({ "visibility": visibility }));
        let answer = self
            .api
            .send(Method::PATCH, &Client::url(route), body)
            .await?;
        if answer.status == StatusCode::UNPROCESSABLE_ENTITY && wire::unchanged(&answer.body) {
            return Ok(());
        }
        answer.success(wire::reason)?;
        Ok(())
    }
}
