//! `authentication`: proves a person holds an address, and issues their token.
//!
//! It believes the newest declaration on `locket:declaration@1` where the locket's key signed it
//! ([`believed`]), and holds none otherwise.
//!
//! A person states their address at `/`. Where some component's access lists the address, in
//! the declaration it believes, `authentication` publishes on
//! `locket:mail@1` a message whose link ([`link::url`]) carries a link's token of the address
//! ([`link::token`]), signed with its key and valid for [`link::LIFETIME`]. It answers the same
//! page whatever the address, and records nothing then.
//!
//! The link's page posts its token back to [`link::PATH`], on whichever host of
//! `authentication` the request reaches: the token opens under any key the declaration states
//! for the issuer ([`link::opened`]). There the link's use is published on
//! [`link::LINKS`] ([`link::Used`]), conditional on the link having none, so a link gives a token
//! once. The person is given a token of their address valid for [`session::LIFETIME`], as the
//! cookie [`locket::SESSION`] for every name of the setting [`DOMAIN`], and is sent on to the page
//! they came from where it is such a name ([`session::target`]).
//!
//! Its settings are [`KEY`](locket::setting::KEY), the seed whose endpoint key signs every token
//! and whose public half the declaration lists among its issuer's keys,
//! [`LOCKET_ID`](locket::setting::LOCKET_ID), the locket's id, [`DOMAIN`], and [`FROM`], the
//! address links are mailed from.

pub mod link;
pub mod page;
pub mod session;

use bindings::exports::wasi::http::handler::Guest;
use bindings::wasi::config::store;
use bytes::Bytes;
use http::header::{self, HeaderValue};
use http::request::Parts;
use http::{Method, StatusCode};
use http_body_util::{BodyExt as _, Full, Limited};
use identity::{Component, Id, Locket, SecretKey, Seed, Signature};
use locket::declaration::{Declaration, Signed};
use locket::guest::Topic;
use locket::mail::Message;
use locket::{Error, Principal, Result};
use wasip3::clocks::system_clock;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{IncomingRequestBody, http_from_wasi_request, http_into_wasi_response};

use link::Used;

/// The setting that holds the domain whose names the session cookie goes to, and a person may be
/// sent on to: `example.org`.
pub const DOMAIN: &str = "domain";

/// The setting that holds the address links are mailed from.
pub const FROM: &str = "from";

/// The longest form read, in bytes.
const LIMIT: usize = 8 * 1024;

/// What every page forbids: any content but its own markup, and being framed.
const POLICY: &str = "default-src 'none'; frame-ancestors 'none'";

/// A response of a page.
pub type Page = http::Response<Full<Bytes>>;

/// The component's settings.
#[derive(Debug)]
struct Settings {
    /// The endpoint key of the setting `key`, which signs tokens.
    signing: SecretKey,
    /// The locket's id, whose key signs the declaration.
    locket: Id<Locket>,
    domain: String,
    from: String,
}

impl Settings {
    /// Reads the settings.
    fn read() -> Result<Settings> {
        let invalid = |name: &str| Error::Reject(format!("invalid setting `{name}`"));
        let key = setting(locket::setting::KEY)?;
        let seed = Seed::<Component>::from_hex(&key).map_err(|_| invalid(locket::setting::KEY))?;
        let locket = setting(locket::setting::LOCKET_ID)?;
        Ok(Settings {
            signing: seed.endpoint_key(),
            locket: locket
                .parse()
                .map_err(|_| invalid(locket::setting::LOCKET_ID))?,
            domain: setting(DOMAIN)?.to_ascii_lowercase(),
            from: setting(FROM)?,
        })
    }
}

/// The fields of a form.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Form {
    /// The address a person states.
    pub address: Option<String>,
    /// A link's token.
    pub token: Option<String>,
    /// Where the person is sent once signed in.
    pub to: Option<String>,
}

impl Form {
    /// Returns the fields `bytes` state, urlencoded, in a form or a query.
    pub fn parse(bytes: &[u8]) -> Form {
        let mut form = Form::default();
        for (name, value) in url::form_urlencoded::parse(bytes) {
            let field = match &*name {
                "address" => &mut form.address,
                "token" => &mut form.token,
                "to" => &mut form.to,
                _ => continue,
            };
            *field = Some(value.into_owned());
        }
        form
    }
}

/// Returns the declaration `signed` holds, where the key of the locket whose id is `locket`
/// signed it; `None` otherwise.
pub fn believed(signed: &Signed, locket: &Id<Locket>) -> Option<Declaration> {
    let signature = <[u8; 64]>::try_from(signed.signature.as_slice()).ok()?;
    let signature = Signature::from_bytes(&signature);
    locket.verify(&signed.declaration, &signature).ok()?;
    locket::decode(&signed.declaration).ok()
}

/// Returns the person `headers` name in [`locket::PRINCIPAL`], where they name one.
pub fn person(headers: &http::HeaderMap) -> Option<String> {
    let principal = headers
        .get(locket::PRINCIPAL)?
        .to_str()
        .ok()?
        .parse()
        .ok()?;
    match principal {
        Principal::Person(address) => Some(address),
        Principal::Component(_) | Principal::Anonymous => None,
    }
}

/// Returns the page of a request `error` failed: `503` where it may succeed later, and `500`
/// otherwise.
pub fn failed(error: &Error) -> Page {
    match error {
        Error::Retry(_) => {
            let text = "This cannot be done now. Try again in a moment.";
            html(
                StatusCode::SERVICE_UNAVAILABLE,
                page::message("Not done", text),
            )
        }
        Error::Reject(_) => {
            let text = "Something went wrong.";
            html(
                StatusCode::INTERNAL_SERVER_ERROR,
                page::message("Not done", text),
            )
        }
    }
}

/// Returns the response of `status` whose body is the HTML `body`.
pub fn html(status: StatusCode, body: String) -> Page {
    let mut response = http::Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(POLICY),
    );
    response
}

/// The component: it exports `wasi:http/handler`.
struct Authentication;

impl Guest for Authentication {
    async fn handle(request: Request) -> std::result::Result<Response, ErrorCode> {
        let (parts, body) = http_from_wasi_request(request)?.into_parts();
        let page = respond(&parts, body).await.unwrap_or_else(|error| {
            eprintln!("request failed: {error}");
            failed(&error)
        });
        http_into_wasi_response(page)
    }
}

/// Answers the request of `parts` and `body` with a page.
async fn respond(parts: &Parts, body: IncomingRequestBody) -> Result<Page> {
    let settings = Settings::read()?;
    let target = |to: Option<String>| {
        to.and_then(|to| session::target(&to, &settings.domain))
            .map(String::from)
    };
    let query = Form::parse(parts.uri.query().unwrap_or_default().as_bytes());
    match (&parts.method, parts.uri.path()) {
        (&Method::GET, "/") => {
            let to = target(query.to);
            let page = page::address(to.as_deref(), person(&parts.headers).as_deref());
            Ok(html(StatusCode::OK, page))
        }
        (&Method::GET, link::PATH) => {
            let to = target(query.to);
            let token = query.token.unwrap_or_default();
            let declaration = declaration(&settings).await?;
            let opened = declaration.and_then(|stated| link::opened(&token, &stated, now()));
            Ok(match opened {
                Some(claims) => html(
                    StatusCode::OK,
                    page::link(&claims.subject, &token, to.as_deref()),
                ),
                None => html(StatusCode::FORBIDDEN, page::refused()),
            })
        }
        (&Method::POST, path @ ("/" | link::PATH)) => {
            let authority = authority(parts);
            let origin = parts
                .headers
                .get(header::ORIGIN)
                .and_then(|value| value.to_str().ok());
            if !session::same_origin(origin, authority) {
                let text = "This form was sent from another site.";
                return Ok(html(StatusCode::FORBIDDEN, page::message("Refused", text)));
            }
            let Some(form) = read(body).await.as_deref().map(Form::parse) else {
                let text = "The form could not be read.";
                return Ok(html(
                    StatusCode::BAD_REQUEST,
                    page::message("Refused", text),
                ));
            };
            let to = target(form.to);
            if path == link::PATH {
                let token = form.token.unwrap_or_default();
                return sign_in(&settings, &token, to.as_deref()).await;
            }
            let Some(address) = form.address.as_deref().and_then(session::address) else {
                let text = "That is not an email address.";
                return Ok(html(
                    StatusCode::BAD_REQUEST,
                    page::message("Not an address", text),
                ));
            };
            let declaration = declaration(&settings).await?;
            if declaration.is_some_and(|declaration| declaration.lists(&address)) {
                mail(&settings, authority, &address, to.as_deref()).await?;
            }
            Ok(html(StatusCode::OK, page::sent(&address)))
        }
        (_, "/" | link::PATH) => {
            let text = "This page does not take that method.";
            Ok(html(
                StatusCode::METHOD_NOT_ALLOWED,
                page::message("Not allowed", text),
            ))
        }
        _ => Ok(html(
            StatusCode::NOT_FOUND,
            page::message("Not found", "There is no page here."),
        )),
    }
}

/// Publishes the message that mails `address` a link at `authority`, which sends the person on to
/// `to` once signed in.
async fn mail(settings: &Settings, authority: &str, address: &str, to: Option<&str>) -> Result<()> {
    let token = link::token(&settings.signing, address, now());
    let url = link::url(authority, &token, to);
    let message = page::mail(&settings.from, address, &url, &settings.domain);
    Topic::<Message>::publish(&message).await
}

/// Signs in the person whose address the link's `token` names, where the link has not been used:
/// records its use, sets the session cookie, and sends the person on to `to`, or says they are
/// signed in.
async fn sign_in(settings: &Settings, token: &str, to: Option<&str>) -> Result<Page> {
    let now = now();
    let declaration = declaration(settings).await?;
    let opened = declaration.and_then(|declaration| link::opened(token, &declaration, now));
    let Some(claims) = opened else {
        return Ok(html(StatusCode::FORBIDDEN, page::refused()));
    };
    let used = Used {
        link: link::id(token),
        address: claims.subject,
    };
    if !spend(&used).await? {
        return Ok(html(StatusCode::FORBIDDEN, page::refused()));
    }
    let token = session::token(&settings.signing, &used.address, now, session::LIFETIME);
    let mut response = match to {
        Some(to) => {
            let mut response = html(StatusCode::SEE_OTHER, String::new());
            let location = HeaderValue::try_from(to).expect("a URL makes a header value");
            response.headers_mut().insert(header::LOCATION, location);
            response
        }
        None => html(StatusCode::OK, page::signed_in(&used.address)),
    };
    let cookie = HeaderValue::try_from(session::cookie(&token, &settings.domain))
        .map_err(|_| Error::Reject(format!("invalid setting `{DOMAIN}`")))?;
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(response)
}

/// Returns the newest declaration on `locket:declaration@1`, where it is [`believed`]; `None`
/// where there is none, or it is not.
///
/// # Errors
///
/// Returns [`Error::Retry`] where the log cannot answer now, and [`Error::Reject`] where the
/// component is not granted to read the topic.
async fn declaration(settings: &Settings) -> Result<Option<Declaration>> {
    let signed = Topic::<Signed>::open().await?.newest().await?;
    Ok(signed.and_then(|signed| believed(&signed, &settings.locket)))
}

/// Publishes `used`, where its link has no use yet; returns whether it did.
async fn spend(used: &Used) -> Result<bool> {
    let links = Topic::<Used>::open().await?;
    let cas = links.cas(&used.link).await?;
    if cas.current().is_some() {
        return Ok(false);
    }
    Ok(links.swap(cas, used).await?.is_ok())
}

/// Returns the authority of the request of `parts`: its URI's, or its `Host`.
fn authority(parts: &Parts) -> &str {
    parts
        .uri
        .authority()
        .map(http::uri::Authority::as_str)
        .or_else(|| parts.headers.get(header::HOST)?.to_str().ok())
        .unwrap_or_default()
}

/// Returns the body `body` holds, or `None` where it cannot be read or is longer than [`LIMIT`].
async fn read(body: IncomingRequestBody) -> Option<Bytes> {
    Some(Limited::new(body, LIMIT).collect().await.ok()?.to_bytes())
}

/// Returns the setting `name`.
fn setting(name: &str) -> Result<String> {
    let value = store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => Error::Retry(message),
    })?;
    value.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

/// Returns the time, in seconds since the Unix epoch.
fn now() -> u64 {
    u64::try_from(system_clock::now().seconds).unwrap_or(0)
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Authentication`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Authentication;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:authentication-component/authentication",
        with: {
            "locket:keyvalue/store@0.1.0": ::locket::guest::keyvalue::store,
            "locket:keyvalue/atomics@0.1.0": ::locket::guest::keyvalue::atomics,
            "locket:messaging/types@0.1.0": ::locket::guest::messaging::types,
            "locket:messaging/producer@0.1.0": ::locket::guest::messaging::producer,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Authentication with_types_in self);
}

#[cfg(test)]
mod tests {
    use http::HeaderMap;

    use super::*;

    #[test]
    fn a_form_states_an_address_a_token_and_where_to_go() {
        let form = Form::parse(b"address=alice%40example.org&token=t&to=https%3A%2F%2Fa&x=y");
        let expected = Form {
            address: Some("alice@example.org".into()),
            token: Some("t".into()),
            to: Some("https://a".into()),
        };
        assert_eq!(form, expected);
        assert_eq!(Form::parse(b""), Form::default());
    }

    #[test]
    fn the_person_is_the_one_the_kernel_names() {
        let mut headers = HeaderMap::new();
        assert_eq!(person(&headers), None);
        headers.insert(
            locket::PRINCIPAL,
            HeaderValue::from_static("person:alice@example.org"),
        );
        assert_eq!(person(&headers).as_deref(), Some("alice@example.org"));
        headers.insert(locket::PRINCIPAL, HeaderValue::from_static("anonymous"));
        assert_eq!(person(&headers), None);
    }

    #[test]
    fn a_declaration_is_believed_where_the_locket_s_key_signed_it_alone() {
        let root = |byte: &str| Seed::<identity::Root>::from_hex(&byte.repeat(32)).expect("a seed");
        let locket: Seed<Locket> = root("07").child(&"test".parse().expect("a name"));
        let other: Seed<Locket> = root("08").child(&"test".parse().expect("a name"));
        let declaration = Declaration {
            locket: "test".into(),
            serial: 3,
            hosts: Default::default(),
            stores: Vec::new(),
            components: Default::default(),
            topics: Default::default(),
            issuer: None,
        };
        let bytes = locket::encode(&declaration);
        let signed = |key: &Seed<Locket>| Signed {
            declaration: bytes.clone(),
            signature: key.sign(&bytes).to_bytes().to_vec(),
        };
        assert_eq!(believed(&signed(&locket), &locket.id()), Some(declaration));
        assert_eq!(believed(&signed(&other), &locket.id()), None);
        let mut cut = signed(&locket);
        cut.signature.pop();
        assert_eq!(believed(&cut, &locket.id()), None);
    }

    #[test]
    fn a_failure_is_a_page_whose_status_says_whether_to_try_again() {
        let retry = failed(&Error::Retry("unreachable".into()));
        assert_eq!(retry.status(), StatusCode::SERVICE_UNAVAILABLE);
        let reject = failed(&Error::Reject("no setting `from`".into()));
        assert_eq!(reject.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
