//! Cloudflare: the account's one tunnel and its configuration, then each declared zone and its DNS
//! records, which include a proxied CNAME to the tunnel for each hostname it routes.
//!
//! Declared objects are the generated client's request models, and observed objects its response
//! models.

#[allow(
    clippy::all,
    dead_code,
    missing_docs,
    missing_debug_implementations,
    rust_2018_idioms,
    unreachable_pub,
    unused_imports,
    unused_qualifications
)]
mod client;
mod declaration;
mod tunnel;
mod zone;

use std::future::Future;
use std::sync::Arc;

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pass::Pass;
use crate::{Credentials, Error, Result, Tunnel};
use client::Client;
pub(crate) use declaration::Declaration;

const PROVIDER: &str = "cloudflare";

/// The base URL of Cloudflare's API.
pub(crate) const ENDPOINT: &str = "https://api.cloudflare.com/client/v4";

/// Brings the Cloudflare API at `endpoint` to `declaration` and `tunnel`: the tunnel and its
/// configuration, then each zone and its records. Returns the tunnel's credentials when the
/// account holds it. Each hostname resolves to its zone before any request.
pub(crate) async fn reconcile(
    pass: &mut Pass,
    endpoint: &str,
    token: &SecretString,
    declaration: &Declaration,
    tunnel: &Tunnel,
) -> Result<Option<Credentials>> {
    let hostnames = declaration.hostnames_by_zone(&tunnel.hostnames)?;
    let client = connect(endpoint, token)?;
    let account = InAccount {
        client: &client,
        id: &declaration.account.id,
    };

    let id = tunnel::reconcile(pass, &account, tunnel).await?;
    zone::reconcile(pass, &account, declaration, &hostnames, id).await?;
    Ok(id.map(|tunnel_id| Credentials {
        account_tag: declaration.account.id.clone(),
        tunnel_id,
        tunnel_secret: tunnel.secret.clone(),
    }))
}

/// Returns the client for the API at `endpoint`, authorised with `token`, over rustls with ring
/// and Mozilla's roots.
fn connect(endpoint: &str, token: &SecretString) -> Result<Client> {
    let mut authorization = HeaderValue::try_from(format!("Bearer {}", token.expose_secret()))
        .map_err(refused("read the API token"))?;
    authorization.set_sensitive(true);
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(refused("configure TLS"))?
    .with_root_certificates(rustls::RootCertStore::from_iter(
        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
    ))
    .with_no_client_auth();
    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .default_headers(HeaderMap::from_iter([(AUTHORIZATION, authorization)]))
        .build()
        .map_err(refused("build the HTTP client"))?;
    Ok(Client::new_with_client(endpoint, http))
}

/// Returns the refusal of `operation` by the API or its client.
fn refused<E>(operation: impl Into<String>) -> impl FnOnce(E) -> Error
where
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let operation = operation.into();
    move |source| Error::Api {
        provider: PROVIDER,
        operation,
        source: source.into(),
    }
}

/// Returns the string field `field` of a serialised object.
fn text(object: &Value, field: &str) -> Option<String> {
    object.get(field)?.as_str().map(str::to_owned)
}

/// A model of an API object under its key. An observed object also holds its id. It serialises as
/// its model.
#[derive(Serialize)]
struct Named<K, M> {
    #[serde(skip)]
    key: K,
    #[serde(skip)]
    id: String,
    #[serde(flatten)]
    model: M,
}

impl<K, M> Named<K, M> {
    /// Returns the model under `key`, which has no id.
    fn new(key: K, model: M) -> Self {
        Self {
            key,
            id: String::new(),
            model,
        }
    }
}

impl<K, M: Serialize> Named<K, M> {
    /// Returns the model under the key `key` reads from its serialisation, with the `id` it holds.
    /// A model without a key is refused.
    fn read(model: M, key: impl FnOnce(&Value) -> Option<K>) -> Result<Self> {
        let object = serde_json::to_value(&model)?;
        Ok(Self {
            key: key(&object)
                .ok_or_else(|| refused("read an object")("the object holds no identity"))?,
            id: text(&object, "id").unwrap_or_default(),
            model,
        })
    }
}

/// Returns the key of an object named by its `name`.
fn name(object: &Value) -> Option<String> {
    text(object, "name")
}

/// Where a page sits in its list, from the list's `result_info`.
#[derive(Debug, Default, Deserialize)]
struct Position {
    per_page: Option<f64>,
    total_count: Option<f64>,
    total_pages: Option<f64>,
}

impl Position {
    /// Returns the position `info` describes; a list without `result_info` is one page.
    fn of(info: Option<&impl Serialize>) -> Result<Self> {
        info.map_or_else(
            || Ok(Self::default()),
            |info| Ok(serde_json::from_value(serde_json::to_value(info)?)?),
        )
    }

    /// Returns whether `page`, numbered from 1, is the last of the list.
    fn is_last(&self, page: u32) -> bool {
        let page = f64::from(page);
        match (self.total_pages, self.total_count, self.per_page) {
            (Some(pages), ..) => page >= pages,
            (None, Some(total), Some(size)) => page * size >= total,
            _ => true,
        }
    }
}

/// Returns every item of a paginated list. `fetch` returns the items of a page, numbered from 1,
/// with the page's position.
async fn paginate<T, F, Fut>(fetch: F) -> Result<Vec<T>>
where
    F: Fn(u32) -> Fut,
    Fut: Future<Output = Result<(Vec<T>, Position)>>,
{
    let mut items = Vec::new();
    for page in 1.. {
        let (mut found, position) = fetch(page).await?;
        let empty = found.is_empty();
        items.append(&mut found);
        if empty || position.is_last(page) {
            break;
        }
    }
    Ok(items)
}

/// The objects of an account.
struct InAccount<'a> {
    /// The authorised client.
    client: &'a Client,
    /// The account's id.
    id: &'a str,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Named, Position, name};

    fn position(info: serde_json::Value) -> Position {
        serde_json::from_value(info).unwrap()
    }

    #[test]
    fn a_list_ends_at_its_total_pages_or_its_total_count() {
        assert!(!position(json!({"total_pages": 2})).is_last(1));
        assert!(position(json!({"total_pages": 2})).is_last(2));
        let counted = position(json!({"per_page": 100, "total_count": 250}));
        assert!(!counted.is_last(2));
        assert!(counted.is_last(3));
    }

    #[test]
    fn a_list_without_result_info_is_one_page() {
        assert!(Position::of(None::<&()>).unwrap().is_last(1));
    }

    #[test]
    fn a_model_is_keyed_by_its_serialisation_and_serialises_as_itself() {
        let named = Named::read(json!({"id": "1", "name": "esther", "x": 2}), name).unwrap();
        assert_eq!((named.key.as_str(), named.id.as_str()), ("esther", "1"));
        assert_eq!(
            serde_json::to_value(&named).unwrap(),
            json!({"id": "1", "name": "esther", "x": 2})
        );
    }

    #[test]
    fn a_model_without_its_key_is_refused() {
        assert!(Named::read(json!({"id": "1"}), name).is_err());
    }
}
