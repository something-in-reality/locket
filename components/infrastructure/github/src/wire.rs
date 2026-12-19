//! The parts of GitHub's REST API used for owners, organizations, memberships and repositories.

use http::{StatusCode, header};
use infrastructure::http::{Answer, Reason};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::account::Role;

/// The message of an error response, and the messages of its errors.
#[derive(Debug, Deserialize)]
struct Failure {
    message: String,
    #[serde(default)]
    errors: Vec<Value>,
}

/// Returns the description of one entry of a response's `errors`: its text, its message, or its
/// field and code.
fn detail(error: &Value) -> Option<String> {
    match error {
        Value::String(text) => Some(text.clone()),
        Value::Object(object) => match object.get("message").and_then(Value::as_str) {
            Some(message) => Some(message.to_owned()),
            None => Some(format!(
                "{} {}",
                object.get("field")?.as_str()?,
                object.get("code")?.as_str()?
            )),
        },
        _ => None,
    }
}

/// The header that counts the requests left before GitHub's primary rate limit resets.
const REMAINING: &str = "x-ratelimit-remaining";

/// Returns the message in the body `body` of an error response, followed by its errors if it has
/// any.
fn message(body: &[u8]) -> Option<String> {
    let failure: Failure = serde_json::from_slice(body).ok()?;
    let details: Vec<String> = failure.errors.iter().filter_map(detail).collect();
    if details.is_empty() {
        Some(failure.message)
    } else {
        Some(format!("{}: {}", failure.message, details.join("; ")))
    }
}

/// Returns whether `answer` is GitHub's rate limit: a 403 or 429 with `retry-after`, a secondary
/// limit, or with no requests remaining, the primary limit.
fn limited(answer: &Answer) -> bool {
    let status = answer.status;
    let refused = status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS;
    let headers = &answer.headers;
    let exhausted = headers
        .get(REMAINING)
        .is_some_and(|remaining| remaining == "0");
    refused && (headers.contains_key(header::RETRY_AFTER) || exhausted)
}

/// Returns the reason of the error response `answer`: the message in its body, transient if it
/// is a rate limit. A rate limit has a reason even if its body has no message.
pub(crate) fn reason(answer: &Answer) -> Option<Reason> {
    let message = message(&answer.body);
    if !limited(answer) {
        return message.map(|message| Reason {
            message,
            transient: false,
        });
    }
    Some(Reason {
        message: message.unwrap_or_else(|| "rate limit exceeded".to_owned()),
        transient: true,
    })
}

/// Returns whether `body`, GitHub's 422 response to a change of a repository's visibility, says
/// that the repository already has that visibility.
pub(crate) fn unchanged(body: &[u8]) -> bool {
    message(body).is_some_and(|message| message.to_lowercase().contains("visibility is already"))
}

/// Returns the `T` in a field, or `T`'s default if GitHub returns `null` or omits the field.
fn or_default<'de, T: Deserialize<'de> + Default, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A user or an owner, as returned by GitHub.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct User {
    pub(crate) login: String,
    #[serde(default, rename = "type")]
    pub(crate) kind: Option<String>,
}

impl User {
    /// Returns whether the owner is an organization on GitHub.
    pub(crate) fn is_organization(&self) -> bool {
        self.kind.as_deref() == Some("Organization")
    }
}

/// An organization as returned by GitHub, limited to the fields locket sets.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Organization {
    #[serde(default, deserialize_with = "or_default")]
    name: String,
    #[serde(default, deserialize_with = "or_default")]
    billing_email: String,
    #[serde(default, deserialize_with = "or_default")]
    blog: String,
    #[serde(default, deserialize_with = "or_default")]
    description: String,
    #[serde(default, deserialize_with = "or_default")]
    has_organization_projects: bool,
    #[serde(default, deserialize_with = "or_default")]
    has_repository_projects: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_repositories: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_public_repositories: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_private_repositories: bool,
    #[serde(default, deserialize_with = "or_default")]
    members_can_create_internal_repositories: bool,
    #[serde(default)]
    plan: Value,
}

impl Organization {
    /// Returns the organization's settings as GitHub stores them, with GitHub's field names. A
    /// string or flag that is `null` becomes `""` or `false`. The internal-repositories flag
    /// exists only on an enterprise plan, and is omitted on any other plan.
    pub(crate) fn state(&self) -> Value {
        let mut state = json!({
            "name": self.name,
            "billing_email": self.billing_email,
            "blog": self.blog,
            "description": self.description,
            "has_organization_projects": self.has_organization_projects,
            "has_repository_projects": self.has_repository_projects,
            "members_can_create_repositories": self.members_can_create_repositories,
            "members_can_create_public_repositories": self.members_can_create_public_repositories,
            "members_can_create_private_repositories": self.members_can_create_private_repositories,
        });
        if self.plan["name"].as_str() == Some("enterprise") {
            state["members_can_create_internal_repositories"] =
                json!(self.members_can_create_internal_repositories);
        }
        state
    }
}

/// A membership as returned by GitHub.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Membership {
    pub(crate) role: Role,
}

/// A repository as returned by GitHub, limited to the fields locket reads.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Repository {
    pub(crate) name: String,
    description: Option<String>,
    private: Option<bool>,
    visibility: Option<String>,
    has_issues: Option<bool>,
    has_projects: Option<bool>,
    has_wiki: Option<bool>,
    archived: Option<bool>,
}

impl Repository {
    /// Returns the repository's settings as GitHub stores them, with GitHub's field names.
    /// `description` is `""` if the repository has none, and `visibility` is derived from
    /// `private` if the response does not include it. A field missing from the response is
    /// omitted.
    pub(crate) fn state(&self) -> Value {
        let visibility = self.visibility.clone().or(match self.private {
            Some(true) => Some("private".to_owned()),
            Some(false) => Some("public".to_owned()),
            None => None,
        });
        let fields = [
            (
                "description",
                Some(json!(self.description.clone().unwrap_or_default())),
            ),
            ("visibility", visibility.map(Value::String)),
            ("has_issues", self.has_issues.map(Value::Bool)),
            ("has_projects", self.has_projects.map(Value::Bool)),
            ("has_wiki", self.has_wiki.map(Value::Bool)),
            ("archived", self.archived.map(Value::Bool)),
        ];
        let present = fields
            .into_iter()
            .filter_map(|(field, value)| Some((field.to_owned(), value?)));
        Value::Object(present.collect())
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use http::{HeaderMap, HeaderValue, StatusCode};
    use infrastructure::http::Answer;
    use locket::schema::Transient as _;

    use super::*;

    /// Returns GitHub's response with `status` and `headers`, and a body with a message.
    fn answered(status: StatusCode, headers: &[(&'static str, &'static str)]) -> Answer {
        let headers = headers.iter().map(|&(name, value)| {
            (
                name.parse().expect("a header"),
                HeaderValue::from_static(value),
            )
        });
        Answer {
            host: "api.github.com".to_owned(),
            status,
            headers: headers.collect::<HeaderMap>(),
            body: Bytes::from_static(br#"{"message":"API rate limit exceeded"}"#),
        }
    }

    /// Returns whether the error that `answer` is refused with is transient.
    fn transient(answer: Answer) -> bool {
        let refused = answer.success(reason).expect_err("an error status");
        refused.is_transient()
    }

    #[test]
    fn a_forbidden_response_with_no_requests_remaining_is_transient() {
        let answer = answered(StatusCode::FORBIDDEN, &[(REMAINING, "0")]);
        assert!(transient(answer));
    }

    #[test]
    fn a_forbidden_response_with_retry_after_is_transient() {
        let answer = answered(StatusCode::FORBIDDEN, &[("retry-after", "60")]);
        assert!(transient(answer));
    }

    #[test]
    fn a_forbidden_response_with_requests_remaining_is_not_transient() {
        let answer = answered(StatusCode::FORBIDDEN, &[(REMAINING, "4999")]);
        assert!(!transient(answer));
    }

    #[test]
    fn a_rate_limit_is_read_by_its_headers_not_its_message() {
        assert!(!transient(answered(StatusCode::FORBIDDEN, &[])));
    }

    #[test]
    fn a_rate_limit_without_a_message_is_transient() {
        let mut answer = answered(StatusCode::FORBIDDEN, &[("retry-after", "1")]);
        answer.body = Bytes::new();
        assert!(transient(answer));
    }
}
