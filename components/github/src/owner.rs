//! An owner as an account: its organization, its members and its repositories, as one request
//! reaches them.

use http::Method;
use locket::schema::provider::account::{Change, Outcome, Resource, Update};
use locket::schema::{Error, Result};
use provider::Account;
use provider::account::{as_stated, resource, state};
use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::file::{self, ARCHIVED, File, Held, MEMBER, ORGANIZATION, REPOSITORY, VISIBILITY};
use crate::wire;

/// The owner, for one request: its client, its login, and its file.
#[derive(Debug)]
pub(crate) struct Owner {
    client: Client,
    login: String,
    file: File,
}

/// Returns the fields of `to` that differ from those of `from`.
fn changed(from: &Value, to: &Value) -> Map<String, Value> {
    let Value::Object(to) = to else {
        return Map::new();
    };
    to.iter()
        .filter(|(field, value)| from.get(*field) != Some(*value))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect()
}

impl Owner {
    /// Returns the owner `login` the token `token` reaches, held to `file`.
    pub(crate) fn new(token: String, login: &str, file: File) -> Owner {
        Owner {
            client: Client::new(token),
            login: login.to_owned(),
            file,
        }
    }

    /// Returns the owner as GitHub holds it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where GitHub holds no owner of the login.
    async fn owner(&self) -> Result<wire::User> {
        let login = &self.login;
        let owner = self.client.find(&format!("users/{login}")).await?;
        owner.ok_or_else(|| Error::Reject(format!("GitHub holds no owner `{login}`")))
    }

    /// Returns the members of the organization, listed by role, and each of `stated` the lists
    /// lack whose invitation GitHub holds, as the role it was sent with.
    async fn members(&self, stated: &[Resource]) -> Result<Vec<(String, file::Role)>> {
        let login = &self.login;
        let mut members = Vec::new();
        for role in [file::Role::Admin, file::Role::Member] {
            let route = format!("orgs/{login}/members?role={}", role.as_str());
            let users: Vec<wire::User> = self.client.list(&route).await?;
            members.extend(users.into_iter().map(|user| (user.login, role)));
        }
        let listed = |name: &str| (members.iter()).any(|(user, _)| user.eq_ignore_ascii_case(name));
        let unlisted: Vec<&str> = (stated.iter())
            .filter(|thing| thing.kind == MEMBER && !listed(&thing.name))
            .map(|thing| thing.name.as_str())
            .collect();
        for user in unlisted {
            let route = format!("orgs/{login}/memberships/{user}");
            if let Some(membership) = self.client.find::<wire::Membership>(&route).await? {
                members.push((user.to_owned(), membership.role));
            }
        }
        Ok(members)
    }

    /// Returns the repositories of the owner `owner`: the organization's, or the token's
    /// user's own.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the owner is a user the token is not.
    async fn repositories(&self, owner: &wire::User) -> Result<Vec<wire::Repository>> {
        let login = &self.login;
        if owner.is_organization() {
            return self
                .client
                .list(&format!("orgs/{login}/repos?type=all"))
                .await;
        }
        let token: wire::User = self.client.call(Method::GET, "user", None).await?;
        if !token.login.eq_ignore_ascii_case(login) {
            return Err(Error::Reject(format!(
                "the token of `{}` lists no repositories of the user `{login}`",
                token.login
            )));
        }
        self.client.list("user/repos?affiliation=owner").await
    }

    /// Returns what the owner holds of the tables its file states.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the file states an organization's tables of a user.
    async fn read(&self, stated: &[Resource]) -> Result<Held> {
        let owner = self.owner().await?;
        if self.file.is_organization() && !owner.is_organization() {
            return Err(Error::Reject(format!(
                "`{}` is a user, not an organization",
                self.login
            )));
        }
        let mut held = Held::default();
        if stated.iter().any(|thing| thing.kind == ORGANIZATION) {
            let route = format!("orgs/{}", self.login);
            let organization: wire::Organization =
                self.client.call(Method::GET, &route, None).await?;
            held.organization = Some(organization.state());
        }
        let tables = self.file.tables();
        if tables.members {
            held.members = self.members(stated).await?;
        }
        if tables.repositories {
            let repositories = self.repositories(&owner).await?;
            held.repositories = (repositories.iter())
                .map(|repository| (repository.name.clone(), repository.state()))
                .collect();
        }
        Ok(held)
    }

    /// Sets `fields` of the repository `name`, in the order GitHub takes them: an unarchive,
    /// its own fields, its visibility, and last an archive.
    async fn edit(&self, name: &str, mut fields: Map<String, Value>) -> Result<()> {
        let route = format!("repos/{}/{name}", self.login);
        let archived = fields.remove(ARCHIVED);
        let visibility = fields.remove(VISIBILITY);
        if archived == Some(Value::Bool(false)) {
            self.patch(&route, json!({ ARCHIVED: false })).await?;
        }
        if !fields.is_empty() {
            self.patch(&route, Value::Object(fields)).await?;
        }
        if let Some(visibility) = visibility {
            self.client.visibility(&route, &visibility).await?;
        }
        if archived == Some(Value::Bool(true)) {
            self.patch(&route, json!({ ARCHIVED: true })).await?;
        }
        Ok(())
    }

    /// Sets `fields` of the object at `route`.
    async fn patch(&self, route: &str, fields: Value) -> Result<()> {
        let _: Value = self
            .client
            .call(Method::PATCH, route, Some(&fields))
            .await?;
        Ok(())
    }

    /// Makes the thing `to`, held as `from` where it is held, and returns its state as GitHub
    /// then holds it.
    async fn make(&self, from: Option<&Resource>, to: &Resource) -> Result<Value> {
        let login = &self.login;
        let stated = state(to)?;
        let from = from.map(state).transpose()?;
        match to.kind.as_str() {
            ORGANIZATION => {
                let from = from.ok_or_else(|| {
                    Error::Reject(format!("organization `{login}` exists with its owner"))
                })?;
                let fields = Value::Object(changed(&from, &stated));
                let route = format!("orgs/{login}");
                let answer: wire::Organization = self
                    .client
                    .call(Method::PATCH, &route, Some(&fields))
                    .await?;
                Ok(answer.state())
            }
            MEMBER => {
                let route = format!("orgs/{login}/memberships/{}", to.name);
                let answer: wire::Membership =
                    self.client.call(Method::PUT, &route, Some(&stated)).await?;
                Ok(json!({ "role": answer.role }))
            }
            REPOSITORY => {
                if from.is_none() {
                    let route = if self.owner().await?.is_organization() {
                        format!("orgs/{login}/repos")
                    } else {
                        "user/repos".to_owned()
                    };
                    let body = json!({ "name": to.name, "private": true });
                    let _: Value = self.client.call(Method::POST, &route, Some(&body)).await?;
                }
                let from = from.unwrap_or_else(|| json!({}));
                self.edit(&to.name, changed(&from, &stated)).await?;
                let route = format!("repos/{login}/{}", to.name);
                let answer: wire::Repository = self.client.call(Method::GET, &route, None).await?;
                Ok(answer.state())
            }
            kind => Err(Error::Reject(format!(
                "GitHub holds no {kind} `{}`",
                to.name
            ))),
        }
    }
}

impl Account<Resource> for Owner {
    async fn plan(&self, stated: Vec<Resource>) -> Result<Vec<Change>> {
        let held = self.read(&stated).await?;
        file::plan(stated, self.file.tables(), &held)
    }

    async fn apply(&self, change: Change) -> Result<Outcome> {
        let (from, to) = match change {
            Change::Create(to) => (None, to),
            Change::Update(Update { from, to }) => (Some(from), to),
            Change::Delete(thing) if thing.kind == MEMBER => {
                let route = format!("orgs/{}/memberships/{}", self.login, thing.name);
                let _: Value = self.client.call(Method::DELETE, &route, None).await?;
                return Ok(Outcome::Deleted);
            }
            Change::Delete(thing) if thing.kind == REPOSITORY => {
                let route = format!("repos/{}/{}", self.login, thing.name);
                let _: Value = self.client.call(Method::DELETE, &route, None).await?;
                return Ok(Outcome::Deleted);
            }
            Change::Delete(thing) => {
                return Err(Error::Reject(format!(
                    "{} `{}` is not deleted",
                    thing.kind, thing.name
                )));
            }
        };
        let held = self.make(from.as_ref(), &to).await?;
        let value = as_stated(&held, &state(&to)?);
        Ok(Outcome::Made(resource(&to.kind, &to.name, &value)))
    }
}
