//! GitHub's REST API.

use controller::Permit;
use futures::try_join;
use http::header::{HeaderName, HeaderValue};
use http::{Method, StatusCode, header};
use locket::schema::{Error, Report, Result, Transient as _};
use provider::http::{self as api, Answer, Means, Reason, url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::{Account, LOCKET};

const API: &str = "https://api.github.com/";

const VERSION: (HeaderName, HeaderValue) = (
    HeaderName::from_static("x-github-api-version"),
    HeaderValue::from_static("2022-11-28"),
);

/// The header that counts the requests left until the rate limit resets.
const REMAINING: &str = "x-ratelimit-remaining";

/// The most items that a page of a list may have.
const PER_PAGE: (&str, usize) = ("100", 100);

/// An invitation to an organization.
#[derive(Debug, Deserialize)]
struct Invitation {
    /// `None` where it was sent to an address.
    login: Option<String>,
    role: String,
}

/// A variable of a repository's workflows.
#[derive(Debug, Deserialize)]
struct Variable {
    value: String,
}

#[derive(Debug, Deserialize)]
struct Failure {
    message: String,
    #[serde(default)]
    errors: Vec<Value>,
}

/// Returns the reason in the error response `answer`. A 403 or 429 is a rate limit if it says when to send
/// the request again, or that none is left. A 422 says of a visibility that it was set before.
fn reason(answer: &Answer) -> Option<Reason> {
    let failure: Option<Failure> = serde_json::from_slice(&answer.body).ok();
    let message = failure.map(|failure| {
        let errors = failure.errors.iter().map(|error| match error {
            Value::String(text) => text.clone(),
            error => (error["message"].as_str()).map_or_else(|| error.to_string(), str::to_owned),
        });
        [failure.message.clone()]
            .into_iter()
            .chain(errors)
            .collect::<Vec<_>>()
            .join("; ")
    });
    let statuses = [StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS];
    let none_left = answer
        .headers
        .get(REMAINING)
        .is_some_and(|left| left == "0");
    let later = answer.headers.contains_key(header::RETRY_AFTER) || none_left;
    if statuses.contains(&answer.status) && later {
        let message = message.unwrap_or_else(|| "rate limit exceeded".to_owned());
        let means = Means::Refused;
        return Some(Reason { message, means });
    }
    let message = message?;
    let set = message.to_lowercase().contains("visibility is already");
    let means = if set { Means::Done } else { Means::Failed };
    Some(Reason { message, means })
}

/// Returns `error`, for which the mark of the repository `name` was not read or written, with the
/// repository and the permission that a token without it needs.
fn unmarked(name: &str, error: &provider::Error) -> Error {
    let forbidden = StatusCode::FORBIDDEN;
    let needs = match error {
        provider::Error::Status { status, .. } if *status == forbidden => {
            "; the token needs the permission `Variables`, to read and write"
        }
        _ => "",
    };
    let why = format!(
        "the variable `{LOCKET}` of `{name}`: {}{needs}",
        Report::new(error)
    );
    match error.is_transient() {
        true => Error::Retry(why),
        false => Error::Reject(why),
    }
}

#[derive(Debug)]
pub(crate) struct Client(api::Client);

impl Client {
    pub(crate) async fn open() -> Result<Client> {
        let token = provider::token().await?;
        let accept = HeaderValue::from_static("application/vnd.github+json");
        let client = api::Client::new(token, reason).header(header::ACCEPT, accept);
        Ok(Client(client.header(VERSION.0, VERSION.1)))
    }

    /// Returns the object at `path`, or `None` if there is none. A repository that was renamed is still
    /// found by the name that it had, as long as no other has that.
    pub(crate) async fn find<T: DeserializeOwned>(&self, path: &[&str]) -> Result<Option<T>> {
        Ok(self.0.find(url(API, path, &[]).as_str()).await?)
    }

    /// Returns each repository of `login`, whose token this is where it is no organization.
    pub(crate) async fn repositories(
        &self,
        login: &str,
        is_organization: bool,
    ) -> Result<Vec<Value>> {
        match is_organization {
            true => self.list(&["orgs", login, "repos"], &[]).await,
            false => {
                let own = [("affiliation", "owner")];
                self.list(&["user", "repos"], &own).await
            }
        }
    }

    /// Returns the mark of the repository `name` of `login`, whoever's it is.
    pub(crate) async fn mark(&self, login: &str, name: &str) -> Result<Option<String>> {
        let path = ["repos", login, name, "actions", "variables", LOCKET];
        let variable = self.0.find(url(API, &path, &[]).as_str()).await;
        let variable = variable.map_err(|error| unmarked(name, &error))?;
        Ok(variable.map(|variable: Variable| variable.value))
    }

    /// Gives the repository `name` of `login` the `mark`. Where that is refused, it is refused for good if the
    /// repository `closes` after it: another try would open the repository again.
    pub(crate) async fn set_mark(
        &self,
        permit: &Permit,
        login: &str,
        name: &str,
        mark: &str,
        closes: bool,
    ) -> Result<()> {
        let path = ["repos", login, name, "actions", "variables"];
        let body = json!({ "name": LOCKET, "value": mark });
        let url = url(API, &path, &[]);
        let written = self
            .0
            .write(permit, Method::POST, url.as_str(), Some(&body));
        let written = written.await;
        written.map(drop).map_err(|error| {
            let refused = matches!(&error, provider::Error::Status { status, .. } if status.is_client_error());
            match unmarked(name, &error) {
                Error::Retry(why) if refused && closes => Error::Reject(why),
                error => error,
            }
        })
    }

    /// Returns the role of each member of the organization `login`, and of each user that it has invited, by
    /// their login.
    pub(crate) async fn members(&self, login: &str) -> Result<Map<String, Value>> {
        let mut members = Map::new();
        let [path, invited] = ["members", "invitations"].map(|of| ["orgs", login, of]);
        let [admins, others] = [[("role", "admin")], [("role", "member")]];
        let (admins, others, invited) = try_join!(
            self.list::<Account>(&path, &admins),
            self.list::<Account>(&path, &others),
            self.list::<Invitation>(&invited, &[]),
        )?;
        for (role, listed) in [("admin", admins), ("member", others)] {
            members.extend(listed.into_iter().map(|it| (it.login, role.into())));
        }
        members.extend(invited.into_iter().filter_map(|invited| {
            let role = match invited.role.as_str() {
                "admin" => "admin",
                "direct_member" => "member",
                _ => return None,
            };
            Some((invited.login?, role.into()))
        }));
        Ok(members)
    }

    /// Returns every item of the list at `path`, read page by page.
    async fn list<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Vec<T>> {
        let mut items = Vec::new();
        for page in 1u32.. {
            let number = page.to_string();
            let paged = [("per_page", PER_PAGE.0), ("page", number.as_str())];
            let url = url(API, path, &[query, &paged].concat());
            let read: Option<Vec<T>> = self.0.find(url.as_str()).await?;
            let read = read.unwrap_or_default();
            let full = read.len() == PER_PAGE.1;
            items.extend(read);
            if !full {
                break;
            }
        }
        Ok(items)
    }

    /// Checks that the token is of the user `login`, whose repositories no other token reaches.
    pub(crate) async fn is_of(&self, login: &str) -> Result<()> {
        let user: Option<Account> = self.find(&["user"]).await?;
        if user.is_some_and(|user| user.login.eq_ignore_ascii_case(login)) {
            return Ok(());
        }
        let refused = format!("the token is not of the user `{login}`");
        Err(Error::Reject(refused))
    }

    pub(crate) async fn write(
        &self,
        permit: &Permit,
        method: Method,
        path: &[&str],
        body: Option<&Map<String, Value>>,
    ) -> Result<()> {
        let body = body.map(|fields| Value::Object(fields.clone()));
        let url = url(API, path, &[]);
        self.0
            .write(permit, method, url.as_str(), body.as_ref())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;

    #[test]
    fn a_token_that_reads_no_variables_is_told_the_permission_and_the_repository() {
        let answer = Answer {
            host: "api.github.com".to_owned(),
            status: StatusCode::FORBIDDEN,
            headers: http::HeaderMap::new(),
            body: r#"{"message":"Resource not accessible by personal access token"}"#.into(),
        };
        let error = answer.success(reason).expect_err("it is forbidden");
        let why = "the variable `LOCKET` of `site`: api.github.com answered 403: Resource not accessible \
                   by personal access token; the token needs the permission `Variables`, to read and write";
        assert_eq!(unmarked("site", &error), Error::Retry(why.to_owned()));
    }

    #[test]
    fn a_rate_limit_is_read_by_its_headers_and_a_visibility_set_before_by_its_message() {
        let means = |status, header: Option<(HeaderName, u64)>, message: &str| {
            let headers = header.map(|(name, value)| (name, HeaderValue::from(value)));
            let answer = Answer {
                host: "api.github.com".to_owned(),
                status,
                headers: headers.into_iter().collect(),
                body: Bytes::from(serde_json::json!({ "message": message }).to_string()),
            };
            reason(&answer).expect("a reason").means
        };
        let limited = |header| means(StatusCode::FORBIDDEN, header, "API rate limit exceeded");
        let remaining = |left| (HeaderName::from_static(REMAINING), left);
        assert_eq!(limited(Some(remaining(0))), Means::Refused);
        assert_eq!(limited(Some((header::RETRY_AFTER, 60))), Means::Refused);
        assert_eq!(limited(Some(remaining(4999))), Means::Failed);
        assert_eq!(limited(None), Means::Failed);
        let set = "Visibility is already private.";
        assert_eq!(
            means(StatusCode::UNPROCESSABLE_ENTITY, None, set),
            Means::Done
        );
    }
}
