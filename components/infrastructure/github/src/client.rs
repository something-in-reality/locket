//! GitHub's REST API, called with the provider's token.

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue};
use http::{Method, StatusCode, header};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use crate::error::Result;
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

/// Returns the URL of the API's `path` with `query`. Each segment of `path` is one segment of the
/// URL, with any `/`, `?` or `%` in it percent-encoded.
pub(crate) fn url(path: &[&str], query: &[(&str, &str)]) -> Url {
    let mut url = Url::parse(API).expect("GitHub's API is a URL");
    (url.path_segments_mut())
        .expect("GitHub's API is a URL with a path")
        .pop_if_empty()
        .extend(path);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    url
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

    /// Sends `method` to `url` with `body` as JSON, and returns the decoded response, or `null`
    /// if the response has no body.
    ///
    /// # Errors
    ///
    /// The failure that an error response represents.
    pub(crate) async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        url: &Url,
        body: Option<&Value>,
    ) -> Result<T> {
        let body = body.map_or_else(Bytes::new, infrastructure::http::json);
        Ok(self.api.call(method, url.as_str(), body).await?)
    }

    /// Returns the object at `url`, or `None` if it does not exist on GitHub.
    pub(crate) async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>> {
        Ok(self.api.find(url.as_str()).await?)
    }

    /// Deletes the object at `url`. Succeeds if it does not exist.
    pub(crate) async fn remove(&self, url: &Url) -> Result<()> {
        Ok(self.api.remove(url.as_str()).await?)
    }

    /// Returns every object of the list at `url`, page by page, following each page's `Link`
    /// header.
    pub(crate) async fn list<T: DeserializeOwned>(&self, url: &Url) -> Result<Vec<T>> {
        let mut url = url.clone();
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

    /// Changes the visibility of the repository at `url` to `visibility`. If the repository
    /// already has that visibility, the change counts as applied.
    pub(crate) async fn visibility(&self, url: &Url, visibility: &Value) -> Result<()> {
        let body = infrastructure::http::json(&serde_json::json!({ "visibility": visibility }));
        let answer = self.api.send(Method::PATCH, url.as_str(), body).await?;
        if answer.status == StatusCode::UNPROCESSABLE_ENTITY && wire::unchanged(&answer.body) {
            return Ok(());
        }
        answer.success(wire::reason)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::url;

    #[test]
    fn a_name_is_one_segment_of_the_path() {
        let url = url(&["repos", "example", "../site?x"], &[("role", "admin")]);
        assert_eq!(
            url.as_str(),
            "https://api.github.com/repos/example/..%2Fsite%3Fx?role=admin"
        );
    }
}
