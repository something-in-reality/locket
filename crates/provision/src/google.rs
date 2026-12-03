//! What Google's APIs share: a service account's key as a provider's token
//! ([`service_account`]), and a list's pages ([`list`]) and an error's message ([`message`]),
//! which Compute and Cloud Storage answer alike.

use reqwest::RequestBuilder;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::http::{self, Answer, Api, Call, Failure, Unseen};
use crate::resource::Provider;

/// Returns `key`, `provider`'s token, as a service account's key: the JSON `google-cloud-auth`
/// builds its credentials from. Installs ring as rustls's default provider, which the key's
/// signing takes.
///
/// # Errors
///
/// [`refused`] when `key` is not JSON.
pub(crate) fn service_account(provider: Provider, key: &str) -> Call<Json> {
    http::install_ring();
    serde_json::from_str(key)
        .map_err(|_| refused(provider, "invalid service account key: not JSON"))
}

/// Returns the refusal of `provider`'s token, a service account's key, for `why`.
pub(crate) fn refused(provider: Provider, why: &str) -> Failure {
    Failure::Refused(format!("failed to read the {provider} token: {why}"))
}

/// A page of a list: its items, under the name the list gives them, and the next page's token.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Page<T> {
    /// The items.
    #[serde(
        default = "Vec::new",
        alias = "users",
        alias = "groups",
        alias = "members",
        alias = "sendAs",
        alias = "accounts",
        alias = "workloadIdentityPools",
        alias = "workloadIdentityPoolProviders"
    )]
    pub(crate) items: Vec<T>,
    /// The next page's token; none on the last.
    #[serde(default)]
    pub(crate) next_page_token: Option<String>,
}

impl<T: Answer> Answer for Page<T> {
    const IGNORED: &'static [&'static str] = &["kind", "etag"];

    fn ignore(value: &mut Json) {
        http::without(value, Self::IGNORED);
        for items in [
            "items",
            "users",
            "groups",
            "members",
            "sendAs",
            "accounts",
            "workloadIdentityPools",
            "workloadIdentityPoolProviders",
        ] {
            if let Some(items) = value.get_mut(items) {
                <Vec<T>>::ignore(items);
            }
        }
    }
}

/// Returns every item of the list `request` reads, of `A`'s API, page by page: `request`, then
/// `request` with each page's token as `pageToken`, until a page names none; with the paths of
/// the pages' members locket does not read.
pub(crate) async fn list<A: Api, T: Answer>(request: RequestBuilder) -> Call<(Vec<T>, Unseen)> {
    let mut items = Vec::new();
    let mut unseen = Unseen::new();
    let mut next: Option<String> = None;
    loop {
        let page = request
            .try_clone()
            .expect("a request without a body clones");
        let page = match &next {
            Some(token) => page.query(&[("pageToken", token)]),
            None => page,
        };
        let (page, unread): (Page<T>, _) = http::call::<A, _>(page).await?;
        unseen.extend(unread);
        items.extend(page.items);
        next = page.next_page_token.filter(|token| !token.is_empty());
        if next.is_none() {
            return Ok((items, unseen));
        }
    }
}

/// Returns the message of a Google error body: an API's `error.message`, or the token
/// endpoint's `error: error_description`.
pub(crate) fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    match &body["error"] {
        Json::Object(error) => error.get("message")?.as_str().map(str::to_owned),
        Json::String(error) => Some(match body["error_description"].as_str() {
            Some(description) => format!("{error}: {description}"),
            None => error.clone(),
        }),
        _ => None,
    }
}
