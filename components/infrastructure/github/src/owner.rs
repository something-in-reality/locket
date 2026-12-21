//! An owner as an account, accessed for the duration of one request: its organization, its
//! members and its repositories.

use http::Method;
use infrastructure::Found;
use infrastructure::account::{Thing, changed};
use locket::schema;
use locket::schema::provider::Resource;
use serde_json::{Value, json};
use url::Url;

use crate::account::{self, Edit, Kind, Settings};
use crate::client::{Client, url};
use crate::error::{Error, Result};
use crate::wire;

/// An owner for the duration of one request: the client, the owner's login, and its settings.
#[derive(Debug)]
pub(crate) struct Owner {
    client: Client,
    login: String,
    settings: Settings,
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
        let owner = self.client.find(&url(&["users", login], &[])).await?;
        owner.ok_or_else(|| Error::NoOwner(login.clone()))
    }

    /// Returns the URL of the organization's `path`.
    fn organization(&self, path: &[&str], query: &[(&str, &str)]) -> Url {
        let path: Vec<&str> = ["orgs", self.login.as_str()]
            .into_iter()
            .chain(path.iter().copied())
            .collect();
        url(&path, query)
    }

    /// Returns the URL of the owner's repository `name`.
    fn repository(&self, name: &str) -> Url {
        url(&["repos", &self.login, name], &[])
    }

    /// Returns the members of the organization, listed by role. Each member in `configured` that is
    /// missing from those lists but has a pending invitation is included with the role of the
    /// invitation.
    async fn members(&self, configured: &[Thing<Kind>]) -> Result<Vec<(String, account::Role)>> {
        let mut members = Vec::new();
        for role in [account::Role::Admin, account::Role::Member] {
            let route = self.organization(&["members"], &[("role", role.as_str())]);
            let users: Vec<wire::User> = self.client.list(&route).await?;
            members.extend(users.into_iter().map(|user| (user.login, role)));
        }
        let listed = |name: &str| (members.iter()).any(|(user, _)| user.eq_ignore_ascii_case(name));
        let unlisted: Vec<&str> = (configured.iter())
            .filter(|thing| thing.kind == Kind::Member && !listed(&thing.name))
            .map(|thing| thing.name.as_str())
            .collect();
        for user in unlisted {
            let route = self.organization(&["memberships", user], &[]);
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
            let route = self.organization(&["repos"], &[("type", "all")]);
            return self.client.list(&route).await;
        }
        let token: wire::User = self
            .client
            .call(Method::GET, &url(&["user"], &[]), None)
            .await?;
        if !token.login.eq_ignore_ascii_case(login) {
            return Err(Error::Foreign {
                token: token.login,
                owner: login.clone(),
            });
        }
        let route = url(&["user", "repos"], &[("affiliation", "owner")]);
        self.client.list(&route).await
    }

    /// Returns the owner's current contents of the tables that its settings declare.
    ///
    /// # Errors
    ///
    /// [`Error::User`] if the settings declare organization tables for a user.
    async fn read(&self, configured: &[Thing<Kind>]) -> Result<account::Contents> {
        let owner = self.owner().await?;
        if self.settings.is_organization() && !owner.is_organization() {
            return Err(Error::User(self.login.clone()));
        }
        let mut contents = account::Contents::default();
        if configured
            .iter()
            .any(|thing| thing.kind == Kind::Organization)
        {
            let route = self.organization(&[], &[]);
            let organization: wire::Organization =
                self.client.call(Method::GET, &route, None).await?;
            contents.organization = Some(organization.state());
        }
        let tables = self.settings.tables();
        if tables.members {
            contents.members = self.members(configured).await?;
        }
        if tables.repositories {
            let repositories = self.repositories(&owner).await?;
            contents.repositories = (repositories.iter())
                .map(|repository| (repository.name.clone(), repository.state()))
                .collect();
        }
        Ok(contents)
    }

    /// Sends each of [`account::edits`] of `fields` to the repository `name`, in order.
    async fn edit(&self, name: &str, fields: serde_json::Map<String, Value>) -> Result<()> {
        let route = self.repository(name);
        for edit in account::edits(fields) {
            match edit {
                Edit::Fields(fields) => self.patch(&route, Value::Object(fields)).await?,
                Edit::Visibility(visibility) => {
                    self.client.visibility(&route, &visibility).await?;
                }
            }
        }
        Ok(())
    }

    /// Sets `fields` of the object at `route`.
    async fn patch(&self, route: &Url, fields: Value) -> Result<()> {
        let _: Value = self
            .client
            .call(Method::PATCH, route, Some(&fields))
            .await?;
        Ok(())
    }

    /// Creates or updates the thing `to`, whose current state is `from` if it exists.
    async fn make(&self, from: Option<&Thing<Kind>>, to: &Thing<Kind>) -> Result<()> {
        let none = json!({});
        let state = from.map_or(&none, |from| &from.state);
        match to.kind {
            Kind::Organization => {
                if from.is_none() {
                    return Err(Error::Lasting {
                        change: "create",
                        login: self.login.clone(),
                    });
                }
                let fields = Value::Object(changed(state, &to.state));
                self.patch(&self.organization(&[], &[]), fields).await
            }
            Kind::Member => {
                let route = self.organization(&["memberships", &to.name], &[]);
                let _: Value = self
                    .client
                    .call(Method::PUT, &route, Some(&to.state))
                    .await?;
                Ok(())
            }
            Kind::Repository => {
                if from.is_none() {
                    let route = if self.owner().await?.is_organization() {
                        self.organization(&["repos"], &[])
                    } else {
                        url(&["user", "repos"], &[])
                    };
                    let body = json!({ "name": to.name, "private": true });
                    let _: Value = self.client.call(Method::POST, &route, Some(&body)).await?;
                }
                self.edit(&to.name, changed(state, &to.state)).await
            }
        }
    }
}

/// The things an owner's settings declare: the organization, which exists as long as the owner does,
/// each member and each repository. A member or repository missing from a declared table is
/// deleted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Things;

impl infrastructure::Kind for Things {
    type Account = Owner;
    type Configured = Thing<Kind>;
    type Existing = Thing<Kind>;
    type Content = ();
    type Listed = ();

    fn resource(thing: &Thing<Kind>) -> Resource {
        thing.resource()
    }

    fn as_configured(existing: &Thing<Kind>, configured: &Thing<Kind>) -> Thing<Kind> {
        account::as_configured(existing, configured)
    }

    async fn list(
        owner: &Owner,
        configured: &[Thing<Kind>],
    ) -> schema::Result<(Vec<Found<Thing<Kind>>>, ())> {
        let contents = owner.read(configured).await?;
        let existing = account::existing(configured, owner.settings.tables(), &contents);
        Ok((existing.into_iter().map(Found::owned).collect(), ()))
    }

    async fn create(owner: &Owner, (): &(), thing: &Thing<Kind>, (): ()) -> schema::Result<()> {
        Ok(owner.make(None, thing).await?)
    }

    async fn update(
        owner: &Owner,
        (): &(),
        from: &Thing<Kind>,
        to: &Thing<Kind>,
    ) -> schema::Result<()> {
        Ok(owner.make(Some(from), to).await?)
    }

    async fn delete(owner: &Owner, (): &(), thing: &Thing<Kind>) -> schema::Result<()> {
        let route = match thing.kind {
            Kind::Member => owner.organization(&["memberships", &thing.name], &[]),
            Kind::Repository => owner.repository(&thing.name),
            Kind::Organization => {
                let lasting = Error::Lasting {
                    change: "delete",
                    login: owner.login.clone(),
                };
                return Err(lasting.into());
            }
        };
        owner.client.remove(&route).await?;
        Ok(())
    }
}
