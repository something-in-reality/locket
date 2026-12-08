//! `site`: the pages of a verification tool.
//!
//! `/` lists what has been proved, from `verify:proofs@1`, and the principal the kernel names
//! for the request; its form posts to `/prove`, which asks `prover` for a proof through
//! `verify:prover@1` and sends the person back to `/`. A form from another site is refused.

use std::fmt::Write as _;

use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderValue};
use http::{Method, StatusCode};
use http_body_util::{BodyExt as _, Full, Limited};
use locket::{Client as _, Error, Principal, Record};
use verify::proofs::Proof;
use verify::prover;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{IncomingRequestBody, http_from_wasi_request, http_into_wasi_response};

locket::component! {
    "wasi:http/handler" => handle,
}

/// The most proofs a page lists.
const LIST: u32 = 100;

/// The longest form read, in bytes.
const LIMIT: usize = 4 * 1024;

/// What every page forbids: any content but its own markup, and being framed.
const POLICY: &str = "default-src 'none'; frame-ancestors 'none'";

/// A response of a page.
type Page = http::Response<Full<Bytes>>;

/// Answers `request`.
async fn handle(request: Request) -> Result<Response, ErrorCode> {
    let request = http_from_wasi_request(request)?;
    http_into_wasi_response(respond(request).await)
}

/// Answers `request` with a page, or the redirect that follows a form.
async fn respond(request: http::Request<IncomingRequestBody>) -> Page {
    let (parts, body) = request.into_parts();
    match (&parts.method, parts.uri.path()) {
        (&Method::GET, "/") => match WORLD.list::<Proof>(None, LIST).await {
            Ok(records) => html(StatusCode::OK, proofs(&principal(&parts.headers), &records)),
            Err(error) => failed(&error),
        },
        (&Method::POST, "/prove") => {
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
            let Some(request) = read(body).await.as_deref().and_then(form) else {
                let text = "The form names no workload, or no number of steps.";
                return html(StatusCode::BAD_REQUEST, message("Refused", text));
            };
            match WORLD.send(&request).await {
                Ok(_) => see_other("/"),
                Err(error) => failed(&error),
            }
        }
        (_, "/" | "/prove") => {
            let text = "This page does not take that method.";
            html(StatusCode::METHOD_NOT_ALLOWED, message("Not allowed", text))
        }
        _ => html(
            StatusCode::NOT_FOUND,
            message("Not found", "There is no page here."),
        ),
    }
}

/// Returns the principal the kernel names in `headers`; anonymous where it names none.
fn principal(headers: &HeaderMap) -> Principal {
    headers
        .get(locket::PRINCIPAL)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .unwrap_or(Principal::Anonymous)
}

/// Returns the body `body` holds, or `None` where it cannot be read or is longer than
/// [`LIMIT`].
async fn read(body: IncomingRequestBody) -> Option<Bytes> {
    Some(Limited::new(body, LIMIT).collect().await.ok()?.to_bytes())
}

/// Returns the page of a request that `error` failed.
fn failed(error: &Error) -> Page {
    match error {
        Error::Retry(_) => {
            let text = "The prover is busy. Try again in a moment.";
            html(StatusCode::SERVICE_UNAVAILABLE, message("Not done", text))
        }
        Error::Reject(reason) => html(StatusCode::BAD_REQUEST, message("Refused", reason)),
    }
}

/// Returns the page that lists `records`, for `principal`, with the form that asks for a proof.
pub fn proofs(principal: &Principal, records: &[Record<Proof>]) -> String {
    let mut body = format!(
        "<p>You are <code>{}</code>.</p>",
        escape(&principal.to_string())
    );
    let listed: Vec<&Proof> = records
        .iter()
        .filter_map(|record| record.value.as_ref())
        .collect();
    if listed.is_empty() {
        body.push_str("<p>Nothing has been proved yet.</p>");
    } else {
        body.push_str(concat!(
            "<table><thead><tr><th>Workload</th><th>Steps</th><th>Transcript</th>",
            "<th>Asked by</th></tr></thead><tbody>",
        ));
        for proof in listed {
            let _ = write!(
                body,
                "<tr><td>{}</td><td>{}</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                escape(&proof.workload),
                proof.steps,
                proof.transcript.hash,
                escape(&proof.requester.to_string()),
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

/// Returns the request the form `bytes` states: its fields `workload` and `steps`.
///
/// Returns `None` where a field is missing or `steps` is not a number.
pub fn form(bytes: &[u8]) -> Option<prover::Request> {
    let (mut workload, mut steps) = (None, None);
    for (name, value) in url::form_urlencoded::parse(bytes) {
        match &*name {
            "workload" => workload = Some(value.trim().to_owned()),
            "steps" => steps = value.trim().parse().ok(),
            _ => {}
        }
    }
    Some(prover::Request {
        workload: workload?,
        steps: steps?,
    })
}

/// Returns whether a form whose `Origin` is `origin` was sent from the site at `authority`: a
/// request with no `Origin` was not sent by a browser from another site.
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

/// Returns the page that says `text` under the title `title`.
pub fn message(title: &str, text: &str) -> String {
    page(title, &format!("<p>{}</p>", escape(text)))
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

/// Returns `text` with the characters HTML gives meaning to replaced by their references.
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

/// Returns the redirect to `location` that follows a form.
fn see_other(location: &'static str) -> Page {
    let mut response = html(StatusCode::SEE_OTHER, String::new());
    response
        .headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static(location));
    response
}

#[cfg(test)]
mod tests {
    use locket::{Blob, Hash, Placement};

    use super::*;

    fn record(workload: &str) -> Record<Proof> {
        let requester = Principal::Component(Placement {
            component: "site".into(),
            host: "one".into(),
        });
        let proof = Proof {
            workload: workload.into(),
            steps: 7,
            transcript: Blob {
                hash: Hash::of(b"t"),
                size: 1,
                media_type: verify::proofs::TRANSCRIPT.into(),
            },
            requester: requester.clone(),
        };
        Record {
            offset: 3,
            time: 0,
            author: requester,
            key: workload.into(),
            value: Some(proof),
        }
    }

    #[test]
    fn lists_each_proof_and_names_the_principal() {
        let person = Principal::Person("alice@example.org".into());
        let page = proofs(&person, &[record("sha-chain")]);
        assert!(page.contains("person:alice@example.org"));
        assert!(page.contains("<td>sha-chain</td><td>7</td>"));
        assert!(page.contains(&Hash::of(b"t").to_string()));
        assert!(page.contains("component:site@one"));
        assert!(page.contains(r#"action="/prove""#));
        let empty = proofs(&Principal::Anonymous, &[]);
        assert!(empty.contains("Nothing has been proved yet."));
    }

    #[test]
    fn escapes_what_it_lists() {
        let page = proofs(&Principal::Anonymous, &[record("<b>&")]);
        assert!(page.contains("&lt;b&gt;&amp;"));
        assert!(!page.contains("<b>"));
        assert!(!page.contains("<script"));
    }

    #[test]
    fn reads_a_workload_and_its_steps_from_a_form() {
        let request = form(b"workload=sha+chain&steps=12&other=x");
        assert_eq!(
            request,
            Some(prover::Request {
                workload: "sha chain".into(),
                steps: 12,
            })
        );
        assert_eq!(form(b"workload=w"), None);
        assert_eq!(form(b"workload=w&steps=many"), None);
        assert_eq!(form(b"steps=3"), None);
    }

    #[test]
    fn takes_a_form_from_its_own_origin_alone() {
        let authority = "proofs.example.org";
        assert!(same_origin(None, authority));
        assert!(same_origin(Some("https://proofs.example.org"), authority));
        assert!(same_origin(Some("https://Proofs.Example.org"), authority));
        assert!(!same_origin(Some("https://evil.example"), authority));
        assert!(!same_origin(Some("null"), authority));
        assert!(same_origin(Some("http://localhost:8080"), "localhost:8080"));
        assert!(!same_origin(
            Some("http://localhost:8081"),
            "localhost:8080"
        ));
    }
}
