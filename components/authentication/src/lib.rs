//! `authentication`: proves a person holds an address and issues their token.
//!
//! A person enters an address at `/`; `/code` mails them a one-time code derived from the key,
//! the address and the time window ([`code`]); `/session` takes the code, signs a token of the
//! address (PASETO v4.public, by [`identity::paseto`]) and sets it as the session cookie
//! [`locket::SESSION`] for every name of the setting [`DOMAIN`], then sends the person back to the
//! URL they came from, where it is a name of that domain ([`session::target`]). Nothing is stored.
//!
//! Its settings are [`KEY`](locket::setting::KEY), the seed whose id the declaration lists among
//! its issuers and whose endpoint key signs the tokens, [`DOMAIN`] and [`FROM`].

mod code;
mod page;
mod session;

use anyhow::{Context as _, anyhow};
use bytes::Bytes;
use hex::FromHex as _;
use http::header::{self, HeaderValue};
use http::{Method, StatusCode};
use http_body_util::{BodyExt as _, Full, Limited};
use identity::paseto::{self, Claims};
use identity::{Component, Seed};
use locket::mail::Message;
use locket::{Client as _, Principal};
use wasip3::clocks::system_clock;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{IncomingRequestBody, http_from_wasi_request, http_into_wasi_response};

locket::component! {
    "wasi:http/handler" => handle,
}

/// The setting that holds the domain whose names the session cookie goes to, and a person may be
/// sent back to: `example.org`.
pub const DOMAIN: &str = "domain";

/// The setting that holds the address codes are mailed from.
pub const FROM: &str = "from";

/// The longest form read, in bytes.
const LIMIT: usize = 8 * 1024;

/// What every page forbids: any content but its own markup, and being framed.
const POLICY: &str = "default-src 'none'; frame-ancestors 'none'";

/// A response of a page.
type Page = http::Response<Full<Bytes>>;

/// Answers `request`.
async fn handle(request: Request) -> Result<Response, ErrorCode> {
    let request = http_from_wasi_request(request)?;
    let response = respond(request).await.unwrap_or_else(|error| {
        eprintln!("request failed: {error:#}");
        let text = "Something went wrong. Try again in a moment.";
        html(
            StatusCode::INTERNAL_SERVER_ERROR,
            page::message("Not signed in", text),
        )
    });
    http_into_wasi_response(response)
}

/// The component's settings.
#[derive(Debug)]
struct Settings {
    /// The key's bytes, which codes derive from.
    key: [u8; 32],
    /// The key's endpoint key, which signs tokens: its public half is the issuer the declaration
    /// lists.
    signing: identity::SecretKey,
    domain: String,
    from: String,
}

impl Settings {
    /// Reads the settings.
    fn read() -> anyhow::Result<Settings> {
        let key = setting(locket::setting::KEY)?;
        let seed = Seed::<Component>::from_hex(&key).context("invalid setting `key`")?;
        Ok(Settings {
            key: <[u8; 32]>::from_hex(key.trim_ascii()).context("invalid setting `key`")?,
            signing: seed.endpoint_key(),
            domain: setting(DOMAIN)?.to_ascii_lowercase(),
            from: setting(FROM)?,
        })
    }
}

/// The fields of a form.
#[derive(Debug, Default)]
struct Form {
    address: Option<String>,
    code: Option<String>,
    to: Option<String>,
}

/// Answers `request` with a page, or the redirect that follows signing in.
async fn respond(request: http::Request<IncomingRequestBody>) -> anyhow::Result<Page> {
    let settings = Settings::read()?;
    let (parts, body) = request.into_parts();
    let target = |to: Option<String>| to.and_then(|to| session::target(&to, &settings.domain));
    match (&parts.method, parts.uri.path()) {
        (&Method::GET, "/") => {
            let person = parts.headers.get(locket::PRINCIPAL).and_then(|value| {
                match value.to_str().ok()?.parse().ok()? {
                    Principal::Person(address) => Some(address),
                    _ => None,
                }
            });
            let to = target(parameter(parts.uri.query().unwrap_or(""), "to"));
            let page = page::address(to.as_ref().map(url::Url::as_str), person.as_deref());
            Ok(html(StatusCode::OK, page))
        }
        (&Method::POST, path @ ("/code" | "/session")) => {
            let authority = parts
                .uri
                .authority()
                .map_or("", http::uri::Authority::as_str);
            let origin = parts
                .headers
                .get(header::ORIGIN)
                .and_then(|value| value.to_str().ok());
            if !session::same_origin(origin, authority) {
                let text = "This form was sent from another site.";
                return Ok(html(StatusCode::FORBIDDEN, page::message("Refused", text)));
            }
            let Some(form) = form(body).await else {
                let text = "The form could not be read.";
                return Ok(html(
                    StatusCode::BAD_REQUEST,
                    page::message("Refused", text),
                ));
            };
            let to = target(form.to);
            let to = to.as_ref().map(url::Url::as_str);
            let Some(address) = form.address.as_deref().and_then(session::address) else {
                let text = "That is not an email address.";
                return Ok(html(
                    StatusCode::BAD_REQUEST,
                    page::message("Not an address", text),
                ));
            };
            match path {
                "/code" => mail(&settings, &address, to).await,
                _ => Ok(sign_in(
                    &settings,
                    &address,
                    form.code.as_deref().unwrap_or(""),
                    to,
                )),
            }
        }
        (_, "/" | "/code" | "/session") => {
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

/// Mails `address` its code, and answers with the page that asks for it.
async fn mail(settings: &Settings, address: &str, to: Option<&str>) -> anyhow::Result<Page> {
    let code = code::code(&settings.key, address, now());
    let (subject, text) = page::mail(&code, &settings.domain);
    let message = Message {
        from: settings.from.clone(),
        to: vec![address.to_owned()],
        subject,
        text,
        html: None,
    };
    WORLD.send(&message).await.context("code not mailed")?;
    Ok(html(StatusCode::OK, page::code(address, to, false)))
}

/// Signs `address` in where `code` is its code: sets the session cookie, and sends the person to
/// `to`, or says they are signed in. Asks for the code again where it is not.
fn sign_in(settings: &Settings, address: &str, code: &str, to: Option<&str>) -> Page {
    let now = now();
    if !code::accepts(&settings.key, address, code, now) {
        return html(StatusCode::FORBIDDEN, page::code(address, to, true));
    }
    let claims = Claims {
        subject: address.to_owned(),
        issued: now,
        expires: now + session::LIFETIME.as_secs(),
    };
    let token = paseto::sign(&settings.signing, &claims);
    let mut response = match to {
        Some(to) => {
            let mut response = html(StatusCode::SEE_OTHER, String::new());
            let location = HeaderValue::try_from(to).expect("a URL makes a header value");
            response.headers_mut().insert(header::LOCATION, location);
            response
        }
        None => html(StatusCode::OK, page::signed_in(address)),
    };
    let cookie = HeaderValue::try_from(session::cookie(&token, &settings.domain))
        .expect("a token and a DNS name make a header value");
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}

/// Returns the fields of the form `body` holds, or `None` where it cannot be read or is longer
/// than [`LIMIT`].
async fn form(body: IncomingRequestBody) -> Option<Form> {
    let bytes = Limited::new(body, LIMIT).collect().await.ok()?.to_bytes();
    let mut form = Form::default();
    for (name, value) in url::form_urlencoded::parse(&bytes) {
        let field = match &*name {
            "address" => &mut form.address,
            "code" => &mut form.code,
            "to" => &mut form.to,
            _ => continue,
        };
        *field = Some(value.into_owned());
    }
    Some(form)
}

/// Returns the parameter `name` of `query`.
fn parameter(query: &str, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(parameter, _)| parameter == name)
        .map(|(_, value)| value.into_owned())
}

/// Returns the response of `status` whose body is the HTML `body`.
fn html(status: StatusCode, body: String) -> Page {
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

/// Returns the setting `name`.
fn setting(name: &str) -> anyhow::Result<String> {
    locket::config::get(name)?.ok_or_else(|| anyhow!("missing setting `{name}`"))
}

/// Returns the time, in seconds since the Unix epoch.
fn now() -> u64 {
    u64::try_from(system_clock::now().seconds).unwrap_or(0)
}
