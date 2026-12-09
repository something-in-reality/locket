//! GitHub's REST API, as far as owners, organizations, memberships and repositories.

use locket::http::Reason;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::file::Role;

/// An error answer's message and the messages of its errors.
#[derive(Debug, Deserialize)]
struct Failure {
    message: String,
    #[serde(default)]
    errors: Vec<Value>,
}

/// Returns what one of an answer's `errors` says: its text, its message, or its field and code.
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

/// Returns the reason of an error answer's `body`: its message, with its errors' where it has
/// any. A rate limit, primary or secondary, is transient.
pub(crate) fn reason(body: &[u8]) -> Option<Reason> {
    let failure: Failure = serde_json::from_slice(body).ok()?;
    let details: Vec<String> = failure.errors.iter().filter_map(detail).collect();
    let message = if details.is_empty() {
        failure.message
    } else {
        format!("{}: {}", failure.message, details.join("; "))
    };
    let transient = message.to_lowercase().contains("rate limit");
    Some(Reason { message, transient })
}

/// Returns whether `body`, GitHub's answer of 422 to a change of a repository's visibility, says
/// the repository holds that visibility already.
pub(crate) fn unchanged(body: &[u8]) -> bool {
    reason(body).is_some_and(|reason| {
        reason
            .message
            .to_lowercase()
            .contains("visibility is already")
    })
}

/// Returns the `T` a field holds, or its default where GitHub holds `null` or leaves it out.
fn or_default<'de, T: Deserialize<'de> + Default, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A user, or an owner, as GitHub answers it.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct User {
    pub(crate) login: String,
    #[serde(default, rename = "type")]
    pub(crate) kind: Option<String>,
}

impl User {
    /// Returns whether GitHub holds the owner as an organization.
    pub(crate) fn is_organization(&self) -> bool {
        self.kind.as_deref() == Some("Organization")
    }
}

/// An organization as GitHub answers it, in the fields locket sets.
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
    /// Returns the organization's settings as GitHub holds them, by its names: a string or flag
    /// held as `null` is `""` or `false`. The internal-repositories flag exists on an enterprise
    /// plan only, and off it is not held.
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

/// A membership as GitHub answers it.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Membership {
    pub(crate) role: Role,
}

/// A repository as GitHub answers it, in the fields locket reads.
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
    /// Returns the repository's settings as GitHub holds them, by its names: `description` as
    /// `""` where it holds none, and `visibility` as `private` states it where it names none. A
    /// field the answer lacks is not held.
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
        let held = fields
            .into_iter()
            .filter_map(|(field, value)| Some((field.to_owned(), value?)));
        Value::Object(held.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_reads_as_its_message_and_errors() {
        let body = br#"{"message": "Validation Failed", "errors": [{"resource": "Repository", "field": "name", "code": "already_exists"}], "documentation_url": "https://docs.github.com"}"#;
        let reason = reason(body).expect("a reason");
        assert_eq!(reason.message, "Validation Failed: name already_exists");
        assert!(!reason.transient);
        let limited = br#"{"message": "API rate limit exceeded for user ID 1."}"#;
        assert!(super::reason(limited).expect("a reason").transient);
        assert!(unchanged(
            br#"{"message": "Visibility is already private", "errors": ["visibility is already private"]}"#
        ));
    }

    // A repository's state is its settings as GitHub holds them; one marked private with no
    // visibility is private.
    #[test]
    fn a_repository_is_read_as_its_settings() {
        let answer: Repository = serde_json::from_value(json!({
            "id": 1, "name": "site", "description": null, "private": true,
            "has_issues": true, "archived": false
        }))
        .expect("a repository");
        assert_eq!(
            answer.state(),
            json!({ "description": "", "visibility": "private", "has_issues": true, "archived": false })
        );
    }
}
