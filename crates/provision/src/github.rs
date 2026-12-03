//! `github`: the organizations, memberships, repositories and deploy keys of an owner.
//!
//! An account is an owner, a user or an organization, `accounts/github/<login>.toml`: the
//! organization's settings, its members, the settings every repository of the owner shares
//! (`[repository]`), and each repository (`[repositories.<name>]`), its own settings over the
//! shared ones, and its deploy keys. The provider's token,
//! `accounts/github/token.secret`, is a personal access token that reaches every owner; GitHub
//! says whether an owner is the token's user or an organization. A field the declaration leaves
//! out is GitHub's.
//!
//! ```toml
//! # accounts/github/012-dev.toml
//! [organization]
//! blog = "012.dev"
//!
//! [members.something-in-reality]
//! role = "admin"
//!
//! [repository]
//! visibility = "private"
//!
//! [repositories.website]
//! description = "012.dev"
//!
//! [repositories.website.deploy-keys."deploy"]
//! key       = "ssh-ed25519 AAAA..."
//! read_only = true
//! ```
//!
//! A repository is archived, never deleted. An archived repository is frozen: GitHub holds it
//! read-only, so the plan compares its `archived` alone.
//!
//! Every request is sent again as [`http::retry`] says: a rate limit, a 403 or 429 with
//! `Retry-After` or with `X-RateLimit-Remaining` at zero until `X-RateLimit-Reset`, is waited out
//! as GitHub states, and writes keep GitHub's gap of one second. Each answer is read as a type
//! that names the members locket reads and the members it ignores; the rest are reported unread.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ::http::header::{ACCEPT, USER_AGENT};
use ::http::request::Builder;
use octocrab::service::middleware::retry::RetryConfig;
use octocrab::{GitHubError, Octocrab, Page};
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value as Json};

use crate::forge::{self, Forge};
use crate::http::{self, Answer, Attempt as _, CONNECT, Call, Failure, Pace, REQUEST, Unseen};
use crate::kind::{self, Info, Step};
use crate::plan::{Fields, Listed, Listing, fields};
use crate::provider::{DynProvider, Provider};
use crate::resource::Kind as ResourceKind;

mod deploy_key;
mod kinds;
mod membership;
mod organization;
mod repository;

pub(crate) use deploy_key::DeployKey;
use deploy_key::key_tokens;
pub(crate) use kinds::Github;
pub(crate) use membership::Member;
use membership::membership_listed;
pub(crate) use organization::Organization;
use organization::OrganizationAnswer;
use repository::{ARCHIVED, RepositoryAnswer};
pub(crate) use repository::{Repository, RepositoryTable};

/// GitHub's REST API.
const API: &str = "https://api.github.com/";

#[cfg(test)]
thread_local! {
    /// The API the clients of a test's thread reach instead of GitHub's.
    static SERVED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Returns the address of the API the provider's clients reach.
fn api() -> String {
    #[cfg(test)]
    if let Some(served) = SERVED.with_borrow(Clone::clone) {
        return served;
    }
    String::from(API)
}

/// How long a secondary rate limit that states no wait is waited out: GitHub asks for at least a
/// minute.
const SECONDARY: Duration = Duration::from_secs(60);

/// The shortest wait after a rate limit, which keeps a stated wait that has already passed from
/// sending the request again at once.
const LEAST: Duration = Duration::from_secs(1);

/// The longest wait read from a rate limit: GitHub's primary limits reset within the hour.
const LONGEST: Duration = Duration::from_secs(60 * 60);

/// The least time between two writes of a token, as GitHub asks of an integration's writes.
const WRITE_GAP: Duration = Duration::from_secs(1);

/// The pace of the GitHub token's writes, which every owner's client keeps: the process holds
/// one GitHub token.
static PACE: LazyLock<Pace> = LazyLock::new(|| Pace::new(WRITE_GAP));

/// Returns the step of GitHub's kind `kind`.
const fn step(kind: forge::Step) -> Step {
    Step::Forge {
        forge: Forge::Github,
        kind,
    }
}

/// A GitHub resource, with the names its owner tells it from its siblings by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// The organization's settings.
    Organization,
    /// A user's membership of the organization.
    Membership {
        /// The user's login.
        user: String,
    },
    /// A repository of the owner.
    Repository {
        /// The repository's name.
        name: String,
    },
    /// A deploy key of a repository, by its title.
    DeployKey {
        /// The repository's name.
        repository: String,
        /// The key's title.
        title: String,
    },
}

impl Kind {
    /// Returns the forge that holds the kind.
    #[must_use]
    pub fn forge(&self) -> Forge {
        Forge::Github
    }
}

impl kind::Kind for Kind {
    /// Returns whether `self` names `listed`: a repository's name and a member's login agree in
    /// any case, as GitHub's do, and a deploy key's title exactly.
    fn names(&self, listed: &Kind) -> bool {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        match (self, listed) {
            (Kind::Membership { user }, Kind::Membership { user: other })
            | (Kind::Repository { name: user }, Kind::Repository { name: other }) => {
                same(user, other)
            }
            (
                Kind::DeployKey { repository, title },
                Kind::DeployKey {
                    repository: other,
                    title: held,
                },
            ) => same(repository, other) && title == held,
            _ => self == listed,
        }
    }

    /// Returns whether `held`, the value of `field` GitHub holds, agrees with `declared`: a
    /// deploy key by its type and base64, and any other value by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (self, held) {
            (Kind::DeployKey { .. }, Some(Json::String(held))) if field == "key" => {
                match declared.as_str().and_then(key_tokens) {
                    Some(declared) => key_tokens(held) == Some(declared),
                    None => declared.as_str() == Some(held.as_str()),
                }
            }
            (_, held) => held == Some(declared),
        }
    }

    /// Returns the fields of `declared` the plan compares with `held`: of a repository held
    /// archived, which GitHub holds read-only, `archived` alone; otherwise each.
    fn compared(&self, held: &Fields<Json>, declared: &Fields<Json>) -> Fields<Json> {
        let frozen = matches!(self, Kind::Repository { .. })
            && held.get(ARCHIVED) == Some(&Json::Bool(true));
        declared
            .iter()
            .filter(|(field, _)| !frozen || *field == ARCHIVED)
            .map(|(field, value)| (field.clone(), value.clone()))
            .collect()
    }

    /// Returns what the plan and the pass know of the kind. An organization exists with its
    /// owner; a repository is archived, never deleted; GitHub changes none of a deploy key's
    /// fields.
    fn info(&self) -> &'static Info {
        match self {
            Kind::Organization => &organization::INFO,
            Kind::Membership { .. } => &membership::INFO,
            Kind::Repository { .. } => &repository::INFO,
            Kind::DeployKey { .. } => &deploy_key::INFO,
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `organization`, `membership/<user>`, `repository/<name>` or
    /// `deploy_key/<repository>/<title>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Organization => f.write_str("organization"),
            Kind::Membership { user } => write!(f, "membership/{user}"),
            Kind::Repository { name } => write!(f, "repository/{name}"),
            Kind::DeployKey { repository, title } => write!(f, "deploy_key/{repository}/{title}"),
        }
    }
}

/// `<login>.toml`: a user or an organization, and its repositories.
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

impl Owner {
    /// Returns the client of the owner `account` on GitHub, writing with `token`.
    pub(crate) fn client(&self, account: &str, token: SecretString) -> Box<dyn DynProvider> {
        Box::new(Client::new(account, token))
    }

    /// Returns what the owner's file names, which a read of its kinds is limited to.
    pub(crate) fn scope(&self) -> Scope {
        Scope {
            organization: self.organization.is_some(),
            members: self.members.keys().cloned().collect(),
            keyed: self
                .repositories
                .iter()
                .filter(|(_, repository)| !repository.deploy_keys.is_empty())
                .map(|(name, _)| name.clone())
                .collect(),
        }
    }

    /// Returns the resources the owner declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let mut resources = Vec::new();
        if let Some(organization) = &self.organization {
            resources.push((Kind::Organization, fields(organization)));
        }
        for (user, member) in &self.members {
            let kind = Kind::Membership { user: user.clone() };
            resources.push((kind, fields(member)));
        }
        for (name, repository) in &self.repositories {
            let kind = Kind::Repository { name: name.clone() };
            let settings = repository.settings.over(&self.repository);
            resources.push((kind, fields(&settings)));
            for (title, key) in &repository.deploy_keys {
                let kind = Kind::DeployKey {
                    repository: name.clone(),
                    title: title.clone(),
                };
                resources.push((kind, fields(key)));
            }
        }
        resources
    }
}

/// Returns `value`, GitHub's answer, read as `T` ([`http::read`]).
fn read<T: Answer>(value: Json) -> Reply<(T, Unseen)> {
    http::read(value)
        .map_err(|error| Rejected::unanswered(format!("failed to read the answer: {error}")))
}

/// A user, or an owner, as GitHub answers it. An owner or the token's user is looked up and not
/// held: the members of its answer are not reported.
#[derive(Debug, Deserialize)]
struct UserAnswer {
    login: String,
    r#type: Option<String>,
}

impl UserAnswer {
    /// Returns whether GitHub holds the owner as an organization.
    fn is_organization(&self) -> bool {
        self.r#type.as_deref() == Some("Organization")
    }
}

impl Answer for UserAnswer {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "id", "node_id", "name", "email", "avatar_url", "gravatar_id", "url", "html_url",
        "followers_url", "following_url", "gists_url", "starred_url", "subscriptions_url",
        "organizations_url", "repos_url", "events_url", "received_events_url", "site_admin",
        "starred_at", "user_view_type",
    ];
}

/// Returns the `T` a member holds, or its default where GitHub holds `null` or leaves it out.
fn or_default<'de, T: Deserialize<'de> + Default, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// What GitHub's 403 and 422 answers say that a change reacts to. The texts are read here and
/// nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// 422: the visibility asked is the one the repository holds.
    Unchanged,
    /// 422: another operation on the repository is still running.
    Busy,
}

/// Why a request did not succeed: the failure it stands for, the status of GitHub's answer
/// (none when no answer was read), and what a 403 or 422 says.
#[derive(Debug)]
struct Rejected {
    status: Option<u16>,
    failure: Failure,
    refusal: Option<Refusal>,
}

impl Rejected {
    /// Returns the refusal of `message`, which no answer of GitHub's accompanies.
    fn refused(message: impl Into<String>) -> Rejected {
        Rejected {
            status: None,
            failure: Failure::Refused(message.into()),
            refusal: None,
        }
    }

    /// Returns the failure of a request GitHub did not answer, or answered in a body locket
    /// cannot read.
    fn unanswered(message: impl Into<String>) -> Rejected {
        Rejected {
            status: None,
            failure: Failure::Unknown(message.into()),
            refusal: None,
        }
    }

    /// Returns GitHub's error answer `source` as one of: a rate limit, with the wait it states
    /// ([`limit`]); a 403 or 422 and what it says ([`Refusal`]); any other status as
    /// [`Failure::answered`] reads it. The message is the status, GitHub's message and the
    /// messages of its errors.
    fn answered(source: &GitHubError) -> Rejected {
        let status = source.status_code.as_u16();
        let text = said(source);
        let lower = text.to_lowercase();
        let message = format!("{status}: {text}");
        let failure = match limit(status, source.headers.as_ref(), &lower) {
            Some(after) => Failure::Limited {
                after: Some(after),
                message,
            },
            None => Failure::answered(status, message),
        };
        let refusal = match (&failure, status) {
            (Failure::Refused(_), 422) if lower.contains("visibility is already") => {
                Some(Refusal::Unchanged)
            }
            (Failure::Refused(_), 422) if lower.contains("still in progress") => {
                Some(Refusal::Busy)
            }
            _ => None,
        };
        Rejected {
            status: Some(status),
            failure,
            refusal,
        }
    }

    /// Returns whether GitHub said `refusal`.
    fn is(&self, refusal: Refusal) -> bool {
        self.refusal == Some(refusal)
    }
}

/// Returns the message of `source` with the messages of its `errors`, which hold what a 422
/// found wanting.
fn said(source: &GitHubError) -> String {
    let details: Vec<String> = source.errors.iter().flatten().filter_map(detail).collect();
    if details.is_empty() {
        source.message.clone()
    } else {
        format!("{}: {}", source.message, details.join("; "))
    }
}

/// Returns what one of GitHub's `errors` says: its text, its message, or its field and code.
fn detail(error: &Json) -> Option<String> {
    match error {
        Json::String(text) => Some(text.clone()),
        Json::Object(object) => match object.get("message").and_then(Json::as_str) {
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

/// Returns the wait GitHub states of an answer when it is a rate limit, and none otherwise.
/// A rate limit is a 403 or 429 that carries `Retry-After` in seconds, or `X-RateLimit-Remaining`
/// of zero with `X-RateLimit-Reset` in epoch seconds, or whose lowercased `text` names a rate
/// limit; one that states no wait is waited out for [`SECONDARY`]. The wait lies within
/// [`LEAST`] and [`LONGEST`].
fn limit(status: u16, headers: Option<&::http::HeaderMap>, text: &str) -> Option<Duration> {
    if !matches!(status, 403 | 429) {
        return None;
    }
    let number =
        |name: &str| -> Option<u64> { headers?.get(name)?.to_str().ok()?.trim().parse().ok() };
    let retry = number("retry-after").map(Duration::from_secs);
    let reset = number("x-ratelimit-remaining")
        .filter(|remaining| *remaining == 0)
        .and(number("x-ratelimit-reset"))
        .and_then(|epoch| UNIX_EPOCH.checked_add(Duration::from_secs(epoch)))
        .map(|at| at.duration_since(SystemTime::now()).unwrap_or_default());
    let stated = retry.or(reset);
    (stated.is_some() || status == 429 || text.contains("rate limit"))
        .then(|| stated.unwrap_or(SECONDARY).clamp(LEAST, LONGEST))
}

impl http::Attempt for Rejected {
    fn status(&self) -> Option<u16> {
        self.status
    }

    fn is_limited(&self) -> bool {
        matches!(self.failure, Failure::Limited { .. })
    }

    fn after(&self) -> Option<Duration> {
        match self.failure {
            Failure::Limited { after, .. } => after,
            _ => None,
        }
    }

    /// Returns whether GitHub holds no such object.
    fn is_absent(&self) -> bool {
        matches!(self.failure, Failure::Absent(_))
    }
}

impl From<Rejected> for Failure {
    fn from(rejected: Rejected) -> Failure {
        rejected.failure
    }
}

impl From<octocrab::Error> for Rejected {
    /// Reads GitHub's error answer as [`Rejected::answered`] does, and any other error, a lost
    /// connection or a body that is no JSON, as no answer.
    fn from(error: octocrab::Error) -> Rejected {
        match error {
            octocrab::Error::GitHub { source, .. } => Rejected::answered(&source),
            other => Rejected::unanswered(other.to_string()),
        }
    }
}

/// A request's result.
type Reply<T> = Result<T, Rejected>;

/// What an owner's file names of what GitHub lists too widely to read whole: the objects a read
/// looks for beyond the lists.
#[derive(Debug, Clone, Default)]
pub(crate) struct Scope {
    /// Whether the file states the organization's settings.
    organization: bool,
    /// The logins it states members of, as it spells them: an invitation not yet accepted is in
    /// no list of members.
    members: Vec<String>,
    /// The repositories it states deploy keys of.
    keyed: Vec<String>,
}

/// One account's client: octocrab, authenticated as the provider's token, its owner, the token's
/// pace, and the [`Scope`] of its reads.
#[derive(Clone)]
pub(crate) struct Client {
    crab: Octocrab,
    login: String,
    pace: Pace,
    scope: Scope,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("github::Client")
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of the owner `login` with `token`, its writes kept to [`PACE`].
    pub(crate) fn new(login: &str, token: SecretString) -> Client {
        Client {
            pace: PACE.clone(),
            ..Client::at(login, token, &api())
        }
    }

    /// Returns the client of the owner `login` against the API at `api`, bounded and naming
    /// locket as [`crate::http::client`] does, its writes unpaced. octocrab sends each request
    /// once; [`Client::again`] sends one again as [`http::retry`] says.
    pub(crate) fn at(login: &str, token: SecretString, api: &str) -> Client {
        let crab = Octocrab::builder()
            .base_uri(api)
            .expect("an API address is a URI")
            .personal_token(token)
            .add_header(USER_AGENT, http::agent())
            .add_header(ACCEPT, String::from("application/vnd.github+json"))
            .add_retry_config(RetryConfig::None)
            .set_connect_timeout(Some(CONNECT))
            .set_read_timeout(Some(REQUEST))
            .set_write_timeout(Some(REQUEST))
            .build()
            .expect("a client of a rustls connector with the Mozilla roots builds");
        Client {
            crab,
            login: login.to_owned(),
            pace: Pace::default(),
            scope: Scope::default(),
        }
    }

    /// Returns the client limited to reading what `scope` names.
    pub(crate) fn scoped(self, scope: Scope) -> Client {
        Client { scope, ..self }
    }

    /// Makes `call`, a request of `method`, as [`http::retry`] says of what GitHub answered,
    /// each write kept to the token's pace.
    async fn again<T, F: Future<Output = Reply<T>>>(
        &self,
        method: &Method,
        call: impl Fn() -> F,
    ) -> Reply<T> {
        http::retry(method, &self.pace, call).await
    }

    /// Sends `body`, when given, as `method` to `route`, and returns GitHub's answer as JSON:
    /// `null` where it holds no body.
    async fn request(&self, method: &Method, route: &str, body: Option<&Json>) -> Reply<Json> {
        let uri = format!("/{route}");
        self.again(method, || async {
            let builder = Builder::new().method(method.clone()).uri(uri.as_str());
            let request = self.crab.build_request(builder, body)?;
            let response = self.crab.execute(request).await?;
            let response = octocrab::map_github_error(response).await?;
            let text = self.crab.body_to_string(response).await?;
            if text.trim().is_empty() {
                return Ok(Json::Null);
            }
            serde_json::from_str(&text).map_err(|error| {
                Rejected::unanswered(format!("failed to read the answer: {error}"))
            })
        })
        .await
    }

    /// Returns the object at `route` as `T`, with the paths of its unread members.
    async fn fetch<T: Answer>(&self, route: &str) -> Reply<(T, Unseen)> {
        read(self.request(&Method::GET, route, None).await?)
    }

    /// Returns the object at `route` as `T`, or `None` when GitHub holds none.
    async fn find<T: Answer>(&self, route: &str) -> Reply<Option<(T, Unseen)>> {
        match self.fetch(route).await {
            Ok(found) => Ok(Some(found)),
            Err(rejected) if rejected.is_absent() => Ok(None),
            Err(rejected) => Err(rejected),
        }
    }

    /// Sets `body` on the object at `route`, and returns GitHub's answer.
    async fn patch(&self, route: &str, body: &Json) -> Reply<Json> {
        self.request(&Method::PATCH, route, Some(body)).await
    }

    /// Returns every object of the list at `route` as `T`, following its `Link` header page by
    /// page, with the paths of their unread members.
    async fn list<T: Answer>(&self, route: &str) -> Reply<(Vec<T>, Unseen)> {
        let joint = if route.contains('?') { '&' } else { '?' };
        let route = format!("/{route}{joint}per_page=100");
        let items = self
            .again(&Method::GET, || async {
                let first: Page<Json> = self.crab.get(route.as_str(), None::<&()>).await?;
                Ok(self.crab.all_pages(first).await?)
            })
            .await?;
        read(Json::Array(items))
    }

    /// Returns the owner `login`, or `None` when GitHub holds none.
    async fn owner(&self, login: &str) -> Reply<Option<UserAnswer>> {
        let owner = self.find::<UserAnswer>(&format!("users/{login}")).await?;
        Ok(owner.map(|(owner, _)| owner))
    }

    /// Returns the owner `login` as GitHub holds it, or refuses where it holds none.
    async fn held_owner(&self, login: &str) -> Reply<UserAnswer> {
        self.owner(login)
            .await?
            .ok_or_else(|| Rejected::refused(format!("owner `{login}` not found")))
    }

    /// Returns whether the owner `login` is an organization.
    async fn is_organization(&self, login: &str) -> Reply<bool> {
        Ok(self.held_owner(login).await?.is_organization())
    }

    /// Returns the repositories of `owner`, the client's login: the organization's, or the
    /// token's user's own.
    async fn repositories(&self, owner: &UserAnswer) -> Reply<(Vec<RepositoryAnswer>, Unseen)> {
        let login = self.login.as_str();
        if owner.is_organization() {
            return self.list(&format!("orgs/{login}/repos?type=all")).await;
        }
        let (token, _): (UserAnswer, _) = self.fetch("user").await?;
        if token.login != owner.login {
            return Err(Rejected::refused(format!(
                "token of `{}` not permitted to list repositories of user `{login}`",
                token.login
            )));
        }
        self.list("user/repos?affiliation=owner").await
    }

    /// Returns the refusal of an organization's kind of an owner that is a user.
    fn not_organization(&self) -> Rejected {
        Rejected::refused(format!("`{}` is a user, not an organization", self.login))
    }

    /// Returns what the account holds: see [`Provider::read`]. The repositories listed are the
    /// organization's, or the token's user's own, so each is the owner's.
    async fn listing(&self, scope: &[&Kind]) -> Reply<Listing> {
        let login = self.login.as_str();
        let keyed: BTreeSet<&str> = scope
            .iter()
            .filter_map(|kind| match kind {
                Kind::DeployKey { repository, .. } => Some(repository.as_str()),
                _ => None,
            })
            .collect();
        let mut listing = Listing::default();
        let owner = self.held_owner(login).await?;
        if owner.is_organization() {
            let (organization, unseen): (OrganizationAnswer, _) =
                self.fetch(&format!("orgs/{login}")).await?;
            let id = organization.id.to_string();
            listing.listed.push(organization.listed(id));
            listing.unseen.extend(unseen);
            let users: Vec<&str> = scope
                .iter()
                .filter_map(|kind| match kind {
                    Kind::Membership { user } => Some(user.as_str()),
                    _ => None,
                })
                .collect();
            let (members, unseen) = self.members(login, &users).await?;
            listing.unseen.extend(unseen);
            listing.listed.extend(
                members
                    .into_iter()
                    .map(|(user, role)| membership_listed(login, &user, role)),
            );
        } else if scope
            .iter()
            .any(|kind| matches!(kind, Kind::Organization | Kind::Membership { .. }))
        {
            return Err(self.not_organization());
        }
        let (repositories, unseen) = self.repositories(&owner).await?;
        listing.unseen.extend(unseen);
        for repository in repositories {
            let name = repository.name.clone();
            listing.listed.push(repository.listed());
            if keyed.contains(name.as_str()) {
                let (keys, unseen) = self.keys(&name).await?;
                listing.unseen.extend(unseen);
                listing
                    .listed
                    .extend(keys.into_iter().map(|key| key.listed(&name)));
            }
        }
        Ok(listing)
    }

    /// Sets `fields` of `kind`, held as `id`, and returns it as GitHub holds it: an
    /// organization and a membership as GitHub answers the change, a repository read again. A
    /// change's answer reports no unread member; the next read does.
    async fn change(&self, kind: &Kind, id: &str, fields: &Fields<Json>) -> Reply<Listed> {
        let login = &self.login;
        let settings: Map<String, Json> = fields.clone().into_iter().collect();
        match kind {
            Kind::Organization => {
                let organization = self.set_organization(&settings).await?;
                Ok(organization.listed(id.to_owned()))
            }
            Kind::Membership { user } => {
                let member = serde_json::from_value(Json::Object(settings)).map_err(|error| {
                    Rejected::refused(format!("failed to read the membership: {error}"))
                })?;
                let membership = self.set_membership(user, &member).await?;
                Ok(membership_listed(login, user, membership.role))
            }
            Kind::Repository { name } => {
                self.edit(name, &settings).await?;
                Ok(self.repository(name).await?.listed())
            }
            Kind::DeployKey { .. } => {
                unreachable!(
                    "every field of a deploy key only a new one takes (`Info::replaced_by`)"
                )
            }
        }
    }

    /// Deletes `kind`, held as `id`: see [`Provider::delete`].
    async fn remove(&self, kind: &Kind, id: &str) -> Reply<()> {
        match kind {
            Kind::Organization => {
                unreachable!("an organization exists with its owner (`Exists::WithParent`)")
            }
            Kind::Repository { .. } => {
                unreachable!(
                    "a repository is archived where it would be deleted (`Removal::Archive`)"
                )
            }
            Kind::Membership { user } => self.remove_membership(user).await,
            Kind::DeployKey { repository, .. } => self.remove_key(repository, id).await,
        }
    }
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::Forge(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists an organization's settings and members, the owner's repositories, and the deploy
    /// keys of each repository `scope` names a key of, with the paths of the answers' members
    /// locket does not read. An owner GitHub does not hold fails the read.
    async fn read(&self, scope: &[&Kind]) -> Call<Listing> {
        Ok(self.listing(scope).await?)
    }

    /// Creates `kind` with `fields`, and returns it as GitHub holds it. A repository is created
    /// private, then given its declared fields, and read again until GitHub finds it.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        Ok(match kind {
            Kind::Organization => {
                unreachable!("an organization exists with its owner (`Exists::WithParent`)")
            }
            Kind::Membership { .. } => self.change(kind, "", fields).await?,
            Kind::Repository { name } => {
                let settings = fields.clone().into_iter().collect();
                self.create_repository(name, &settings).await?;
                http::found(|| self.repository(name)).await?.listed()
            }
            Kind::DeployKey { repository, title } => {
                let key =
                    serde_json::from_value(Json::Object(fields.clone().into_iter().collect()))
                        .map_err(|error| {
                            Rejected::refused(format!("failed to read the deploy key: {error}"))
                        })?;
                self.create_key(repository, title, &key)
                    .await?
                    .listed(repository)
            }
        })
    }

    /// Sets `fields` of `kind`, held as `held`, and returns it as GitHub holds it.
    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        Ok(self.change(kind, &held.id, fields).await?)
    }

    /// Deletes `kind`, held as `id`: a membership, which cancels an invitation not yet accepted,
    /// or a deploy key. GitHub holding none is [`Failure::Absent`].
    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        self.remove(kind, id).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
