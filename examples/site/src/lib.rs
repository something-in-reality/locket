//! `site`: the pages of the verification tool.
//!
//! `run` folds `verify:proofs@1` into the instance's table of proofs for as long as the instance
//! runs. `/` lists the proofs in the table. Its form posts to `/prove`, which requests a proof
//! from `verify:prover` and redirects the person back to `/`. A form from another site is
//! rejected. `/transcript/<workload>` serves the transcript of the workload's proof, streamed
//! from `verify:transcripts@1`. A page that reads the table before it has caught up with the
//! topic responds with `503`.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::sync::LazyLock;

use bindings::exports::wasi::cli::run;
use bindings::exports::wasi::http::handler;
use bindings::verify::prover::prover;
use bytes::Bytes;
use http::header::{self, HeaderValue};
use http::request::Parts;
use http::{Method, StatusCode};
use http_body_util::{BodyExt as _, Full, Limited};
use locket::schema::log::Table;
use locket::schema::{Error, Result};
use locket::{Container, Topic};
use parking_lot::Mutex;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use verify::{Proof, TRANSCRIPTS};
use wasip3::http::types::{ErrorCode, Fields, Request, Response};
use wasip3::http_compat::{IncomingRequestBody, http_from_wasi_request, http_into_wasi_response};

/// The path prefix under which a transcript is served, followed by its workload's name.
pub const TRANSCRIPT: &str = "/transcript/";

/// The media type of a transcript, which is a `.bin` object.
pub const OCTETS: &str = "application/octet-stream";

/// The maximum size of a form that is read, in bytes.
pub const LIMIT: usize = 4 * 1024;

/// The content security policy of every page, which forbids all content except the page's own
/// markup, and forbids framing.
const POLICY: &str = "default-src 'none'; frame-ancestors 'none'";

/// The response for a page.
pub type Page = http::Response<Full<Bytes>>;

/// Returns the workload and the number of steps from the fields `workload` and `steps` of the
/// form `bytes`.
///
/// Returns `None` if a field is missing or `steps` is not a number.
pub fn form(bytes: &[u8]) -> Option<(String, u32)> {
    let (mut workload, mut steps) = (None, None);
    for (name, value) in url::form_urlencoded::parse(bytes) {
        match &*name {
            "workload" => workload = Some(value.trim().to_owned()),
            "steps" => steps = value.trim().parse().ok(),
            _ => {}
        }
    }
    Some((workload?, steps?))
}

/// Returns whether a form whose `Origin` is `origin` was sent from the site at `authority`. A
/// request with no `Origin` was not sent by a browser from another site, so it returns `true`.
pub fn same_origin(origin: Option<&str>, authority: &str) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let Ok(origin) = url::Url::parse(origin) else {
        return false;
    };
    let host = origin.host_str().unwrap_or_default();
    let stated = match origin.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    !host.is_empty() && stated.eq_ignore_ascii_case(authority)
}

/// Returns the workload whose transcript `path` names. Such a path is [`TRANSCRIPT`] followed by
/// the percent-encoded workload name.
///
/// Returns `None` for any other path.
pub fn workload(path: &str) -> Option<String> {
    let encoded = path
        .strip_prefix(TRANSCRIPT)
        .filter(|encoded| !encoded.is_empty())?;
    Some(percent_decode_str(encoded).decode_utf8().ok()?.into_owned())
}

/// Returns the page that lists `proofs`, with the form that requests a proof.
pub fn proofs(proofs: &[Proof]) -> String {
    let mut body = String::new();
    if proofs.is_empty() {
        body.push_str("<p>Nothing has been proved yet.</p>");
    } else {
        body.push_str(concat!(
            "<table><thead><tr><th>Workload</th><th>Steps</th><th>Transcript</th>",
            "</tr></thead><tbody>",
        ));
        for proof in proofs {
            let link = utf8_percent_encode(&proof.workload, NON_ALPHANUMERIC);
            let _ = write!(
                body,
                concat!(
                    "<tr><td>{workload}</td><td>{steps}</td>",
                    r#"<td><a href="{prefix}{link}">{transcript}</a></td></tr>"#,
                ),
                workload = escape(&proof.workload),
                steps = proof.steps,
                prefix = TRANSCRIPT,
                link = link,
                transcript = escape(&proof.transcript),
            );
        }
        body.push_str("</tbody></table>");
    }
    body.push_str(concat!(
        r#"<form method="post" action="/prove">"#,
        r#"<label for="workload">Workload</label>"#,
        r#"<input id="workload" name="workload" required maxlength="256">"#,
        r#"<label for="steps">Steps</label>"#,
        r#"<input id="steps" name="steps" type="number" min="1" required>"#,
        r#"<button type="submit">Prove</button></form>"#,
    ));
    page("Proofs", &body)
}

/// Returns the page that shows `text` under the title `title`.
pub fn message(title: &str, text: &str) -> String {
    page(title, &format!("<p>{}</p>", escape(text)))
}

/// Returns the page for a request that failed with `error`: `503` if it may succeed later, `400`
/// if it was rejected.
pub fn failed(error: &Error) -> Page {
    match error {
        Error::Retry(_) => {
            let text = "This cannot be done now. Try again in a moment.";
            html(StatusCode::SERVICE_UNAVAILABLE, message("Not done", text))
        }
        Error::Reject(reason) => html(StatusCode::BAD_REQUEST, message("Refused", reason)),
    }
}

/// Returns a response with status `status` and the HTML `body`.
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

/// Returns the redirect to `location` sent after a form is submitted.
pub fn see_other(location: &'static str) -> Page {
    let mut response = html(StatusCode::SEE_OTHER, String::new());
    response
        .headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static(location));
    response
}

/// Returns the document titled `title` whose main content is `body`.
fn page(title: &str, body: &str) -> String {
    format!(
        concat!(
            "<!doctype html>",
            r#"<html lang="en"><head><meta charset="utf-8">"#,
            r#"<meta name="viewport" content="width=device-width, initial-scale=1">"#,
            "<title>{title}</title></head>",
            "<body><main><h1>{title}</h1>{body}</main></body></html>",
        ),
        title = escape(title),
        body = body,
    )
}

/// Returns `text` with HTML's special characters replaced by character references.
fn escape(text: &str) -> String {
    text.chars()
        .fold(String::with_capacity(text.len()), |mut escaped, c| {
            match c {
                '&' => escaped.push_str("&amp;"),
                '<' => escaped.push_str("&lt;"),
                '>' => escaped.push_str("&gt;"),
                '"' => escaped.push_str("&quot;"),
                '\'' => escaped.push_str("&#39;"),
                c => escaped.push(c),
            }
            escaped
        })
}

/// The proofs of `verify:proofs@1`, as `run` last folded them.
static PROOFS: LazyLock<Mutex<Table<Proof>>> = LazyLock::new(Mutex::default);

/// Calls `read` on the table of proofs and returns its result.
///
/// # Errors
///
/// Returns [`Error::Retry`] until the table has caught up with the topic.
fn folded<T>(read: impl FnOnce(&Table<Proof>) -> T) -> Result<T> {
    let proofs = PROOFS.lock();
    if !proofs.caught_up() {
        return Err(Error::Retry(String::from("the proofs are not read yet")));
    }
    Ok(read(&proofs))
}

/// Folds `verify:proofs@1` from each key's newest event into [`PROOFS`], at each bookmark.
///
/// # Errors
///
/// Returns the error that ended the subscription.
async fn follow() -> Result<Infallible> {
    let mut followed = Topic::<Proof>::new().follow().await?;
    loop {
        *PROOFS.lock() = followed.table().clone();
        followed.changed().await?;
    }
}

/// The component, which exports `wasi:cli/run` and `wasi:http/handler`.
struct Site;

impl run::Guest for Site {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = follow().await;
        eprintln!("the proofs are not followed: {error}");
        Err(())
    }
}

impl handler::Guest for Site {
    async fn handle(request: Request) -> std::result::Result<Response, ErrorCode> {
        let (parts, body) = http_from_wasi_request(request)?.into_parts();
        let path = parts.uri.path();
        let page = match (&parts.method, path, workload(path)) {
            (&Method::GET, _, Some(workload)) => match transcript(workload).await {
                Ok(Some(transcript)) => return Ok(transcript),
                Ok(None) => html(
                    StatusCode::NOT_FOUND,
                    message("Not found", "No proof of it."),
                ),
                Err(error) => failed(&error),
            },
            (&Method::GET, "/", _) => match listed() {
                Ok(listed) => html(StatusCode::OK, proofs(&listed)),
                Err(error) => failed(&error),
            },
            (&Method::POST, "/prove", _) => asked(&parts, body).await,
            (_, "/" | "/prove", _) | (_, _, Some(_)) => {
                let text = "This page does not take that method.";
                html(StatusCode::METHOD_NOT_ALLOWED, message("Not allowed", text))
            }
            _ => html(
                StatusCode::NOT_FOUND,
                message("Not found", "There is no page here."),
            ),
        };
        http_into_wasi_response(page)
    }
}

/// Returns every proof in `verify:proofs@1`, ordered by workload.
fn listed() -> Result<Vec<Proof>> {
    folded(|table| {
        let proofs = table.iter().filter_map(|(_, proof)| proof.value.clone());
        proofs.collect()
    })
}

/// Requests the proof specified by the form `body`, and responds with a redirect to `/`. Rejects
/// a form from another origin.
async fn asked(parts: &Parts, body: IncomingRequestBody) -> Page {
    let origin = parts
        .headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let authority = parts
        .uri
        .authority()
        .map_or("", http::uri::Authority::as_str);
    if !same_origin(origin, authority) {
        let text = "This form was sent from another site.";
        return html(StatusCode::FORBIDDEN, message("Refused", text));
    }
    let Some((workload, steps)) = read(body).await.as_deref().and_then(form) else {
        let text = "The form names no workload, or no number of steps.";
        return html(StatusCode::BAD_REQUEST, message("Refused", text));
    };
    match prover::prove(workload, steps).await {
        Ok(_) => see_other("/"),
        Err(error) => failed(&error.into()),
    }
}

/// Reads the whole of `body`, or returns `None` if it cannot be read or is longer than [`LIMIT`].
async fn read(body: IncomingRequestBody) -> Option<Bytes> {
    Some(Limited::new(body, LIMIT).collect().await.ok()?.to_bytes())
}

/// Returns a response whose body is the transcript of `workload`'s proof, streamed directly from
/// its object, or `None` if the workload has no proof.
async fn transcript(workload: String) -> Result<Option<Response>> {
    let proof = folded(|table| table.get(&workload).and_then(|proof| proof.value.clone()))?;
    let Some(proof) = proof else {
        return Ok(None);
    };
    let container = Container::open(&TRANSCRIPTS).await?;
    let (contents, ended) = container.read(&proof.transcript).await?.into_parts();
    let headers: [(String, Vec<u8>); 1] =
        [(header::CONTENT_TYPE.as_str().to_owned(), OCTETS.into())];
    let headers = Fields::from_list(&headers).expect("a constant header is valid");
    let (trailers, end) = wasip3::wit_future::new(|| Ok(None));
    let (response, _) = Response::new(headers, Some(contents), end);
    wit_bindgen::spawn_local(async move {
        let ended = ended.await;
        let ended = ended
            .map(|()| None)
            .map_err(|error| ErrorCode::InternalError(Some(Error::from(error).to_string())));
        drop(trailers.write(ended).await);
    });
    Ok(Some(response))
}

/// The wit-bindgen bindings for the world in `world.wit`, and the exports of [`Site`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Site;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:site-component/site",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:log/log@1.0.0": ::locket::log::log,
            "locket:blobstore/types@0.2.0": ::locket::blobstore::types,
            "locket:blobstore/container@0.2.0": ::locket::blobstore::container,
            "locket:blobstore/blobstore@0.2.0": ::locket::blobstore::blobstore,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:cli/run@0.3.2": generate,
            "verify:prover/prover@1.0.0": generate,
        },
    });

    export!(Site with_types_in self);
}
