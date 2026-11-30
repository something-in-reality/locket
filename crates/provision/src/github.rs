//! `github`: the organizations, memberships, repositories and deploy keys of an owner.
//!
//! An account is an owner, a user or an organization, `providers/github/<login>/`. Its
//! `default.toml` holds the organization's settings, its members and the settings every
//! repository of the owner shares; each other `<name>.toml` is the repository `<name>`, its own
//! settings over the shared ones, and its deploy keys. The provider's token,
//! `providers/github/token.secret`, is a personal access token that reaches every owner; GitHub
//! says whether an owner is the token's user or an organization. A field the declaration leaves
//! out is GitHub's.
//!
//! ```toml
//! # providers/github/012-dev/default.toml
//! [organization]
//! blog = "012.dev"
//!
//! [members.something-in-reality]
//! role = "admin"
//!
//! [repository]
//! visibility = "private"
//!
//! # providers/github/012-dev/website.toml
//! description = "012.dev"
//!
//! [deploy-keys."deploy"]
//! key       = "ssh-ed25519 AAAA..."
//! read_only = true
//! ```
//!
//! GitHub holds no free field for the cluster's id on any of these kinds.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use ::http::header::{ACCEPT, USER_AGENT};
use octocrab::service::middleware::retry::RetryConfig;
use octocrab::{Octocrab, Page};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::http::{Call, Failure};
use crate::kind::{Effects, Exists, Info, Removal, Step};
use crate::plan::{Fields, Listed};
use crate::provider::{Context, Done, Provider};
use crate::record::Kind as ResourceKind;

/// GitHub's REST API.
const API: &str = "https://api.github.com/";

/// How long one request has to connect.
const CONNECT: Duration = Duration::from_secs(15);

/// How long one request has to be answered.
const REQUEST: Duration = Duration::from_secs(60);

/// The `User-Agent` every request names, which GitHub requires.
const AGENT: &str = concat!("belmont/", env!("CARGO_PKG_VERSION"));

/// How many times a visibility change is asked while GitHub finishes another operation on the
/// repository, and how long it waits between asks.
const VISIBILITY_ATTEMPTS: u32 = 5;
const VISIBILITY_DELAY: Duration = Duration::from_secs(1);

/// The string fields of an organization belmont reads: GitHub's names. A field GitHub holds as
/// `null` is held as `""`.
const ORGANIZATION_STRINGS: [&str; 4] = ["name", "billing_email", "blog", "description"];

/// The flag fields of an organization belmont reads: GitHub's names. A flag GitHub holds as
/// `null` is held as `false`.
const ORGANIZATION_FLAGS: [&str; 5] = [
    "has_organization_projects",
    "has_repository_projects",
    "members_can_create_repositories",
    "members_can_create_public_repositories",
    "members_can_create_private_repositories",
];

/// The organization field GitHub takes of an enterprise plan only.
const INTERNAL: &str = "members_can_create_internal_repositories";

/// The fields of a repository belmont reads: GitHub's names, as [`Repository`] holds them.
const REPOSITORY_FIELDS: [&str; 6] = [
    "description",
    "visibility",
    "has_issues",
    "has_projects",
    "has_wiki",
    "archived",
];

/// The fields only a repository's creation takes.
const CREATE_ONLY: [&str; 3] = ["auto_init", "license_template", "gitignore_template"];

/// Each merge strategy's switch and its commit title and message fields. The title and message
/// are sent unless the switch is declared `false`; GitHub's switches default to `true`.
const STRATEGIES: [(&str, [&str; 2]); 2] = [
    (
        "allow_merge_commit",
        ["merge_commit_title", "merge_commit_message"],
    ),
    (
        "allow_squash_merge",
        ["squash_merge_commit_title", "squash_merge_commit_message"],
    ),
];

/// A GitHub resource, with the names its owner tells it from its siblings by.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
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
    /// Returns whether `held`, the value of `field` GitHub holds, agrees with `declared`: a
    /// deploy key by its type and base64, an organization's internal-repositories flag that its
    /// plan does not hold, and any other value by equality.
    pub(crate) fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (self, held) {
            (Kind::DeployKey { .. }, Some(Json::String(held))) if field == "key" => {
                match declared.as_str().and_then(key_tokens) {
                    Some(declared) => key_tokens(held) == Some(declared),
                    None => declared.as_str() == Some(held.as_str()),
                }
            }
            (Kind::Organization { .. }, None) => field == INTERNAL,
            (_, held) => held == Some(declared),
        }
    }

    /// Returns what the plan and the pass know of the kind. An organization exists with its
    /// owner; a repository is archived, never deleted; GitHub changes none of a deploy key's
    /// fields.
    pub(crate) fn info(&self) -> &'static Info {
        const ORGANIZATION: Info = Info {
            exists: Exists::WithParent,
            ..Info::new(Step::Organization)
        };
        const MEMBERSHIP: Info = Info::new(Step::Membership);
        const REPOSITORY: Info = Info {
            exists: Exists::OnRequest(Removal::Archive),
            effects: Effects {
                remove: "archives the repository, then ends the cluster's ownership of it",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Repository)
        };
        const DEPLOY_KEY: Info = Info {
            replaced_by: &["key", "read_only"],
            ..Info::new(Step::DeployKey)
        };
        match self {
            Kind::Organization { .. } => &ORGANIZATION,
            Kind::Membership { .. } => &MEMBERSHIP,
            Kind::Repository { .. } => &REPOSITORY,
            Kind::DeployKey { .. } => &DEPLOY_KEY,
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

/// An owner: the organization, members and repositories its directory declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    /// The owner, by login.
    pub(crate) owners: BTreeMap<String, Owner>,
}

/// `<login>/default.toml`: a user or an organization, with the repositories of its other files.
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
    #[serde(skip)]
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

/// `[members.<user>]`: a membership.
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

/// `<login>/<name>.toml`: a repository's settings beside its deploy keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RepositoryFile")]
pub(crate) struct RepositoryTable {
    /// The repository's own settings.
    settings: Repository,
    /// The deploy keys, by title.
    deploy_keys: BTreeMap<String, DeployKey>,
}

/// A repository's file as written: its deploy keys, and the remaining keys, its settings.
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

/// `[deploy-keys."<title>"]`: a deploy key, in GitHub's fields.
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
    /// Returns the owner `login` declared by `owner`, holding `repositories`, each by name.
    pub(crate) fn new(
        login: &str,
        mut owner: Owner,
        repositories: impl IntoIterator<Item = (String, RepositoryTable)>,
    ) -> Account {
        owner.repositories.extend(repositories);
        Account {
            owners: BTreeMap::from([(login.to_owned(), owner)]),
        }
    }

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

/// Why a request did not succeed.
#[derive(Debug)]
enum Rejected {
    /// GitHub, or belmont reading GitHub's answer, declined: the status when GitHub sent one.
    Declined {
        status: Option<u16>,
        message: String,
    },
    /// No answer was read, or GitHub failed to answer.
    Unanswered(String),
}

impl Rejected {
    /// Returns the refusal of `message` that no status of GitHub's accompanies.
    fn refused(message: impl Into<String>) -> Rejected {
        Rejected::Declined {
            status: None,
            message: message.into(),
        }
    }

    /// Returns whether GitHub answered `status`.
    fn is(&self, status: u16) -> bool {
        matches!(self, Rejected::Declined { status: Some(held), .. } if *held == status)
    }

    /// Returns whether GitHub answered `status` with a message that holds `text`, in any case.
    fn says(&self, status: u16, text: &str) -> bool {
        self.is(status)
            && matches!(self, Rejected::Declined { message, .. }
                if message.to_lowercase().contains(&text.to_lowercase()))
    }
}

impl From<Rejected> for Failure {
    fn from(rejected: Rejected) -> Failure {
        match rejected {
            Rejected::Declined {
                status: Some(status),
                message,
            } => Failure::Refused(format!("{status}: {message}")),
            Rejected::Declined {
                status: None,
                message,
            } => Failure::Refused(message),
            Rejected::Unanswered(message) => Failure::Unknown(message),
        }
    }
}

impl From<octocrab::Error> for Rejected {
    /// Reads GitHub's answer of a client error as a refusal, and a server error, a rate limit, a
    /// lost connection or a body that is no JSON as no answer.
    fn from(error: octocrab::Error) -> Rejected {
        match error {
            octocrab::Error::GitHub { source, .. } => {
                let status = source.status_code.as_u16();
                if status >= 500 || status == 429 {
                    Rejected::Unanswered(format!("{status}: {}", source.message))
                } else {
                    Rejected::Declined {
                        status: Some(status),
                        message: source.message,
                    }
                }
            }
            other => Rejected::Unanswered(other.to_string()),
        }
    }
}

/// A request's result.
type Reply<T> = Result<T, Rejected>;

/// A request's method.
#[derive(Debug, Clone, Copy)]
enum Verb {
    Get,
    Post,
    Patch,
    Put,
    Delete,
}

/// One account's client: octocrab, authenticated as the provider's token, and its owner.
#[derive(Clone)]
pub(crate) struct Client {
    crab: Octocrab,
    owners: BTreeMap<String, Owner>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("github::Client")
            .field("owners", &self.owners.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Returns the id of `object`.
fn id_of(object: &Json) -> Reply<String> {
    object["id"]
        .as_u64()
        .map(|id| id.to_string())
        .ok_or_else(|| Rejected::Unanswered(String::from("the answer holds no id")))
}

/// Returns the fields of a repository belmont reads from `object`: `description` as `""` where
/// GitHub holds none, and `visibility` as `private` states it where GitHub names none.
fn repository_fields(object: &Json) -> Fields<Json> {
    let mut held = pick(object, &REPOSITORY_FIELDS);
    if object["description"].is_null() {
        held.insert(String::from("description"), Json::from(""));
    }
    if !held.contains_key("visibility")
        && let Some(private) = object["private"].as_bool()
    {
        let visibility = if private { "private" } else { "public" };
        held.insert(String::from("visibility"), Json::from(visibility));
    }
    held
}

/// Returns whether an organization's answer reports an enterprise plan.
fn is_enterprise(organization: &Json) -> bool {
    organization["plan"]["name"].as_str() == Some("enterprise")
}

/// Returns the fields of an organization belmont reads from `organization`, with `null` held as
/// `""` and `false`. The internal-repositories flag exists on an enterprise plan only, and off
/// it is not held.
fn organization_fields(organization: &Json) -> Fields<Json> {
    let mut held = Fields::new();
    for name in ORGANIZATION_STRINGS {
        let value = organization[name].as_str().unwrap_or_default();
        held.insert(String::from(name), Json::from(value));
    }
    for name in ORGANIZATION_FLAGS {
        let value = organization[name].as_bool().unwrap_or_default();
        held.insert(String::from(name), Json::from(value));
    }
    if is_enterprise(organization) {
        let internal = organization[INTERNAL].as_bool().unwrap_or_default();
        held.insert(String::from(INTERNAL), Json::from(internal));
    }
    held
}

/// Returns a key's type and base64, which identify it: its comment and the whitespace around
/// the tokens are not part of the key.
fn key_tokens(key: &str) -> Option<(&str, &str)> {
    let mut tokens = key.split_whitespace();
    Some((tokens.next()?, tokens.next()?))
}

/// What a repository's edit asks of GitHub, split by the call each field needs.
#[derive(Debug, Default, PartialEq)]
struct Edit {
    /// The fields of the repository's own `PATCH`.
    settings: Map<String, Json>,
    /// The topics, a list of names, which `PUT .../topics` replaces.
    topics: Option<Json>,
    /// Whether Dependabot alerts are on.
    alerts: Option<bool>,
    /// The visibility and `allow_forking`, which GitHub takes of a repository that is private
    /// or internal: a second `PATCH`, after the other fields.
    visibility: Option<(String, Option<bool>)>,
    /// Whether the repository is archived, set last: an archived repository takes no edit.
    archived: Option<bool>,
}

impl Edit {
    /// Returns the edit that sets `fields`: `visibility` over `private`, a strategy's title and
    /// message only while the strategy is allowed, and `allow_forking` only of a repository
    /// that is not public.
    fn of(fields: &Fields<Json>) -> Edit {
        let mut settings: Map<String, Json> = fields.clone().into_iter().collect();
        for name in CREATE_ONLY {
            settings.remove(name);
        }
        let archived = settings
            .remove("archived")
            .and_then(|value| value.as_bool());
        let topics = settings.remove("topics");
        let alerts = settings
            .remove("vulnerability_alerts")
            .and_then(|value| value.as_bool());
        let private = settings.remove("private").and_then(|value| value.as_bool());
        let visibility = settings
            .remove("visibility")
            .and_then(|value| value.as_str().map(str::to_owned))
            .or(private.map(|private| String::from(if private { "private" } else { "public" })));
        for (switch, texts) in STRATEGIES {
            if settings.get(switch).and_then(Json::as_bool) == Some(false) {
                for text in texts {
                    settings.remove(text);
                }
            }
        }
        let visibility = visibility.map(|visibility| {
            let forking = settings
                .remove("allow_forking")
                .and_then(|value| value.as_bool())
                .filter(|_| visibility != "public");
            (visibility, forking)
        });
        Edit {
            settings,
            topics,
            alerts,
            visibility,
            archived,
        }
    }
}

impl Client {
    /// Returns the client of `account` with `token`.
    pub(crate) fn new(account: &Account, token: SecretString) -> Client {
        Client::at(account, token, API)
    }

    /// Returns the client of `account` against the API at `api`. Requests are not retried: an
    /// unanswered request is the pass's to record, and not the client's to repeat.
    pub(crate) fn at(account: &Account, token: SecretString, api: &str) -> Client {
        let crab = Octocrab::builder()
            .base_uri(api)
            .expect("an API address is a URI")
            .personal_token(token)
            .add_header(USER_AGENT, String::from(AGENT))
            .add_header(ACCEPT, String::from("application/vnd.github+json"))
            .add_retry_config(RetryConfig::None)
            .set_connect_timeout(Some(CONNECT))
            .set_read_timeout(Some(REQUEST))
            .set_write_timeout(Some(REQUEST))
            .build()
            .expect("a client of a rustls connector with the Mozilla roots builds");
        Client {
            crab,
            owners: account.owners.clone(),
        }
    }

    /// Sends `verb` to `route` with `body`, and returns the answer's JSON: `null` for an empty
    /// body.
    async fn send(&self, verb: Verb, route: &str, body: Option<&Json>) -> Reply<Json> {
        let uri = format!("/{route}");
        let response = match verb {
            Verb::Get => self.crab._get(uri).await,
            Verb::Post => self.crab._post(uri, body).await,
            Verb::Patch => self.crab._patch(uri, body).await,
            Verb::Put => self.crab._put(uri, body).await,
            Verb::Delete => self.crab._delete(uri, body).await,
        }?;
        let response = octocrab::map_github_error(response).await?;
        let text = self.crab.body_to_string(response).await?;
        if text.trim().is_empty() {
            return Ok(Json::Null);
        }
        serde_json::from_str(&text)
            .map_err(|error| Rejected::Unanswered(format!("reading the answer: {error}")))
    }

    /// Returns the object at `route`, or `None` when GitHub holds none.
    async fn find(&self, route: &str) -> Reply<Option<Json>> {
        match self.send(Verb::Get, route, None).await {
            Ok(object) => Ok(Some(object)),
            Err(rejected) if rejected.is(404) => Ok(None),
            Err(rejected) => Err(rejected),
        }
    }

    /// Returns every object of the list at `route`, following its `Link` header page by page.
    async fn list(&self, route: &str) -> Reply<Vec<Json>> {
        let joint = if route.contains('?') { '&' } else { '?' };
        let first: Page<Json> = self
            .crab
            .get(format!("/{route}{joint}per_page=100"), None::<&()>)
            .await?;
        Ok(self.crab.all_pages(first).await?)
    }

    /// Returns the owner `login`, or `None` when GitHub holds none.
    async fn owner(&self, login: &str) -> Reply<Option<GithubOwner>> {
        let Some(owner) = self.find(&format!("users/{login}")).await? else {
            return Ok(None);
        };
        serde_json::from_value(owner)
            .map(Some)
            .map_err(|error| Rejected::Unanswered(format!("reading the owner: {error}")))
    }

    /// Returns whether the owner `login` is an organization.
    async fn is_organization(&self, login: &str) -> Reply<bool> {
        let owner = self
            .owner(login)
            .await?
            .ok_or_else(|| Rejected::refused(format!("GitHub holds no owner `{login}`")))?;
        Ok(owner.r#type == "Organization")
    }

    /// Returns the members of the organization `login`, listed by role, and those declared or
    /// owned that the lists lack: an invitation not yet accepted is a membership, held as the
    /// role it was sent with. A user is named as the declaration or the record spells it, in
    /// whatever case GitHub lists it.
    async fn members(&self, login: &str, owned: &[&Kind]) -> Reply<Vec<Listed>> {
        let mut known: BTreeMap<String, &str> = BTreeMap::new();
        if let Some(owner) = self.owners.get(login) {
            known.extend(
                owner
                    .members
                    .keys()
                    .map(|user| (user.to_lowercase(), user.as_str())),
            );
        }
        for kind in owned {
            if let Kind::Membership { organization, user } = kind
                && organization == login
            {
                known.entry(user.to_lowercase()).or_insert(user.as_str());
            }
        }
        let listed = |user: &str, role: &Json| Listed {
            kind: ResourceKind::Github(Kind::Membership {
                organization: login.to_owned(),
                user: user.to_owned(),
            }),
            id: format!("{login}/{user}"),
            fields: Fields::from([(String::from("role"), role.clone())]),
            marked: false,
        };
        let mut members = Vec::new();
        let mut seen = BTreeSet::new();
        for role in ["admin", "member"] {
            let route = format!("orgs/{login}/members?role={role}");
            for member in self.list(&route).await? {
                let Some(user) = member["login"].as_str() else {
                    continue;
                };
                let lower = user.to_lowercase();
                let spelled = known.get(&lower).copied().unwrap_or(user);
                members.push(listed(spelled, &json!(role)));
                seen.insert(lower);
            }
        }
        for (lower, user) in known {
            if seen.contains(&lower) {
                continue;
            }
            let route = format!("orgs/{login}/memberships/{user}");
            if let Some(membership) = self.find(&route).await? {
                members.push(listed(user, &membership["role"]));
            }
        }
        Ok(members)
    }

    /// Returns the deploy keys of the repository `owner/name`.
    async fn keys(&self, owner: &str, name: &str) -> Reply<Vec<Listed>> {
        let mut keys = Vec::new();
        for key in self.list(&format!("repos/{owner}/{name}/keys")).await? {
            let (Some(title), Some(held)) = (key["title"].as_str(), key["key"].as_str()) else {
                continue;
            };
            let text = match key_tokens(held) {
                Some((kind, data)) => format!("{kind} {data}"),
                None => held.trim().to_owned(),
            };
            keys.push(Listed {
                kind: ResourceKind::Github(Kind::DeployKey {
                    owner: owner.to_owned(),
                    repository: name.to_owned(),
                    title: title.to_owned(),
                }),
                id: id_of(&key)?,
                fields: Fields::from([
                    (String::from("key"), Json::from(text)),
                    (
                        String::from("read_only"),
                        Json::from(key["read_only"].as_bool().unwrap_or_default()),
                    ),
                ]),
                marked: false,
            });
        }
        Ok(keys)
    }

    /// Returns what the account holds: see [`Provider::read`].
    async fn listing(&self, owned: &[&Kind]) -> Reply<Vec<Listed>> {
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
                    return Err(Rejected::refused(format!(
                        "GitHub holds no owner `{login}`"
                    )));
                }
                continue;
            };
            let repositories = if owner.r#type == "Organization" {
                let organization = self.send(Verb::Get, &format!("orgs/{login}"), None).await?;
                listed.push(Listed {
                    kind: ResourceKind::Github(Kind::Organization {
                        login: login.to_owned(),
                    }),
                    id: id_of(&organization)?,
                    fields: organization_fields(&organization),
                    marked: false,
                });
                listed.extend(self.members(login, owned).await?);
                self.list(&format!("orgs/{login}/repos?type=all")).await?
            } else {
                if declared
                    .is_some_and(|owner| owner.organization.is_some() || !owner.members.is_empty())
                {
                    return Err(Rejected::refused(format!(
                        "`{login}` is a user, and settings and members are an organization's"
                    )));
                }
                if user.is_none() {
                    let token = self.send(Verb::Get, "user", None).await?;
                    user = Some(token["login"].as_str().unwrap_or_default().to_owned());
                }
                if user.as_deref() != Some(owner.login.as_str()) {
                    return Err(Rejected::refused(format!(
                        "the token is `{}`'s, and lists no repositories of the user `{login}`",
                        user.unwrap_or_default()
                    )));
                }
                self.list("user/repos?affiliation=owner").await?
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
                    id: id_of(&repository)?,
                    fields: repository_fields(&repository),
                    marked: false,
                });
                if keyed.contains(&(login, name)) {
                    listed.extend(self.keys(login, name).await?);
                }
            }
        }
        Ok(listed)
    }

    /// Returns whether the repository `owner/name` is archived.
    async fn archived(&self, owner: &str, name: &str) -> Reply<bool> {
        let repository = self
            .send(Verb::Get, &format!("repos/{owner}/{name}"), None)
            .await?;
        Ok(repository["archived"].as_bool().unwrap_or_default())
    }

    /// Sets the visibility of the repository at `path`, with `forking` where it is given.
    /// GitHub answers a visibility already held as an unprocessable entity, which is success
    /// with `allow_forking` set alone, and another operation still running with the same status,
    /// which is asked again after a pause.
    async fn visibility(&self, path: &str, visibility: &str, forking: Option<bool>) -> Reply<()> {
        let mut body = json!({ "visibility": visibility });
        if let Some(forking) = forking {
            body["allow_forking"] = Json::from(forking);
        }
        let mut attempt = 1;
        loop {
            match self.send(Verb::Patch, path, Some(&body)).await {
                Ok(_) => return Ok(()),
                Err(rejected)
                    if rejected.says(422, &format!("Visibility is already {visibility}")) =>
                {
                    if let Some(forking) = forking {
                        let body = json!({ "allow_forking": forking });
                        self.send(Verb::Patch, path, Some(&body)).await?;
                    }
                    return Ok(());
                }
                Err(rejected)
                    if attempt < VISIBILITY_ATTEMPTS
                        && rejected
                            .says(422, "previous repository operation is still in progress") =>
                {
                    attempt += 1;
                    tokio::time::sleep(VISIBILITY_DELAY).await;
                }
                Err(rejected) => return Err(rejected),
            }
        }
    }

    /// Sets the fields of the repository `owner/name`, in the order GitHub takes them: an
    /// unarchive, the repository's own fields, its topics, Dependabot alerts, its visibility,
    /// and last an archive.
    async fn edit(&self, owner: &str, name: &str, fields: &Fields<Json>) -> Reply<()> {
        let edit = Edit::of(fields);
        let path = format!("repos/{owner}/{name}");
        if edit.archived == Some(false) {
            let body = json!({ "archived": false });
            self.send(Verb::Patch, &path, Some(&body)).await?;
        }
        if !edit.settings.is_empty() {
            let body = Json::Object(edit.settings);
            self.send(Verb::Patch, &path, Some(&body)).await?;
        }
        if let Some(names) = edit.topics {
            let body = json!({ "names": names });
            self.send(Verb::Put, &format!("{path}/topics"), Some(&body))
                .await?;
        }
        if let Some(alerts) = edit.alerts {
            let verb = if alerts { Verb::Put } else { Verb::Delete };
            self.send(verb, &format!("{path}/vulnerability-alerts"), None)
                .await?;
        }
        if let Some((visibility, forking)) = edit.visibility {
            self.visibility(&path, &visibility, forking).await?;
        }
        if edit.archived == Some(true) {
            let body = json!({ "archived": true });
            self.send(Verb::Patch, &path, Some(&body)).await?;
        }
        Ok(())
    }

    /// Creates the repository `owner/name`, private, in the organization or as the token's
    /// user; sets its topics; then sets the remaining fields as an edit does.
    async fn create_repository(
        &self,
        owner: &str,
        name: &str,
        fields: &Fields<Json>,
    ) -> Reply<String> {
        let route = if self.is_organization(owner).await? {
            format!("orgs/{owner}/repos")
        } else {
            String::from("user/repos")
        };
        let mut body = json!({ "name": name, "private": true });
        for field in CREATE_ONLY {
            if let Some(value) = fields.get(field) {
                body[field] = value.clone();
            }
        }
        let created = self.send(Verb::Post, &route, Some(&body)).await?;
        let id = id_of(&created)?;
        let mut rest = fields.clone();
        if let Some(names) = rest.remove("topics")
            && names.as_array().is_some_and(|names| !names.is_empty())
        {
            let body = json!({ "names": names });
            self.send(
                Verb::Put,
                &format!("repos/{owner}/{name}/topics"),
                Some(&body),
            )
            .await?;
        }
        self.edit(owner, name, &rest).await?;
        Ok(id)
    }

    /// Sets `fields` of `kind`, held as `id`, and returns its id.
    async fn change(&self, kind: &Kind, id: &str, fields: &Fields<Json>) -> Reply<String> {
        match kind {
            Kind::Organization { login } => {
                let mut settings: Map<String, Json> = fields.clone().into_iter().collect();
                if settings.contains_key(INTERNAL) {
                    let organization = self.send(Verb::Get, &format!("orgs/{login}"), None).await?;
                    if !is_enterprise(&organization) {
                        settings.remove(INTERNAL);
                    }
                }
                if !settings.is_empty() {
                    let body = Json::Object(settings);
                    self.send(Verb::Patch, &format!("orgs/{login}"), Some(&body))
                        .await?;
                }
                Ok(id.to_owned())
            }
            Kind::Membership { organization, user } => {
                let body = Json::Object(fields.clone().into_iter().collect());
                let route = format!("orgs/{organization}/memberships/{user}");
                self.send(Verb::Put, &route, Some(&body)).await?;
                Ok(format!("{organization}/{user}"))
            }
            Kind::Repository { owner, name } => {
                if !fields.contains_key("archived") && self.archived(owner, name).await? {
                    return Ok(id.to_owned());
                }
                self.edit(owner, name, fields).await?;
                Ok(id.to_owned())
            }
            Kind::DeployKey { .. } => {
                Err(Rejected::refused("GitHub changes no field of a deploy key"))
            }
        }
    }
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::Github(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists, for each owner the account declares or `owned` names, an organization's settings
    /// and members, the owner's repositories, and the deploy keys of each repository that
    /// declares or owns one. An owner only `owned` names that GitHub no longer holds holds
    /// nothing.
    async fn read(&self, owned: &[&Kind]) -> Call<Vec<Listed>> {
        Ok(self.listing(owned).await?)
    }

    /// Creates `kind` with `fields` and returns its id. A repository is created private, then
    /// given its declared fields; an organization exists with its owner and is not created.
    async fn create(&self, _: &mut Context<'_>, kind: &Kind, fields: &Fields<Json>) -> Call<Done> {
        let id = match kind {
            Kind::Organization { .. } => {
                return Err(Failure::Refused(String::from(
                    "GitHub creates no organization on request",
                )));
            }
            Kind::Membership { .. } => self.change(kind, "", fields).await?,
            Kind::Repository { owner, name } => self.create_repository(owner, name, fields).await?,
            Kind::DeployKey {
                owner,
                repository,
                title,
            } => {
                let mut body = Json::Object(fields.clone().into_iter().collect());
                body["title"] = Json::from(title.clone());
                let route = format!("repos/{owner}/{repository}/keys");
                let created = self.send(Verb::Post, &route, Some(&body)).await?;
                id_of(&created)?
            }
        };
        Ok(id.into())
    }

    /// Sets `fields` of `kind`, held as `id`, and returns its id. An archived repository is not
    /// edited, unless the fields archive or unarchive it.
    async fn update(
        &self,
        _: &mut Context<'_>,
        kind: &Kind,
        id: &str,
        fields: &Fields<Json>,
    ) -> Call<Done> {
        Ok(self.change(kind, id, fields).await?.into())
    }

    /// Writes nothing and returns `id`: GitHub's kinds hold no field for the cluster's id.
    async fn mark(&self, _: &mut Context<'_>, _: &Kind, id: &str) -> Call<Done> {
        Ok(id.to_owned().into())
    }

    /// Deletes `kind`, held as `id`: a membership, which cancels an invitation not yet accepted,
    /// or a deploy key. belmont deletes no organization, and archives a repository where it
    /// would delete one.
    async fn delete(&self, _: &mut Context<'_>, kind: &Kind, id: &str) -> Call<Done> {
        let (route, status, text) = match kind {
            Kind::Organization { .. } | Kind::Repository { .. } => {
                return Err(Failure::Refused(format!(
                    "belmont deletes no {}",
                    <&str>::from(kind)
                )));
            }
            Kind::Membership { organization, user } => {
                (format!("orgs/{organization}/memberships/{user}"), 404, "")
            }
            Kind::DeployKey {
                owner, repository, ..
            } => (
                format!("repos/{owner}/{repository}/keys/{id}"),
                403,
                "archived",
            ),
        };
        match self.send(Verb::Delete, &route, None).await {
            Err(rejected) if rejected.says(status, text) => {}
            other => {
                other?;
            }
        }
        Ok(id.to_owned().into())
    }
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{any, body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Account, Client, Edit, INTERNAL, Kind, Owner, RepositoryTable, key_tokens};
    use crate::http::Failure;
    use crate::plan::{Fields, Listed};
    use crate::provider::Provider as _;
    use crate::provider::testing::context;
    use crate::record::Kind as ResourceKind;

    const TOKEN: &str = "ghp_token_that_names_nobody";

    /// The owner `login` declared by its `default.toml`, `default`, and its repositories'
    /// files, each by name.
    fn account(login: &str, default: &str, repositories: &[(&str, &str)]) -> Account {
        let repositories = repositories.iter().map(|(name, text)| {
            let repository = toml::from_str(text).expect("a repository");
            ((*name).to_owned(), repository)
        });
        Account::new(
            login,
            toml::from_str(default).expect("an owner"),
            repositories,
        )
    }

    /// The client of `account` against `server`.
    fn client(account: &Account, server: &MockServer) -> Client {
        let api = format!("{}/github/", server.uri());
        Client::at(account, SecretString::from(TOKEN), &api)
    }

    /// The fields `value` states.
    fn given(value: Json) -> Fields<Json> {
        serde_json::from_value(value).expect("fields")
    }

    /// An answer of 200 with `body`.
    fn ok(body: Json) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(body)
    }

    /// An answer of `status` with GitHub's `message`.
    fn refused(status: u16, message: &str) -> ResponseTemplate {
        ResponseTemplate::new(status).set_body_json(json!({ "message": message }))
    }

    /// Serves `response` for `verb` at `route` under `/github/`.
    async fn serve(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
        Mock::given(method(verb))
            .and(path(format!("/github/{route}")))
            .respond_with(response)
            .mount(server)
            .await;
    }

    /// Serves every other request with `response`.
    async fn serve_rest(server: &MockServer, response: ResponseTemplate) {
        Mock::given(any())
            .respond_with(response)
            .mount(server)
            .await;
    }

    /// Returns the requests `server` saw, in order: `<METHOD> <route>` and the JSON body, `null`
    /// where there is none.
    async fn calls(server: &MockServer) -> Vec<(String, Json)> {
        server
            .received_requests()
            .await
            .expect("requests recorded")
            .iter()
            .map(|request| {
                let route = request.url.path().trim_start_matches("/github/");
                let body = serde_json::from_slice(&request.body).unwrap_or(Json::Null);
                (format!("{} {route}", request.method), body)
            })
            .collect()
    }

    /// The kind of `listed`, as the record names it, with its fields.
    fn held(listed: &[Listed]) -> Vec<(String, Json)> {
        listed
            .iter()
            .map(|listed| {
                let ResourceKind::Github(kind) = &listed.kind else {
                    panic!("a GitHub resource");
                };
                (
                    format!("{kind} {}", listed.id),
                    serde_json::to_value(&listed.fields).expect("fields"),
                )
            })
            .collect()
    }

    /// Serves an organization `012-dev` that holds no repository, with `organization` as its
    /// answer, and the members `admin` and `member` list.
    async fn organization(server: &MockServer, organization: Json, admin: Json, member: Json) {
        serve(
            server,
            "GET",
            "users/012-dev",
            ok(json!({ "login": "012-dev", "id": 7, "type": "Organization" })),
        )
        .await;
        serve(server, "GET", "orgs/012-dev", ok(organization)).await;
        for (role, members) in [("admin", admin), ("member", member)] {
            Mock::given(method("GET"))
                .and(path("/github/orgs/012-dev/members"))
                .and(query_param("role", role))
                .respond_with(ok(members))
                .mount(server)
                .await;
        }
        serve(server, "GET", "orgs/012-dev/repos", ok(json!([]))).await;
    }

    fn repository(owner: &str, name: &str) -> Kind {
        Kind::Repository {
            owner: owner.into(),
            name: name.into(),
        }
    }

    fn membership(user: &str) -> Kind {
        Kind::Membership {
            organization: "012-dev".into(),
            user: user.into(),
        }
    }

    // Every request names belmont among its agents (octocrab names itself too), the token and the
    // API version; no answer names the token.
    #[tokio::test(flavor = "multi_thread")]
    async fn requests_carry_the_token_the_agent_and_the_api_version() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/github/repos/someone/notes"))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .and(|request: &wiremock::Request| {
                request
                    .headers
                    .get_all("user-agent")
                    .iter()
                    .any(|agent| agent == concat!("belmont/", env!("CARGO_PKG_VERSION")))
            })
            .and(header("accept", "application/vnd.github+json"))
            .and(header("x-github-api-version", "2022-11-28"))
            .respond_with(ok(json!({ "archived": true })))
            .expect(1)
            .mount(&server)
            .await;
        let github = client(&account("someone", "", &[]), &server);
        let id = github
            .update(
                &mut context(),
                &repository("someone", "notes"),
                "5",
                &given(json!({ "has_wiki": true })),
            )
            .await
            .map(|done| done.id);
        assert_eq!(id, Ok(String::from("5")));
    }

    // 4xx are refusals, and a server error and a rate limit are no answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_error_is_a_refusal_and_a_server_error_or_rate_limit_no_answer() {
        let server = MockServer::start().await;
        serve(&server, "GET", "repos/o/a", refused(404, "Not Found")).await;
        serve(&server, "GET", "repos/o/b", refused(502, "Bad Gateway")).await;
        serve(&server, "GET", "repos/o/c", refused(429, "slow down")).await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "has_wiki": true }));
        let outcome = |name: &'static str| {
            let github = github.clone();
            let fields = fields.clone();
            async move {
                github
                    .update(&mut context(), &repository("o", name), "1", &fields)
                    .await
                    .map(|done| done.id)
            }
        };
        assert_eq!(
            outcome("a").await,
            Err(Failure::Refused(String::from("404: Not Found")))
        );
        assert_eq!(
            outcome("b").await,
            Err(Failure::Unknown(String::from("502: Bad Gateway")))
        );
        assert_eq!(
            outcome("c").await,
            Err(Failure::Unknown(String::from("429: slow down")))
        );
    }

    // A repository is created private in an organization, then topics, the full update,
    // vulnerability alerts and, last, the visibility with `allow_forking`.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_organization_repository_is_created_private_then_set_in_order() {
        let server = MockServer::start().await;
        serve(
            &server,
            "GET",
            "users/012-dev",
            ok(json!({ "login": "012-dev", "id": 7, "type": "Organization" })),
        )
        .await;
        serve_rest(&server, ok(json!({ "id": 22, "name": "x" }))).await;
        let github = client(&account("012-dev", "", &[]), &server);
        let fields = given(json!({
            "description": "d",
            "topics": ["a", "b"],
            "allow_merge_commit": false,
            "merge_commit_title": "PR_TITLE",
            "vulnerability_alerts": true,
            "visibility": "internal",
            "allow_forking": false,
            "auto_init": true,
        }));
        let id = github
            .create(&mut context(), &repository("012-dev", "x"), &fields)
            .await
            .map(|done| done.id);
        assert_eq!(id, Ok(String::from("22")));
        assert_eq!(
            calls(&server).await,
            [
                (String::from("GET users/012-dev"), Json::Null),
                (
                    String::from("POST orgs/012-dev/repos"),
                    json!({ "name": "x", "private": true, "auto_init": true })
                ),
                (
                    String::from("PUT repos/012-dev/x/topics"),
                    json!({ "names": ["a", "b"] })
                ),
                (
                    String::from("PATCH repos/012-dev/x"),
                    json!({ "description": "d", "allow_merge_commit": false })
                ),
                (
                    String::from("PUT repos/012-dev/x/vulnerability-alerts"),
                    Json::Null
                ),
                (
                    String::from("PATCH repos/012-dev/x"),
                    json!({ "visibility": "internal", "allow_forking": false })
                ),
            ]
        );
    }

    // A user owner's repository is created as the token's user.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_repository_is_created_under_the_tokens_user() {
        let server = MockServer::start().await;
        serve(
            &server,
            "GET",
            "users/someone",
            ok(json!({ "login": "someone", "id": 5, "type": "User" })),
        )
        .await;
        serve_rest(&server, ok(json!({ "id": 31 }))).await;
        let github = client(&account("someone", "", &[]), &server);
        let id = github
            .create(
                &mut context(),
                &repository("someone", "notes"),
                &Fields::new(),
            )
            .await
            .map(|done| done.id);
        assert_eq!(id, Ok(String::from("31")));
        assert_eq!(
            calls(&server).await,
            [
                (String::from("GET users/someone"), Json::Null),
                (
                    String::from("POST user/repos"),
                    json!({ "name": "notes", "private": true })
                ),
            ]
        );
    }

    // `visibility` over `private`; a strategy's title and message follow its switch;
    // `allow_forking` follows the visibility.
    #[test]
    fn an_edit_splits_the_fields_by_the_call_each_needs() {
        let of = |fields: Json| Edit::of(&given(fields));
        assert_eq!(
            of(json!({ "private": true })).visibility,
            Some((String::from("private"), None))
        );
        assert_eq!(
            of(json!({ "private": false })).visibility,
            Some((String::from("public"), None))
        );
        assert_eq!(
            of(json!({ "private": false, "visibility": "internal" })).visibility,
            Some((String::from("internal"), None))
        );
        let public = of(json!({ "visibility": "public", "allow_forking": true }));
        assert_eq!(public.visibility, Some((String::from("public"), None)));
        assert!(public.settings.is_empty());
        let private = of(json!({ "visibility": "private", "allow_forking": true }));
        assert_eq!(
            private.visibility,
            Some((String::from("private"), Some(true)))
        );
        let unstated = of(json!({ "allow_forking": true }));
        assert_eq!(unstated.settings["allow_forking"], json!(true));
        assert_eq!(unstated.visibility, None);
        let strategies = of(json!({
            "allow_squash_merge": false,
            "squash_merge_commit_title": "PR_TITLE",
            "squash_merge_commit_message": "BLANK",
            "merge_commit_title": "PR_TITLE",
            "merge_commit_message": "BLANK",
        }));
        assert_eq!(
            Json::Object(strategies.settings),
            json!({
                "allow_squash_merge": false,
                "merge_commit_title": "PR_TITLE",
                "merge_commit_message": "BLANK",
            })
        );
        let sets = of(json!({
            "archived": true,
            "topics": [],
            "vulnerability_alerts": false,
            "auto_init": true,
            "license_template": "mit",
            "has_wiki": false,
        }));
        assert_eq!(sets.archived, Some(true));
        assert_eq!(sets.topics, Some(json!([])));
        assert_eq!(sets.alerts, Some(false));
        assert_eq!(Json::Object(sets.settings), json!({ "has_wiki": false }));
    }

    // GitHub answering that the visibility is already the one asked is success, and
    // `allow_forking` is then set alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_visibility_already_held_is_success() {
        let server = MockServer::start().await;
        serve(
            &server,
            "GET",
            "repos/o/r",
            ok(json!({ "archived": false })),
        )
        .await;
        Mock::given(method("PATCH"))
            .and(path("/github/repos/o/r"))
            .and(body_json(
                json!({ "visibility": "private", "allow_forking": true }),
            ))
            .respond_with(refused(
                422,
                "Validation Failed: Visibility is already private",
            ))
            .mount(&server)
            .await;
        serve(&server, "PATCH", "repos/o/r", ok(json!({ "id": 1 }))).await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "visibility": "private", "allow_forking": true }));
        let id = github
            .update(&mut context(), &repository("o", "r"), "1", &fields)
            .await
            .map(|done| done.id);
        assert_eq!(id, Ok(String::from("1")));
        assert_eq!(
            calls(&server).await[1..],
            [
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "visibility": "private", "allow_forking": true })
                ),
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "allow_forking": true })
                ),
            ]
        );
    }

    // A visibility change that meets another operation still running is asked again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_visibility_change_waits_for_a_running_operation() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/github/repos/o/r"))
            .respond_with(refused(
                422,
                "A previous repository operation is still in progress",
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        serve_rest(&server, ok(json!({ "id": 1, "archived": false }))).await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "visibility": "public" }));
        let id = github
            .update(&mut context(), &repository("o", "r"), "1", &fields)
            .await
            .map(|done| done.id);
        assert_eq!(id, Ok(String::from("1")));
        let patches = calls(&server)
            .await
            .into_iter()
            .filter(|(call, _)| call == "PATCH repos/o/r")
            .count();
        assert_eq!(patches, 2);
    }

    // Any other refusal of a visibility change fails the update.
    #[tokio::test(flavor = "multi_thread")]
    async fn another_refusal_of_a_visibility_change_fails() {
        let server = MockServer::start().await;
        serve(
            &server,
            "PATCH",
            "repos/o/r",
            refused(422, "Validation Failed"),
        )
        .await;
        serve_rest(&server, ok(json!({ "archived": false }))).await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "visibility": "public" }));
        let outcome = github
            .update(&mut context(), &repository("o", "r"), "1", &fields)
            .await
            .map(|done| done.id);
        assert_eq!(
            outcome,
            Err(Failure::Refused(String::from("422: Validation Failed")))
        );
    }

    // An archived repository is not edited; one archived or unarchived by the fields is edited
    // around the change: an unarchive first, an archive last.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_archived_repository_is_edited_only_to_unarchive_and_archived_last() {
        let archived = MockServer::start().await;
        serve(
            &archived,
            "GET",
            "repos/o/r",
            ok(json!({ "archived": true })),
        )
        .await;
        let github = client(&account("o", "", &[]), &archived);
        let fields = given(json!({ "description": "d", "visibility": "private" }));
        let id = github
            .update(&mut context(), &repository("o", "r"), "1", &fields)
            .await
            .map(|done| done.id);
        assert_eq!(id, Ok(String::from("1")));
        assert_eq!(
            calls(&archived).await,
            [(String::from("GET repos/o/r"), Json::Null)]
        );

        let archiving = MockServer::start().await;
        serve_rest(&archiving, ok(json!({ "id": 1 }))).await;
        let github = client(&account("o", "", &[]), &archiving);
        let fields = given(json!({ "archived": true, "description": "d", "topics": ["t"] }));
        github
            .update(&mut context(), &repository("o", "r"), "1", &fields)
            .await
            .map(|done| done.id)
            .expect("updated");
        assert_eq!(
            calls(&archiving).await,
            [
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "description": "d" })
                ),
                (
                    String::from("PUT repos/o/r/topics"),
                    json!({ "names": ["t"] })
                ),
                (String::from("PATCH repos/o/r"), json!({ "archived": true })),
            ]
        );

        let unarchiving = MockServer::start().await;
        serve_rest(&unarchiving, ok(json!({ "id": 1 }))).await;
        let github = client(&account("o", "", &[]), &unarchiving);
        let fields = given(json!({ "archived": false, "description": "d" }));
        github
            .update(&mut context(), &repository("o", "r"), "1", &fields)
            .await
            .map(|done| done.id)
            .expect("updated");
        assert_eq!(
            calls(&unarchiving).await,
            [
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "archived": false })
                ),
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "description": "d" })
                ),
            ]
        );
    }

    // belmont deletes neither a repository nor an organization.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_repository_or_organization_is_deleted() {
        let server = MockServer::start().await;
        let github = client(&account("o", "", &[]), &server);
        for kind in [
            repository("o", "r"),
            Kind::Organization { login: "o".into() },
        ] {
            let outcome = github
                .delete(&mut context(), &kind, "1")
                .await
                .map(|done| done.id);
            assert!(matches!(outcome, Err(Failure::Refused(_))), "{outcome:?}");
        }
        assert!(calls(&server).await.is_empty());
    }

    // A deploy key is created with its title; a field of it is never updated; a delete of a key
    // of an archived repository, which GitHub answers with 403, is done.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_deploy_key_is_created_replaced_and_deleted_from_an_archived_repository() {
        let server = MockServer::start().await;
        serve(
            &server,
            "DELETE",
            "repos/o/archived/keys/41",
            refused(403, "Repository was archived so is read-only."),
        )
        .await;
        serve(
            &server,
            "DELETE",
            "repos/o/open/keys/41",
            refused(403, "Resource not accessible by personal access token"),
        )
        .await;
        serve(
            &server,
            "POST",
            "repos/o/open/keys",
            ResponseTemplate::new(201).set_body_json(json!({ "id": 42 })),
        )
        .await;
        let github = client(&account("o", "", &[]), &server);
        let key = |repository: &str| Kind::DeployKey {
            owner: "o".into(),
            repository: repository.into(),
            title: "deploy".into(),
        };
        let fields = given(json!({ "key": "ssh-ed25519 AAAA me@host", "read_only": true }));
        assert_eq!(
            github
                .create(&mut context(), &key("open"), &fields)
                .await
                .map(|done| done.id),
            Ok(String::from("42"))
        );
        assert_eq!(
            calls(&server).await,
            [(
                String::from("POST repos/o/open/keys"),
                json!({ "title": "deploy", "key": "ssh-ed25519 AAAA me@host", "read_only": true })
            )]
        );
        assert!(matches!(
            github
                .update(&mut context(), &key("open"), "42", &fields)
                .await
                .map(|done| done.id),
            Err(Failure::Refused(_))
        ));
        assert_eq!(
            github
                .delete(&mut context(), &key("archived"), "41")
                .await
                .map(|done| done.id),
            Ok(String::from("41"))
        );
        assert!(matches!(
            github.delete(&mut context(), &key("open"), "41").await.map(|done| done.id),
            Err(Failure::Refused(message)) if message.starts_with("403")
        ));
    }

    // A key is held as its declaration states it when its type and base64 are the same, and
    // otherwise as its type and base64.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_deploy_keys_text_is_compared_by_its_type_and_base64() {
        assert_eq!(
            key_tokens(
                "  ssh-ed25519   AAAA	me@host with words
"
            ),
            Some(("ssh-ed25519", "AAAA"))
        );
        assert_eq!(key_tokens("ssh-ed25519"), None);
        let server = MockServer::start().await;
        serve(
            &server,
            "GET",
            "users/someone",
            ok(json!({ "login": "someone", "id": 5, "type": "User" })),
        )
        .await;
        serve(&server, "GET", "user", ok(json!({ "login": "someone" }))).await;
        serve(
            &server,
            "GET",
            "user/repos",
            ok(json!([{ "id": 31, "name": "notes", "owner": { "login": "someone" } }])),
        )
        .await;
        serve(
            &server,
            "GET",
            "repos/someone/notes/keys",
            ok(json!([
                { "id": 41, "title": "deploy", "key": "ssh-ed25519 AAAA", "read_only": true },
                { "id": 42, "title": "old", "key": "ssh-rsa BBBB", "read_only": false },
            ])),
        )
        .await;
        let notes = r#"
            [deploy-keys.deploy]
            key = "ssh-ed25519   AAAA   me@host and more"
            read_only = true
        "#;
        let github = client(&account("someone", "", &[("notes", notes)]), &server);
        let listed = github.read(&[]).await.expect("read");
        let keys: Vec<_> = held(&listed)
            .into_iter()
            .filter(|(name, _)| name.starts_with("deploy_key"))
            .collect();
        assert_eq!(
            keys,
            [
                (
                    String::from("deploy_key/someone/notes/deploy 41"),
                    json!({ "key": "ssh-ed25519 AAAA", "read_only": true })
                ),
                (
                    String::from("deploy_key/someone/notes/old 42"),
                    json!({ "key": "ssh-rsa BBBB", "read_only": false })
                ),
            ]
        );
        let key = Kind::DeployKey {
            owner: "someone".into(),
            repository: "notes".into(),
            title: "deploy".into(),
        };
        let held = json!("ssh-ed25519 AAAA");
        assert!(key.agrees(
            "key",
            Some(&held),
            &json!("ssh-ed25519   AAAA   me@host and more")
        ));
        assert!(!key.agrees("key", Some(&held), &json!("ssh-ed25519 BBBB")));
    }

    // Zero values and cleared strings are sent; the enterprise-only flag is sent on an
    // enterprise plan and dropped off it; an organization is never created or deleted.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_organizations_zero_values_are_sent_and_its_enterprise_flag_follows_the_plan() {
        let server = MockServer::start().await;
        serve_rest(&server, ok(json!({ "id": 7, "plan": { "name": "free" } }))).await;
        let github = client(&account("012-dev", "", &[]), &server);
        let organization = Kind::Organization {
            login: "012-dev".into(),
        };
        let fields = given(json!({
            "description": "",
            "blog": "",
            "has_repository_projects": false,
            "members_can_create_internal_repositories": true,
        }));
        let id = github
            .update(&mut context(), &organization, "7", &fields)
            .await
            .map(|done| done.id);
        assert_eq!(id, Ok(String::from("7")));
        assert_eq!(
            calls(&server).await,
            [
                (String::from("GET orgs/012-dev"), Json::Null),
                (
                    String::from("PATCH orgs/012-dev"),
                    json!({ "description": "", "blog": "", "has_repository_projects": false })
                ),
            ]
        );

        let off = MockServer::start().await;
        serve_rest(&off, ok(json!({ "id": 7, "plan": { "name": "free" } }))).await;
        let github = client(&account("012-dev", "", &[]), &off);
        let only = given(json!({ "members_can_create_internal_repositories": true }));
        github
            .update(&mut context(), &organization, "7", &only)
            .await
            .map(|done| done.id)
            .expect("updated");
        assert_eq!(
            calls(&off).await,
            [(String::from("GET orgs/012-dev"), Json::Null)]
        );

        let enterprise = MockServer::start().await;
        serve_rest(
            &enterprise,
            ok(json!({ "id": 7, "plan": { "name": "enterprise" } })),
        )
        .await;
        let github = client(&account("012-dev", "", &[]), &enterprise);
        github
            .update(&mut context(), &organization, "7", &only)
            .await
            .map(|done| done.id)
            .expect("updated");
        assert_eq!(
            calls(&enterprise).await[1],
            (
                String::from("PATCH orgs/012-dev"),
                json!({ "members_can_create_internal_repositories": true })
            )
        );

        assert!(matches!(
            github
                .create(&mut context(), &organization, &Fields::new())
                .await
                .map(|done| done.id),
            Err(Failure::Refused(_))
        ));
        assert!(matches!(
            github
                .delete(&mut context(), &organization, "7")
                .await
                .map(|done| done.id),
            Err(Failure::Refused(_))
        ));
    }

    // GitHub's `null` is `""` and `false`; the enterprise-only flag is not held off an
    // enterprise plan, and agrees with what is declared.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_organizations_null_fields_are_held_as_empty() {
        let server = MockServer::start().await;
        organization(
            &server,
            json!({
                "id": 7, "name": "012", "blog": null, "description": null, "billing_email": null,
                "members_can_create_repositories": null, "has_wiki": true,
                "plan": { "name": "free" },
            }),
            json!([]),
            json!([]),
        )
        .await;
        let default = "[organization]\nmembers_can_create_internal_repositories = true";
        let github = client(&account("012-dev", default, &[]), &server);
        let listed = github.read(&[]).await.expect("read");
        assert_eq!(
            held(&listed),
            [(
                String::from("organization/012-dev 7"),
                json!({
                    "name": "012",
                    "billing_email": "",
                    "blog": "",
                    "description": "",
                    "has_organization_projects": false,
                    "has_repository_projects": false,
                    "members_can_create_repositories": false,
                    "members_can_create_public_repositories": false,
                    "members_can_create_private_repositories": false,
                })
            )]
        );
        let organization = Kind::Organization {
            login: "012-dev".into(),
        };
        assert!(organization.agrees(INTERNAL, None, &json!(true)));
        assert!(!organization.agrees("blog", None, &json!("")));
    }

    // A role is put, which invites a user who is not a member; a pending invitation is a
    // membership; a delete cancels it, and one of a membership already gone is done.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_membership_is_put_with_its_role_and_deleted_or_cancelled() {
        let server = MockServer::start().await;
        serve(
            &server,
            "PUT",
            "orgs/012-dev/memberships/someone",
            ok(json!({ "state": "pending", "role": "admin" })),
        )
        .await;
        serve(
            &server,
            "DELETE",
            "orgs/012-dev/memberships/someone",
            ResponseTemplate::new(204),
        )
        .await;
        serve(
            &server,
            "DELETE",
            "orgs/012-dev/memberships/gone",
            refused(404, "Not Found"),
        )
        .await;
        serve(
            &server,
            "DELETE",
            "orgs/012-dev/memberships/owner",
            refused(403, "Must be an owner"),
        )
        .await;
        let github = client(&account("012-dev", "", &[]), &server);
        let fields = given(json!({ "role": "admin" }));
        for outcome in [
            github
                .create(&mut context(), &membership("someone"), &fields)
                .await
                .map(|done| done.id),
            github
                .update(
                    &mut context(),
                    &membership("someone"),
                    "012-dev/someone",
                    &fields,
                )
                .await
                .map(|done| done.id),
        ] {
            assert_eq!(outcome, Ok(String::from("012-dev/someone")));
        }
        assert_eq!(
            calls(&server).await[0],
            (
                String::from("PUT orgs/012-dev/memberships/someone"),
                json!({ "role": "admin" })
            )
        );
        assert_eq!(
            github
                .delete(&mut context(), &membership("someone"), "012-dev/someone")
                .await
                .map(|done| done.id),
            Ok(String::from("012-dev/someone"))
        );
        assert_eq!(
            github
                .delete(&mut context(), &membership("gone"), "012-dev/gone")
                .await
                .map(|done| done.id),
            Ok(String::from("012-dev/gone"))
        );
        assert!(matches!(
            github
                .delete(&mut context(), &membership("owner"), "012-dev/owner")
                .await
                .map(|done| done.id),
            Err(Failure::Refused(_))
        ));
    }

    // Members are listed by role, a declared user in the case the declaration spells, an
    // undeclared one as GitHub does; a declared user in neither list with an invitation pending
    // is held with the invited role, and one with neither is not listed.
    #[tokio::test(flavor = "multi_thread")]
    async fn members_are_matched_by_case_and_a_pending_invitation_is_a_member() {
        let server = MockServer::start().await;
        organization(
            &server,
            json!({ "id": 7 }),
            json!([{ "login": "boss" }]),
            json!([{ "login": "someone" }, { "login": "Other" }]),
        )
        .await;
        serve(
            &server,
            "GET",
            "orgs/012-dev/memberships/Invited",
            ok(json!({ "state": "pending", "role": "member" })),
        )
        .await;
        serve(
            &server,
            "GET",
            "orgs/012-dev/memberships/Absent",
            refused(404, "Not Found"),
        )
        .await;
        let default = r#"
            [members.Someone]
            role = "member"
            [members.Invited]
            role = "member"
            [members.Absent]
            role = "member"
        "#;
        let github = client(&account("012-dev", default, &[]), &server);
        let listed = github.read(&[]).await.expect("read");
        let members: Vec<_> = held(&listed)
            .into_iter()
            .filter(|(name, _)| name.starts_with("membership"))
            .collect();
        assert_eq!(
            members,
            [
                (
                    String::from("membership/012-dev/boss 012-dev/boss"),
                    json!({ "role": "admin" })
                ),
                (
                    String::from("membership/012-dev/Someone 012-dev/Someone"),
                    json!({ "role": "member" })
                ),
                (
                    String::from("membership/012-dev/Other 012-dev/Other"),
                    json!({ "role": "member" })
                ),
                (
                    String::from("membership/012-dev/Invited 012-dev/Invited"),
                    json!({ "role": "member" })
                ),
            ]
        );
    }

    // A list follows the `Link` header to its next page.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_list_follows_its_next_page() {
        let server = MockServer::start().await;
        let next = format!("{}/github/orgs/o/members?per_page=100&page=2", server.uri());
        Mock::given(method("GET"))
            .and(path("/github/orgs/o/members"))
            .and(query_param("page", "2"))
            .respond_with(ok(json!([{ "login": "second" }])))
            .mount(&server)
            .await;
        serve(
            &server,
            "GET",
            "orgs/o/members",
            ok(json!([{ "login": "first" }]))
                .insert_header("link", format!("<{next}>; rel=\"next\"").as_str()),
        )
        .await;
        let github = client(&account("o", "", &[]), &server);
        let logins: Vec<String> = github
            .list("orgs/o/members")
            .await
            .expect("listed")
            .iter()
            .filter_map(|member| member["login"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(logins, ["first", "second"]);
    }

    // The repositories of an owner that GitHub holds as a user are listed as the token's own, and
    // one the cluster declares with a description GitHub holds as `null` is held as `""`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_repositorys_null_description_is_held_as_empty() {
        let server = MockServer::start().await;
        serve(
            &server,
            "GET",
            "users/someone",
            ok(json!({ "login": "someone", "id": 5, "type": "User" })),
        )
        .await;
        serve(&server, "GET", "user", ok(json!({ "login": "someone" }))).await;
        serve(
            &server,
            "GET",
            "user/repos",
            ok(json!([{
                "id": 31, "name": "notes", "owner": { "login": "someone" },
                "description": null, "private": true, "has_issues": true,
            }])),
        )
        .await;
        let github = client(&account("someone", "", &[("notes", "")]), &server);
        let listed = github.read(&[]).await.expect("read");
        assert_eq!(
            held(&listed),
            [(
                String::from("repository/someone/notes 31"),
                json!({ "description": "", "visibility": "private", "has_issues": true })
            )]
        );
    }

    #[test]
    fn an_owner_declares_its_settings_members_repositories_and_keys() {
        let default = r#"
            [organization]
            blog = "012.dev"

            [members.someone]
            role = "admin"

            [repository]
            visibility = "private"
            has_wiki = false
        "#;
        let website = r#"
            description = "012.dev"
            has_wiki = true

            [deploy-keys."deploy"]
            key = "ssh-ed25519 AAAA"
            read_only = true
        "#;
        let account = account("012-dev", default, &[("website", website)]);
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
            "[repository]\nallow_merge_commit = true",
            "[organization]\nweb_commit_signoff_required = false",
            "[members.b]\nrole = \"owner\"",
            "[actions]\nenabled = true",
            "[repositories.notes]\ndescription = \"x\"",
        ] {
            assert!(toml::from_str::<Owner>(text).is_err(), "{text}");
        }
        for text in [
            "has_discussions = false",
            "[deploy-keys.k]\nkey = \"x\"\ncomment = \"y\"",
        ] {
            assert!(toml::from_str::<RepositoryTable>(text).is_err(), "{text}");
        }
    }
}
