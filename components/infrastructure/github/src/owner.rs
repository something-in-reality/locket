//! An owner as an account, accessed for the duration of one request: its organization, its
//! members and its repositories.

use http::Method;
use infrastructure::account::{resource, state};
use infrastructure::{Held, Kind};
use locket::schema;
use locket::schema::provider::Resource;
use serde_json::{Map, Value, json};

use crate::account::{self, ARCHIVED, MEMBER, ORGANIZATION, REPOSITORY, Settings, VISIBILITY};
use crate::client::Client;
use crate::error::{Error, Result};
use crate::wire;

/// An owner for the duration of one request: the client, the owner's login, and its settings.
#[derive(Debug)]
pub(crate) struct Owner {
    client: Client,
    login: String,
    settings: Settings,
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
    /// Creates the owner `login`, accessed with the token `token` and configured by `settings`.
    pub(crate) fn new(token: String, login: &str, settings: Settings) -> Owner {
        Owner {
            client: Client::new(token),
            login: login.to_owned(),
            settings,
        }
    }

    /// Returns the owner as GitHub stores it.
    ///
    /// # Errors
    ///
    /// [`Error::NoOwner`] if GitHub has no owner with the login.
    async fn owner(&self) -> Result<wire::User> {
        let login = &self.login;
        let owner = self.client.find(&format!("users/{login}")).await?;
        owner.ok_or_else(|| Error::NoOwner(login.clone()))
    }

    /// Returns the members of the organization, listed by role. Each member in `stated` that is
    /// missing from those lists but has a pending invitation is included with the role of the
    /// invitation.
    async fn members(&self, stated: &[Resource]) -> Result<Vec<(String, account::Role)>> {
        let login = &self.login;
        let mut members = Vec::new();
        for role in [account::Role::Admin, account::Role::Member] {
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

    /// Returns the repositories of the owner `owner`: those of the organization, or those owned
    /// by the token's user.
    ///
    /// # Errors
    ///
    /// [`Error::Foreign`] if the owner is a user other than the token's user.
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
            return Err(Error::Foreign {
                token: token.login,
                owner: login.clone(),
            });
        }
        self.client.list("user/repos?affiliation=owner").await
    }

    /// Returns the owner's current contents of the tables that its settings declare.
    ///
    /// # Errors
    ///
    /// [`Error::User`] if the settings declare organization tables for a user.
    async fn read(&self, stated: &[Resource]) -> Result<account::Held> {
        let owner = self.owner().await?;
        if self.settings.is_organization() && !owner.is_organization() {
            return Err(Error::User(self.login.clone()));
        }
        let mut held = account::Held::default();
        if stated.iter().any(|thing| thing.kind == ORGANIZATION) {
            let route = format!("orgs/{}", self.login);
            let organization: wire::Organization =
                self.client.call(Method::GET, &route, None).await?;
            held.organization = Some(organization.state());
        }
        let tables = self.settings.tables();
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

    /// Sets `fields` of the repository `name`, in the order GitHub requires: an unarchive, the
    /// other fields, the visibility, and finally an archive.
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

    /// Creates or updates the thing `to`, whose current state is `from` if it exists, and
    /// returns its state as GitHub stores it afterwards.
    async fn make(&self, from: Option<&Resource>, to: &Resource) -> Result<Value> {
        let login = &self.login;
        let stated = state(to)?;
        let from = from.map(state).transpose()?;
        match to.kind.as_str() {
            ORGANIZATION => {
                let from = from.ok_or_else(|| Error::Lasting {
                    change: "create",
                    login: login.clone(),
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
            kind => unreachable!("the settings configure no {kind}"),
        }
    }
}

/// The things an owner's settings declare: the organization, which exists as long as the owner does,
/// each member and each repository. A member or repository missing from a declared table is
/// deleted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Things;

impl Kind for Things {
    type Account = Owner;
    type Resource = Resource;
    type Content = ();
    type Listed = ();

    fn resource(thing: &Resource) -> Resource {
        thing.clone()
    }

    fn as_stated(held: &Resource, stated: &Resource) -> Resource {
        account::as_stated(held, stated)
    }

    async fn list(owner: &Owner, stated: &[Resource]) -> schema::Result<(Vec<Held<Resource>>, ())> {
        let held = owner.read(stated).await?;
        let holds = account::holds(stated, owner.settings.tables(), &held);
        Ok((holds.into_iter().map(Held::owned).collect(), ()))
    }

    async fn create(owner: &Owner, (): &(), thing: &Resource, (): ()) -> schema::Result<Resource> {
        let held = owner.make(None, thing).await?;
        Ok(resource(&thing.kind, &thing.name, &held))
    }

    async fn update(
        owner: &Owner,
        (): &(),
        from: &Resource,
        to: &Resource,
    ) -> schema::Result<Resource> {
        let held = owner.make(Some(from), to).await?;
        Ok(resource(&to.kind, &to.name, &held))
    }

    async fn delete(owner: &Owner, (): &(), thing: &Resource) -> schema::Result<()> {
        let route = match thing.kind.as_str() {
            MEMBER => format!("orgs/{}/memberships/{}", owner.login, thing.name),
            REPOSITORY => format!("repos/{}/{}", owner.login, thing.name),
            _ => {
                let lasting = Error::Lasting {
                    change: "delete",
                    login: owner.login.clone(),
                };
                return Err(lasting.into());
            }
        };
        let _: Value = owner.client.call(Method::DELETE, &route, None).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::changed;

    #[test]
    fn an_update_sends_only_the_fields_that_differ() {
        let from = json!({ "blog": "012.dev", "description": "old" });
        let to = json!({ "blog": "012.dev", "description": "new", "name": "Acme" });
        let fields = json!({ "description": "new", "name": "Acme" });
        assert_eq!(serde_json::Value::Object(changed(&from, &to)), fields);
    }
}
