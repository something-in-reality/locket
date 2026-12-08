//! `site`: the pages of the verification tool.
//!
//! `/` lists the proofs of `verify:proofs@1` and names the principal the kernel names for the
//! request; its form posts to `/prove`, which asks `verify:prover` for a proof with that
//! principal as its requester and sends the person back to `/`. A form from another site is
//! refused. `/transcript/<workload>` is the transcript of the workload's proof, streamed from
//! `verify:transcripts@1`.

use std::fmt::Write as _;

use bindings::exports::wasi::http::handler::Guest;
use bindings::verify::prover::prover;
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderValue};
use http::request::Parts;
use http::{Method, StatusCode};
use http_body_util::{BodyExt as _, Full, Limited};
use locket::guest::Topic;
use locket::guest::blobstore::blobstore;
use locket::{Error, Principal, Result};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use verify::{Proof, TRANSCRIPTS};
use wasip3::http::types::{ErrorCode, Fields, Request, Response};
use wasip3::http_compat::{IncomingRequestBody, http_from_wasi_request, http_into_wasi_response};

/// The path a transcript is served under, before its workload's name.
pub const TRANSCRIPT: &str = "/transcript/";

/// The media type of a transcript, an object `.bin`.
pub const OCTETS: &str = "application/octet-stream";

/// The longest form read, in bytes.
pub const LIMIT: usize = 4 * 1024;

/// What every page forbids: any content but its own markup, and being framed.
const POLICY: &str = "default-src 'none'; frame-ancestors 'none'";

/// A response of a page.
pub type Page = http::Response<Full<Bytes>>;

/// Returns the principal the kernel names in `headers`; anonymous where it names none.
pub fn principal(headers: &HeaderMap) -> Principal {
    headers
        .get(locket::PRINCIPAL)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .unwrap_or(Principal::Anonymous)
}

/// Returns the workload and the steps the form `bytes` states in its fields `workload` and
/// `steps`.
///
/// Returns `None` where a field is missing or `steps` is not a number.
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

/// Returns the workload whose transcript `path` names: [`TRANSCRIPT`] and the workload's name,
/// percent-encoded.
///
/// Returns `None` for any other path.
pub fn workload(path: &str) -> Option<String> {
    let encoded = path
        .strip_prefix(TRANSCRIPT)
        .filter(|encoded| !encoded.is_empty())?;
    Some(percent_decode_str(encoded).decode_utf8().ok()?.into_owned())
}

/// Returns the page that lists `proofs`, for `principal`, with the form that asks for a proof.
pub fn proofs(principal: &Principal, proofs: &[Proof]) -> String {
    let mut body = format!(
        "<p>You are <code>{}</code>.</p>",
        escape(&principal.to_string())
    );
    if proofs.is_empty() {
        body.push_str("<p>Nothing has been proved yet.</p>");
    } else {
        body.push_str(concat!(
            "<table><thead><tr><th>Workload</th><th>Steps</th><th>Transcript</th>",
            "<th>Asked by</th></tr></thead><tbody>",
        ));
        for proof in proofs {
            let link = utf8_percent_encode(&proof.workload, NON_ALPHANUMERIC);
            let _ = write!(
                body,
                concat!(
                    "<tr><td>{workload}</td><td>{steps}</td>",
                    r#"<td><a href="{prefix}{link}">{transcript}</a></td>"#,
                    "<td><code>{requester}</code></td></tr>",
                ),
                workload = escape(&proof.workload),
                steps = proof.steps,
                prefix = TRANSCRIPT,
                link = link,
                transcript = escape(&proof.transcript),
                requester = escape(&proof.requester),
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

/// Returns the page that says `text` under the title `title`.
pub fn message(title: &str, text: &str) -> String {
    page(title, &format!("<p>{}</p>", escape(text)))
}

/// Returns the page of a request that `error` failed: `503` where it may succeed later, `400`
/// where it is refused.
pub fn failed(error: &Error) -> Page {
    match error {
        Error::Retry(_) => {
            let text = "This cannot be done now. Try again in a moment.";
            html(StatusCode::SERVICE_UNAVAILABLE, message("Not done", text))
        }
        Error::Reject(reason) => html(StatusCode::BAD_REQUEST, message("Refused", reason)),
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

/// Returns the redirect to `location` that follows a form.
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

/// The component: it exports `wasi:http/handler`.
struct Site;

impl Guest for Site {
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
            (&Method::GET, "/", _) => match listed().await {
                Ok(listed) => html(StatusCode::OK, proofs(&principal(&parts.headers), &listed)),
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

/// Returns every proof of `verify:proofs@1`.
async fn listed() -> Result<Vec<Proof>> {
    Topic::<Proof>::open().await?.values().await
}

/// Asks for the proof the form `body` states, from the principal `parts` names, and answers the
/// redirect to `/`; refuses a form of another origin.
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
    let requester = principal(&parts.headers).to_string();
    match prover::prove(workload, steps, requester).await {
        Ok(_) => see_other("/"),
        Err(error) => failed(&error.into()),
    }
}

/// Returns the body `body` holds, or `None` where it cannot be read or is longer than [`LIMIT`].
async fn read(body: IncomingRequestBody) -> Option<Bytes> {
    Some(Limited::new(body, LIMIT).collect().await.ok()?.to_bytes())
}

/// Returns the response whose body is the transcript of `workload`'s proof, its object's stream
/// itself; `None` where the workload has no proof. A blobstore error, the draft's string, is
/// answered `retry`.
async fn transcript(workload: String) -> Result<Option<Response>> {
    let Some(proof) = Topic::<Proof>::open().await?.get(&workload).await? else {
        return Ok(None);
    };
    let container = blobstore::get_container(TRANSCRIPTS.to_owned());
    let container = container.await.map_err(Error::Retry)?;
    let value = container.get_data(proof.transcript, 0, u64::MAX).await;
    let (contents, ended) = value.map_err(Error::Retry)?;
    let headers: [(String, Vec<u8>); 1] =
        [(header::CONTENT_TYPE.as_str().to_owned(), OCTETS.into())];
    let headers = Fields::from_list(&headers).expect("a constant header is valid");
    let (trailers, end) = wasip3::wit_future::new(|| Ok(None));
    let (response, _) = Response::new(headers, Some(contents), end);
    wit_bindgen::spawn_local(async move {
        let ended = ended.await;
        let ended = ended
            .map(|()| None)
            .map_err(|error| ErrorCode::InternalError(Some(error)));
        drop(trailers.write(ended).await);
    });
    Ok(Some(response))
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Site`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Site;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:site-component/site",
        with: {
            "locket:component/types@1.0.0": ::locket::guest::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::guest::keyvalue::store,
            "locket:blobstore/types@0.1.0": ::locket::guest::blobstore::types,
            "locket:blobstore/container@0.1.0": ::locket::guest::blobstore::container,
            "locket:blobstore/blobstore@0.1.0": ::locket::guest::blobstore::blobstore,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "verify:prover/prover@1.0.0": generate,
        },
    });

    export!(Site with_types_in self);
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use http::HeaderMap;

    use super::*;

    fn proof(workload: &str) -> Proof {
        Proof {
            workload: workload.into(),
            steps: 7,
            transcript: format!("{workload}.bin"),
            requester: "person:alice@example.org".into(),
        }
    }

    #[test]
    fn the_principal_is_the_header_the_kernel_sets_and_anonymous_without_it() {
        let mut headers = HeaderMap::new();
        assert_eq!(principal(&headers), Principal::Anonymous);
        headers.insert(
            locket::PRINCIPAL,
            HeaderValue::from_static("person:alice@example.org"),
        );
        assert_eq!(
            principal(&headers),
            Principal::Person("alice@example.org".into())
        );
    }

    #[test]
    fn the_list_names_the_principal_and_links_each_proof_s_transcript() {
        let person = Principal::Person("alice@example.org".into());
        expect![[r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Proofs</title></head><body><main><h1>Proofs</h1><p>You are <code>person:alice@example.org</code>.</p><table><thead><tr><th>Workload</th><th>Steps</th><th>Transcript</th><th>Asked by</th></tr></thead><tbody><tr><td>sha chain</td><td>7</td><td><a href="/transcript/sha%20chain">sha chain.bin</a></td><td><code>person:alice@example.org</code></td></tr></tbody></table><form method="post" action="/prove"><label for="workload">Workload</label><input id="workload" name="workload" required maxlength="256"><label for="steps">Steps</label><input id="steps" name="steps" type="number" min="1" required><button type="submit">Prove</button></form></main></body></html>"#]]
        .assert_eq(&proofs(&person, &[proof("sha chain")]));
        let empty = proofs(&Principal::Anonymous, &[]);
        assert!(empty.contains("<p>You are <code>anonymous</code>.</p>"));
        assert!(empty.contains("<p>Nothing has been proved yet.</p>"));
    }

    #[test]
    fn the_list_escapes_what_it_lists() {
        let page = proofs(&Principal::Anonymous, &[proof("<b>&")]);
        assert!(page.contains("<td>&lt;b&gt;&amp;</td>"));
        assert!(!page.contains("<b>"));
    }

    #[test]
    fn a_transcript_s_path_names_its_workload_percent_encoded() {
        assert_eq!(workload("/transcript/sha-chain"), Some("sha-chain".into()));
        assert_eq!(
            workload("/transcript/sha%20chain"),
            Some("sha chain".into())
        );
        assert_eq!(workload("/transcript/"), None);
        assert_eq!(workload("/prove"), None);
        assert_eq!(workload("/transcript/%FF"), None);
    }

    #[test]
    fn a_form_states_a_workload_and_its_steps() {
        assert_eq!(
            form(b"workload=sha+chain&steps=12&other=x"),
            Some(("sha chain".into(), 12))
        );
        assert_eq!(form(b"workload=w"), None);
        assert_eq!(form(b"workload=w&steps=many"), None);
        assert_eq!(form(b"steps=3"), None);
    }

    #[test]
    fn a_form_is_taken_from_its_own_origin_alone() {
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

    #[test]
    fn a_failure_is_a_page_whose_status_says_whether_to_try_again() {
        let retry = failed(&Error::Retry("unreachable".into()));
        assert_eq!(retry.status(), StatusCode::SERVICE_UNAVAILABLE);
        let reject = failed(&Error::Reject("a workload takes 1 to 1048576 steps".into()));
        assert_eq!(reject.status(), StatusCode::BAD_REQUEST);
    }
}
