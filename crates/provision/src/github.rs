//! `github`: the organizations, memberships, repositories and deploy keys of the owners an
//! account declares.
//!
//! An account is `providers/github/<account>.toml`, which names the owners its token reaches,
//! and its token is a personal access token of the user it names. GitHub says whether an owner is
//! that user or an organization. A field the declaration leaves out is GitHub's.
//!
//! ```toml
//! [owners.012-dev.organization]
//! blog = "012.dev"
//!
//! [owners.012-dev.members.something-in-reality]
//! role = "admin"
//!
//! [owners.012-dev.repository]
//! visibility = "private"
//!
//! [owners.012-dev.repositories.website]
//! description = "012.dev"
//!
//! [owners.012-dev.repositories.website.deploy-keys."deploy"]
//! key       = "ssh-ed25519 AAAA..."
//! read_only = true
//! ```
//!
//! `[repository]` holds the settings every repository of the owner shares, under each
//! repository's own. GitHub holds no free field for the cluster's id on any of these kinds.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use reqwest::Method;
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::http::{self, Call, Failure};
use crate::plan::{Fields, Listed};
use crate::record::Kind as ResourceKind;

/// GitHub's REST API.
const API: &str = "https://api.github.com/";

/// The version of GitHub's REST API every request names.
const VERSION: &str = "2022-11-28";

/// How many objects one page of a list holds.
const PER_PAGE: usize = 100;

/// The fields of an organization belmont reads: GitHub's names, as [`Organization`] holds them.
const ORGANIZATION_FIELDS: [&str; 10] = [
    "name",
    "billing_email",
    "blog",
    "description",
    "has_organization_projects",
    "has_repository_projects",
    "members_can_create_repositories",
    "members_can_create_public_repositories",
    "members_can_create_private_repositories",
    "members_can_create_internal_repositories",
];

/// The fields of a repository belmont reads: GitHub's names, as [`Repository`] holds them.
const REPOSITORY_FIELDS: [&str; 6] = [
    "description",
    "visibility",
    "has_issues",
    "has_projects",
    "has_wiki",
    "archived",
];

/// A GitHub resource, with the names its owner tells it from its siblings by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    /// An organization's settings.
    Organization {
        /// The organization's login.
        login: String,
    },
    /// A user's membership of an organization.
    Membership {
        /// The organization's login.
        organization: String,
        /// The user's login.
        user: String,
    },
    /// A repository.
    Repository {
        /// The owner's login.
        owner: String,
        /// The repository's name.
        name: String,
    },
    /// A deploy key of a repository, by its title.
    DeployKey {
        /// The owner's login.
        owner: String,
        /// The repository's name.
        repository: String,
        /// The key's title.
        title: String,
    },
}

impl Kind {
    /// Returns the kind's name: `organization`, `membership`, `repository` or `deploy_key`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Kind::Organization { .. } => "organization",
            Kind::Membership { .. } => "membership",
            Kind::Repository { .. } => "repository",
            Kind::DeployKey { .. } => "deploy_key",
        }
    }

    /// Returns the login of the owner the kind is under.
    fn owner(&self) -> &str {
        match self {
            Kind::Organization { login } => login,
            Kind::Membership { organization, .. } => organization,
            Kind::Repository { owner, .. } | Kind::DeployKey { owner, .. } => owner,
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `organization/<login>`, `membership/<organization>/<user>`,
    /// `repository/<owner>/<name>` or `deploy_key/<owner>/<repository>/<title>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Organization { login } => write!(f, "organization/{login}"),
            Kind::Membership { organization, user } => {
                write!(f, "membership/{organization}/{user}")
            }
            Kind::Repository { owner, name } => write!(f, "repository/{owner}/{name}"),
            Kind::DeployKey {
                owner,
                repository,
                title,
            } => write!(f, "deploy_key/{owner}/{repository}/{title}"),
        }
    }
}

/// Returns whether a change of `field` of a resource of `kind` needs a new resource: GitHub
/// changes none of a deploy key's fields.
pub(crate) fn replaces(kind: &Kind, field: &str) -> bool {
    matches!(kind, Kind::DeployKey { .. }) && matches!(field, "key" | "read_only")
}

/// `providers/github/<account>.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    /// The owners, by login.
    pub(crate) owners: BTreeMap<String, Owner>,
}

/// `[owners.<login>]`: a user or an organization.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    /// An organization's settings.
    organization: Option<Organization>,
    /// An organization's members, by login.
    #[serde(default)]
    members: BTreeMap<String, Member>,
    /// The settings every repository shares.
    #[serde(default)]
    repository: Repository,
    /// The repositories, by name.
    #[serde(default)]
    repositories: BTreeMap<String, RepositoryTable>,
}

/// The fields of an organization belmont sets: GitHub's names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Organization {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    billing_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blog: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_organization_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_repository_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_repositories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_public_repositories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_private_repositories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members_can_create_internal_repositories: Option<bool>,
}

/// A user's role in an organization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    /// A member.
    Member,
    /// An owner of the organization.
    Admin,
}

/// `[owners.<login>.members.<user>]`: a membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    /// The user's role.
    role: Role,
}

/// Who can see a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Visibility {
    /// Everyone.
    Public,
    /// The owner and its collaborators.
    Private,
    /// The enterprise's members.
    Internal,
}

/// The fields of a repository belmont sets: GitHub's names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repository {
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    visibility: Option<Visibility>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_issues: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_wiki: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived: Option<bool>,
}

impl Repository {
    /// Returns these settings over `shared`: each field this holds, else the field `shared`
    /// holds.
    fn over(&self, shared: &Repository) -> Repository {
        Repository {
            description: self
                .description
                .clone()
                .or_else(|| shared.description.clone()),
            visibility: self.visibility.or(shared.visibility),
            has_issues: self.has_issues.or(shared.has_issues),
            has_projects: self.has_projects.or(shared.has_projects),
            has_wiki: self.has_wiki.or(shared.has_wiki),
            archived: self.archived.or(shared.archived),
        }
    }
}

/// `[owners.<login>.repositories.<name>]`: a repository's settings beside its deploy keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RepositoryFile")]
pub(crate) struct RepositoryTable {
    /// The repository's own settings.
    settings: Repository,
    /// The deploy keys, by title.
    deploy_keys: BTreeMap<String, DeployKey>,
}

/// A repository table as written: its deploy keys, and the remaining keys, its settings.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct RepositoryFile {
    #[serde(default)]
    deploy_keys: BTreeMap<String, DeployKey>,
    #[serde(flatten)]
    settings: Map<String, Json>,
}

impl TryFrom<RepositoryFile> for RepositoryTable {
    type Error = serde_json::Error;

    fn try_from(file: RepositoryFile) -> Result<Self, Self::Error> {
        Ok(RepositoryTable {
            settings: serde_json::from_value(Json::Object(file.settings))?,
            deploy_keys: file.deploy_keys,
        })
    }
}

/// `[...deploy-keys."<title>"]`: a deploy key, in GitHub's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeployKey {
    /// The public key.
    key: String,
    /// Whether the key reads only.
    #[serde(default)]
    read_only: bool,
}

/// Returns `value`'s fields: the members of the object it serializes as.
fn fields(value: &impl Serialize) -> Fields<Json> {
    match serde_json::to_value(value) {
        Ok(Json::Object(object)) => object.into_iter().collect(),
        _ => Fields::new(),
    }
}

/// Returns the members of `object` that `names` names.
fn pick(object: &Json, names: &[&str]) -> Fields<Json> {
    names
        .iter()
        .filter_map(|name| Some((String::from(*name), object.get(*name)?.clone())))
        .collect()
}

impl Account {
    /// Returns the resources the account declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let mut resources = Vec::new();
        for (login, owner) in &self.owners {
            if let Some(organization) = &owner.organization {
                let kind = Kind::Organization {
                    login: login.clone(),
                };
                resources.push((kind, fields(organization)));
            }
            for (user, member) in &owner.members {
                let kind = Kind::Membership {
                    organization: login.clone(),
                    user: user.clone(),
                };
                resources.push((kind, fields(member)));
            }
            for (name, repository) in &owner.repositories {
                let kind = Kind::Repository {
                    owner: login.clone(),
                    name: name.clone(),
                };
                let settings = repository.settings.over(&owner.repository);
                resources.push((kind, fields(&settings)));
                for (title, key) in &repository.deploy_keys {
                    let kind = Kind::DeployKey {
                        owner: login.clone(),
                        repository: name.clone(),
                        title: title.clone(),
                    };
                    resources.push((kind, fields(key)));
                }
            }
        }
        resources
    }
}

/// An owner, as GitHub holds it.
#[derive(Debug, Deserialize)]
struct GithubOwner {
    login: String,
    r#type: String,
}

/// A user, as a list of an organization's members holds it.
#[derive(Debug, Deserialize)]
struct GithubMember {
    login: String,
}

/// An object, as far as its id.
#[derive(Debug, Deserialize)]
struct Identified {
    id: u64,
}

/// A deploy key, as GitHub holds it.
#[derive(Debug, Deserialize)]
struct GithubKey {
    id: u64,
    title: String,
    key: String,
    read_only: bool,
}

/// One account's client: its token and its owners.
#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    owners: BTreeMap<String, Owner>,
    api: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("owners", &self.owners.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Returns the message of a GitHub error body.
fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    body["message"].as_str().map(str::to_owned)
}

/// Returns `fields` as a JSON object.
fn object(fields: &Fields<Json>) -> Json {
    Json::Object(fields.clone().into_iter().collect())
}

impl Client {
    /// Returns the client of `account` with `token`.
    pub(crate) fn new(account: &Account, token: SecretString) -> Client {
        Client::at(account, token, API)
    }

    /// Returns the client of `account` against the API at `api`.
    pub(crate) fn at(account: &Account, token: SecretString, api: &str) -> Client {
        Client {
            http: http::client(),
            token,
            owners: account.owners.clone(),
            api: api.to_owned(),
        }
    }

    /// Sends `method` to `path` with `query` and `body`, and reads the answer as `T`.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Json>,
    ) -> Call<T> {
        let mut authorization = reqwest::header::HeaderValue::try_from(format!(
            "Bearer {}",
            self.token.expose_secret()
        ))
        .map_err(|_| Failure::Refused(String::from("the token is no header value")))?;
        authorization.set_sensitive(true);
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.api))
            .query(query)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("x-github-api-version", VERSION);
        if let Some(body) = body {
            request = request.json(body);
        }
        http::read(request.send().await, message).await
    }

    /// Returns every object of the list at `path` with `query`, page by page.
    async fn list<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Call<Vec<T>> {
        let mut items = Vec::new();
        for page in 1_u32.. {
            let mut paged: Vec<(&str, String)> = query
                .iter()
                .map(|(key, value)| (*key, (*value).to_owned()))
                .collect();
            paged.push(("per_page", PER_PAGE.to_string()));
            paged.push(("page", page.to_string()));
            let found: Vec<T> = self.call(Method::GET, path, &paged, None).await?;
            let last = found.len() < PER_PAGE;
            items.extend(found);
            if last {
                break;
            }
        }
        Ok(items)
    }

    /// Returns the owner `login`, or `None` when GitHub holds none.
    async fn owner(&self, login: &str) -> Call<Option<GithubOwner>> {
        match self
            .call(Method::GET, &format!("users/{login}"), &[], None)
            .await
        {
            Ok(owner) => Ok(Some(owner)),
            Err(Failure::Refused(message)) if message.starts_with("404") => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    /// Returns whether the owner `login` is an organization.
    async fn is_organization(&self, login: &str) -> Call<bool> {
        let owner = self
            .owner(login)
            .await?
            .ok_or_else(|| Failure::Refused(format!("GitHub holds no owner `{login}`")))?;
        Ok(owner.r#type == "Organization")
    }

    /// Lists, for each owner the account declares or `owned` names, an organization's settings
    /// and members, the owner's repositories, and the deploy keys of each repository that
    /// declares or owns one. An owner only `owned` names that GitHub no longer holds holds
    /// nothing.
    pub(crate) async fn read<'a>(
        &self,
        owned: impl IntoIterator<Item = &'a Kind>,
    ) -> Call<Vec<Listed>> {
        let owned: Vec<&Kind> = owned.into_iter().collect();
        let mut owners: BTreeSet<&str> = self.owners.keys().map(String::as_str).collect();
        owners.extend(owned.iter().map(|kind| kind.owner()));
        let mut keyed: BTreeSet<(&str, &str)> = owned
            .iter()
            .filter_map(|kind| match kind {
                Kind::DeployKey {
                    owner, repository, ..
                } => Some((owner.as_str(), repository.as_str())),
                _ => None,
            })
            .collect();
        for (login, owner) in &self.owners {
            keyed.extend(
                owner
                    .repositories
                    .iter()
                    .filter(|(_, repository)| !repository.deploy_keys.is_empty())
                    .map(|(name, _)| (login.as_str(), name.as_str())),
            );
        }
        let mut listed = Vec::new();
        let mut user: Option<String> = None;
        for login in owners {
            let declared = self.owners.get(login);
            let Some(owner) = self.owner(login).await? else {
                if declared.is_some() {
                    return Err(Failure::Refused(format!("GitHub holds no owner `{login}`")));
                }
                continue;
            };
            let repositories: Vec<Json> = if owner.r#type == "Organization" {
                let organization: Json = self
                    .call(Method::GET, &format!("orgs/{login}"), &[], None)
                    .await?;
                listed.push(Listed {
                    kind: ResourceKind::Github(Kind::Organization {
                        login: login.to_owned(),
                    }),
                    id: organization["id"].to_string(),
                    fields: pick(&organization, &ORGANIZATION_FIELDS),
                    marked: false,
                });
                let path = format!("orgs/{login}/members");
                for role in ["admin", "member"] {
                    let members: Vec<GithubMember> = self.list(&path, &[("role", role)]).await?;
                    listed.extend(members.into_iter().map(|member| Listed {
                        id: format!("{login}/{}", member.login),
                        kind: ResourceKind::Github(Kind::Membership {
                            organization: login.to_owned(),
                            user: member.login,
                        }),
                        fields: Fields::from([(String::from("role"), Json::from(role))]),
                        marked: false,
                    }));
                }
                self.list(&format!("orgs/{login}/repos"), &[("type", "all")])
                    .await?
            } else {
                if declared
                    .is_some_and(|owner| owner.organization.is_some() || !owner.members.is_empty())
                {
                    return Err(Failure::Refused(format!(
                        "`{login}` is a user, and settings and members are an organization's"
                    )));
                }
                if user.is_none() {
                    let token: GithubOwner = self.call(Method::GET, "user", &[], None).await?;
                    user = Some(token.login);
                }
                if user.as_deref() != Some(owner.login.as_str()) {
                    return Err(Failure::Refused(format!(
                        "the token is `{}`'s, and lists no repositories of the user `{login}`",
                        user.unwrap_or_default()
                    )));
                }
                self.list("user/repos", &[("affiliation", "owner")]).await?
            };
            for repository in repositories {
                if repository["owner"]["login"].as_str() != Some(login) {
                    continue;
                }
                let Some(name) = repository["name"].as_str() else {
                    continue;
                };
                listed.push(Listed {
                    kind: ResourceKind::Github(Kind::Repository {
                        owner: login.to_owned(),
                        name: name.to_owned(),
                    }),
                    id: repository["id"].to_string(),
                    fields: pick(&repository, &REPOSITORY_FIELDS),
                    marked: false,
                });
                if !keyed.contains(&(login, name)) {
                    continue;
                }
                let keys: Vec<GithubKey> = self
                    .list(&format!("repos/{login}/{name}/keys"), &[])
                    .await?;
                listed.extend(keys.into_iter().map(|key| Listed {
                    kind: ResourceKind::Github(Kind::DeployKey {
                        owner: login.to_owned(),
                        repository: name.to_owned(),
                        title: key.title,
                    }),
                    id: key.id.to_string(),
                    fields: Fields::from([
                        (String::from("key"), Json::from(key.key)),
                        (String::from("read_only"), Json::from(key.read_only)),
                    ]),
                    marked: false,
                }));
            }
        }
        Ok(listed)
    }

    /// Creates `kind` with `fields` and returns its id. A repository is created private, then
    /// given its declared fields.
    pub(crate) async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<String> {
        match kind {
            Kind::Organization { .. } => Err(Failure::Refused(String::from(
                "GitHub creates no organization on request",
            ))),
            Kind::Membership { .. } => self.update(kind, "", fields).await,
            Kind::Repository { owner, name } => {
                let path = if self.is_organization(owner).await? {
                    format!("orgs/{owner}/repos")
                } else {
                    String::from("user/repos")
                };
                let body = json!({ "name": name, "private": true });
                let created: Identified = self.call(Method::POST, &path, &[], Some(&body)).await?;
                let id = created.id.to_string();
                if fields.is_empty() {
                    return Ok(id);
                }
                self.update(kind, &id, fields).await
            }
            Kind::DeployKey {
                owner,
                repository,
                title,
            } => {
                let mut body = object(fields);
                body["title"] = Json::from(title.clone());
                let path = format!("repos/{owner}/{repository}/keys");
                let created: Identified = self.call(Method::POST, &path, &[], Some(&body)).await?;
                Ok(created.id.to_string())
            }
        }
    }

    /// Sets `fields` of `kind`, held as `id`, and returns its id.
    pub(crate) async fn update(
        &self,
        kind: &Kind,
        id: &str,
        fields: &Fields<Json>,
    ) -> Call<String> {
        let body = object(fields);
        match kind {
            Kind::Organization { login } => {
                let path = format!("orgs/{login}");
                let _: Json = self.call(Method::PATCH, &path, &[], Some(&body)).await?;
                Ok(id.to_owned())
            }
            Kind::Membership { organization, user } => {
                let path = format!("orgs/{organization}/memberships/{user}");
                let _: Json = self.call(Method::PUT, &path, &[], Some(&body)).await?;
                Ok(format!("{organization}/{user}"))
            }
            Kind::Repository { owner, name } => {
                let path = format!("repos/{owner}/{name}");
                let _: Json = self.call(Method::PATCH, &path, &[], Some(&body)).await?;
                Ok(id.to_owned())
            }
            Kind::DeployKey { .. } => Err(Failure::Refused(String::from(
                "GitHub changes no field of a deploy key",
            ))),
        }
    }

    /// Deletes `kind`, held as `id`.
    pub(crate) async fn delete(&self, kind: &Kind, id: &str) -> Call<String> {
        let path = match kind {
            Kind::Organization { .. } => {
                return Err(Failure::Refused(String::from(
                    "belmont deletes no organization",
                )));
            }
            Kind::Membership { organization, user } => {
                format!("orgs/{organization}/memberships/{user}")
            }
            Kind::Repository { owner, name } => format!("repos/{owner}/{name}"),
            Kind::DeployKey {
                owner, repository, ..
            } => format!("repos/{owner}/{repository}/keys/{id}"),
        };
        let _: Json = self.call(Method::DELETE, &path, &[], None).await?;
        Ok(id.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::Account;

    #[test]
    fn an_owner_declares_its_settings_members_repositories_and_keys() {
        let account: Account = toml::from_str(
            r#"
            [owners.012-dev.organization]
            blog = "012.dev"

            [owners.012-dev.members.someone]
            role = "admin"

            [owners.012-dev.repository]
            visibility = "private"
            has_wiki = false

            [owners.012-dev.repositories.website]
            description = "012.dev"
            has_wiki = true

            [owners.012-dev.repositories.website.deploy-keys."deploy"]
            key = "ssh-ed25519 AAAA"
            read_only = true
            "#,
        )
        .expect("an account");
        let lines: Vec<String> = account
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"organization/012-dev {"blog":"012.dev"}"#,
                r#"membership/012-dev/someone {"role":"admin"}"#,
                r#"repository/012-dev/website {"description":"012.dev","has_wiki":true,"visibility":"private"}"#,
                r#"deploy_key/012-dev/website/deploy {"key":"ssh-ed25519 AAAA","read_only":true}"#,
            ]
        );
    }

    #[test]
    fn a_field_github_does_not_take_is_refused() {
        for text in [
            "[owners.a.repositories.notes]\nhas_discussions = false",
            "[owners.a.repository]\nallow_merge_commit = true",
            "[owners.a.organization]\nweb_commit_signoff_required = false",
            "[owners.a.members.b]\nrole = \"owner\"",
            "[owners.a.actions]\nenabled = true",
            "[owners.a.repositories.notes.deploy-keys.k]\nkey = \"x\"\ncomment = \"y\"",
        ] {
            assert!(toml::from_str::<Account>(text).is_err(), "{text}");
        }
    }
}
