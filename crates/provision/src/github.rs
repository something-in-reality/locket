//! `github`: the organizations, memberships, repositories and deploy keys of an owner.
//!
//! An account is an owner, a user or an organization, `services/github/<login>/`. Its
//! `default.toml` holds the organization's settings, its members and the settings every
//! repository of the owner shares; each other `<name>.toml` is the repository `<name>`, its own
//! settings over the shared ones, and its deploy keys. The provider's token,
//! `services/github/token.secret`, is a personal access token that reaches every owner; GitHub
//! says whether an owner is the token's user or an organization. A field the declaration leaves
//! out is GitHub's.
//!
//! ```toml
//! # services/github/012-dev/default.toml
//! [organization]
//! blog = "012.dev"
//!
//! [members.something-in-reality]
//! role = "admin"
//!
//! [repository]
//! visibility = "private"
//!
//! # services/github/012-dev/website.toml
//! description = "012.dev"
//!
//! [deploy-keys."deploy"]
//! key       = "ssh-ed25519 AAAA..."
//! read_only = true
//! ```
//!
//! A repository is archived, never deleted.
//!
//! Every request is sent again as [`http::retry`] says: a rate limit, a 403 or 429 with
//! `Retry-After` or with `X-RateLimit-Remaining` at zero until `X-RateLimit-Reset`, is waited out
//! as GitHub states, and writes keep GitHub's gap of one second. Each answer is read as a type
//! that names the members belmont reads and the members it ignores; the rest are reported unread.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ::http::header::{ACCEPT, USER_AGENT};
use ::http::request::Builder;
use backon::{ExponentialBuilder, Retryable as _};
use octocrab::service::middleware::retry::RetryConfig;
use octocrab::{GitHubError, Octocrab, Page};
use reqwest::Method;
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::http::{self, AGENT, CONNECT, Call, Failure, Pace, REQUEST, Unseen};
use crate::kind::{self, Effects, Exists, Info, Removal, Step};
use crate::plan::{Fields, Listed, Listing, fields};
use crate::provider::Provider;
use crate::resource::Kind as ResourceKind;

/// GitHub's REST API.
const API: &str = "https://api.github.com/";

/// How a visibility change is asked again while GitHub finishes another operation on the
/// repository: after a second, doubled to eight seconds, for a minute in all.
const BUSY: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(8))
    .without_max_times()
    .with_total_delay(Some(Duration::from_secs(60)));

/// How long a secondary rate limit that states no wait is waited out: GitHub asks for at least a
/// minute.
const SECONDARY: Duration = Duration::from_secs(60);

/// The shortest wait after a rate limit, which keeps a stated wait that has already passed from
/// sending the request again at once.
const LEAST: Duration = Duration::from_secs(1);

/// The longest wait read from a rate limit: GitHub's primary limits reset within the hour.
const LONGEST: Duration = Duration::from_secs(60 * 60);

/// The organization field GitHub takes of an enterprise plan only.
const INTERNAL: &str = "members_can_create_internal_repositories";

/// A repository's visibility: `public`, `private` or `internal`.
const VISIBILITY: &str = "visibility";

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
    /// deploy key by its type and base64, an organization's internal-repositories flag that its
    /// plan does not hold, and any other value by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (self, held) {
            (Kind::DeployKey { .. }, Some(Json::String(held))) if field == "key" => {
                match declared.as_str().and_then(key_tokens) {
                    Some(declared) => key_tokens(held) == Some(declared),
                    None => declared.as_str() == Some(held.as_str()),
                }
            }
            (Kind::Organization, None) => field == INTERNAL,
            (_, held) => held == Some(declared),
        }
    }

    /// Returns what the plan and the pass know of the kind. An organization exists with its
    /// owner; a repository is archived, never deleted, and a change of its visibility, which
    /// detaches its forks or discloses it, is asked; GitHub changes none of a deploy key's fields.
    fn info(&self) -> &'static Info {
        const ORGANIZATION: Info = Info {
            exists: Exists::WithParent,
            ..Info::new(Step::Organization)
        };
        const MEMBERSHIP: Info = Info::new(Step::Membership);
        const REPOSITORY: Info = Info {
            exists: Exists::OnRequest(Removal::Archive),
            asked: &[VISIBILITY],
            effects: Effects {
                remove: "archives the repository; GitHub keeps it",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Repository)
        };
        const DEPLOY_KEY: Info = Info {
            replaced_by: &["key", "read_only"],
            ..Info::new(Step::DeployKey)
        };
        match self {
            Kind::Organization => &ORGANIZATION,
            Kind::Membership { .. } => &MEMBERSHIP,
            Kind::Repository { .. } => &REPOSITORY,
            Kind::DeployKey { .. } => &DEPLOY_KEY,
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

impl Owner {
    /// Returns the owner holding `repositories`, each by name.
    pub(crate) fn with(
        mut self,
        repositories: impl IntoIterator<Item = (String, RepositoryTable)>,
    ) -> Owner {
        self.repositories.extend(repositories);
        self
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

/// A GitHub object, read as the members belmont reads of it.
trait Answer: DeserializeOwned {
    /// The members GitHub documents of the object that belmont reads nothing of: `Self` names
    /// none of them, and none is reported unread.
    const IGNORED: &'static [&'static str];

    /// Returns `value`, GitHub's answer, read as `Self`, with the path of each member that
    /// neither `Self` nor [`Answer::IGNORED`] names, spelled as [`http::parse`] spells it.
    fn read(mut value: Json) -> Reply<(Self, Unseen)> {
        ignore(&mut value, Self::IGNORED);
        http::parse(value)
            .map_err(|error| Rejected::unanswered(format!("reading the answer: {error}")))
    }
}

/// A list of objects, each read as `T`.
impl<T: Answer> Answer for Vec<T> {
    const IGNORED: &'static [&'static str] = T::IGNORED;
}

/// Removes the members `names` names from `value`, an object, or from each object of an array.
fn ignore(value: &mut Json, names: &[&str]) {
    match value {
        Json::Object(object) => object.retain(|member, _| !names.contains(&member.as_str())),
        Json::Array(items) => items.iter_mut().for_each(|item| ignore(item, names)),
        _ => {}
    }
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

/// An organization as GitHub answers it, in the members belmont reads, which it holds as they
/// serialize: a string or flag GitHub holds as `null` is held as `""` or `false`. `plan` is read
/// whole, for its name.
#[derive(Debug, Deserialize, Serialize)]
struct OrganizationAnswer {
    #[serde(skip_serializing)]
    id: u64,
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
    #[serde(default, skip_serializing)]
    plan: Json,
}

/// Returns the `T` a member holds, or its default where GitHub holds `null` or leaves it out.
fn or_default<'de, T: Deserialize<'de> + Default, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

impl OrganizationAnswer {
    /// Returns whether the organization is on an enterprise plan.
    fn is_enterprise(&self) -> bool {
        self.plan["name"].as_str() == Some("enterprise")
    }

    /// Returns the organization as listed, held as `id`. The internal-repositories flag exists on
    /// an enterprise plan only, and off it is not held.
    fn listed(&self, id: String) -> Listed {
        let mut held = fields(self);
        if !self.is_enterprise() {
            held.remove(INTERNAL);
        }
        Listed {
            kind: ResourceKind::Github(Kind::Organization),
            id,
            fields: held,
        }
    }
}

impl Answer for OrganizationAnswer {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        // Identity and state GitHub derives.
        "login", "node_id", "url", "html_url", "avatar_url", "repos_url", "events_url",
        "hooks_url", "issues_url", "members_url", "public_members_url", "type", "is_verified",
        "created_at", "updated_at", "archived_at",
        // Counts.
        "public_repos", "public_gists", "followers", "following", "total_private_repos",
        "owned_private_repos", "private_gists", "disk_usage", "collaborators",
        // Profile fields belmont does not manage.
        "company", "location", "email", "twitter_username",
        // Settings belmont does not manage.
        "default_repository_permission", "default_repository_branch",
        "two_factor_requirement_enabled", "members_allowed_repository_creation_type",
        "members_can_create_pages", "members_can_create_public_pages",
        "members_can_create_private_pages", "members_can_delete_repositories",
        "members_can_change_repo_visibility", "members_can_invite_outside_collaborators",
        "members_can_delete_issues", "display_commenter_full_name_setting_enabled",
        "readers_can_create_discussions", "members_can_create_teams",
        "members_can_view_dependency_insights", "members_can_fork_private_repositories",
        "web_commit_signoff_required", "deploy_keys_enabled_for_repositories",
        "secret_scanning_push_protection_custom_link",
        // Code security defaults for new repositories, which GitHub replaced with code security
        // configurations.
        "advanced_security_enabled_for_new_repositories",
        "dependabot_alerts_enabled_for_new_repositories",
        "dependabot_security_updates_enabled_for_new_repositories",
        "dependency_graph_enabled_for_new_repositories",
        "secret_scanning_enabled_for_new_repositories",
        "secret_scanning_push_protection_enabled_for_new_repositories",
    ];
}

/// A membership as GitHub answers it, in the member belmont reads.
#[derive(Debug, Deserialize)]
struct MembershipAnswer {
    role: String,
}

impl Answer for MembershipAnswer {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "url", "state", "direct_membership", "enterprise_teams_providing_indirect_membership",
        "organization_url", "organization", "user", "permissions",
    ];
}

/// A repository as GitHub answers it, in the members belmont reads: a list's answer and a
/// repository's own.
#[derive(Debug, Deserialize)]
struct RepositoryAnswer {
    id: u64,
    name: String,
    description: Option<String>,
    private: Option<bool>,
    visibility: Option<String>,
    has_issues: Option<bool>,
    has_projects: Option<bool>,
    has_wiki: Option<bool>,
    archived: Option<bool>,
}

impl RepositoryAnswer {
    /// Returns the repository as listed: `description` as `""` where GitHub holds none, and
    /// `visibility` as `private` states it where GitHub names none.
    fn listed(self) -> Listed {
        let private = self.private;
        let visibility = self.visibility.or_else(|| {
            private.map(|private| String::from(if private { "private" } else { "public" }))
        });
        let description = Json::from(self.description.unwrap_or_default());
        let held = [
            ("description", Some(description)),
            (VISIBILITY, visibility.map(Json::from)),
            ("has_issues", self.has_issues.map(Json::from)),
            ("has_projects", self.has_projects.map(Json::from)),
            ("has_wiki", self.has_wiki.map(Json::from)),
            ("archived", self.archived.map(Json::from)),
        ];
        Listed {
            kind: ResourceKind::Github(Kind::Repository { name: self.name }),
            id: self.id.to_string(),
            fields: held
                .into_iter()
                .filter_map(|(field, value)| Some((field.to_owned(), value?)))
                .collect(),
        }
    }
}

impl Answer for RepositoryAnswer {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        // Identity, ownership and state GitHub derives.
        "node_id", "full_name", "owner", "fork", "disabled", "permissions", "role_name",
        "temp_clone_token", "license", "code_of_conduct", "organization", "parent", "source",
        "template_repository", "master_branch", "anonymous_access_enabled", "language", "size",
        "created_at", "updated_at", "pushed_at",
        // Counts.
        "forks", "forks_count", "open_issues", "open_issues_count", "watchers",
        "watchers_count", "stargazers_count", "subscribers_count", "network_count",
        // The address of the repository and of each of its resources.
        "url", "html_url", "git_url", "ssh_url", "clone_url", "svn_url", "mirror_url",
        "archive_url", "assignees_url", "blobs_url", "branches_url", "collaborators_url",
        "comments_url", "commits_url", "compare_url", "contents_url", "contributors_url",
        "deployments_url", "downloads_url", "events_url", "forks_url", "git_commits_url",
        "git_refs_url", "git_tags_url", "hooks_url", "issue_comment_url", "issue_events_url",
        "issues_url", "keys_url", "labels_url", "languages_url", "merges_url",
        "milestones_url", "notifications_url", "pulls_url", "releases_url",
        "stargazers_url", "statuses_url", "subscribers_url", "subscription_url", "tags_url",
        "teams_url", "trees_url",
        // Settings belmont does not manage.
        "homepage", "default_branch", "is_template", "topics", "has_pages", "has_downloads",
        "has_discussions", "has_pull_requests", "pull_request_creation_policy",
        "allow_forking", "web_commit_signoff_required", "allow_merge_commit",
        "allow_squash_merge", "allow_rebase_merge", "allow_auto_merge", "allow_update_branch",
        "delete_branch_on_merge", "use_squash_pr_title_as_default", "squash_merge_commit_title",
        "squash_merge_commit_message", "merge_commit_title", "merge_commit_message",
        "security_and_analysis", "custom_properties",
    ];
}

/// A deploy key as GitHub answers it, in the members belmont reads.
#[derive(Debug, Deserialize)]
struct KeyAnswer {
    id: u64,
    title: String,
    key: String,
    read_only: bool,
}

impl KeyAnswer {
    /// Returns the key of the repository `repository` as listed: its type and base64, and
    /// whether it is read-only.
    fn listed(self, repository: &str) -> Listed {
        let text = match key_tokens(&self.key) {
            Some((kind, data)) => format!("{kind} {data}"),
            None => self.key.trim().to_owned(),
        };
        Listed {
            kind: ResourceKind::Github(Kind::DeployKey {
                repository: repository.to_owned(),
                title: self.title,
            }),
            id: self.id.to_string(),
            fields: Fields::from([
                (String::from("key"), Json::from(text)),
                (String::from("read_only"), Json::from(self.read_only)),
            ]),
        }
    }
}

impl Answer for KeyAnswer {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "url", "verified", "created_at", "added_by", "last_used", "enabled",
    ];
}

/// Returns a key's type and base64, which identify it: its comment and the whitespace around
/// the tokens are not part of the key.
fn key_tokens(key: &str) -> Option<(&str, &str)> {
    let mut tokens = key.split_whitespace();
    Some((tokens.next()?, tokens.next()?))
}

/// Returns the membership of `user` in the organization `login`, of `role`, as listed.
fn membership_listed(login: &str, user: &str, role: &str) -> Listed {
    Listed {
        kind: ResourceKind::Github(Kind::Membership {
            user: user.to_owned(),
        }),
        id: format!("{login}/{user}"),
        fields: Fields::from([(String::from("role"), Json::from(role))]),
    }
}

/// What GitHub's 403 and 422 answers say that a change reacts to. The texts are read here and
/// nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// 403: the repository is archived, and GitHub holds it read-only.
    Archived,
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

    /// Returns the failure of a request GitHub did not answer, or answered in a body belmont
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
            (Failure::Refused(_), 403) if lower.contains("archived") => Some(Refusal::Archived),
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

    /// Returns whether GitHub holds no such object.
    fn is_absent(&self) -> bool {
        matches!(self.failure, Failure::Absent(_))
    }

    /// Returns the rejection with its failure's message replaced by `message`'s.
    fn map(self, message: impl FnOnce(String) -> String) -> Rejected {
        Rejected {
            failure: self.failure.map(message),
            ..self
        }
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

/// One account's client: octocrab, authenticated as the provider's token, its owner, and the
/// token's pace.
#[derive(Clone)]
pub(crate) struct Client {
    crab: Octocrab,
    login: String,
    pace: Pace,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("github::Client")
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of the owner `login` with `token`, its writes kept to `pace`.
    pub(crate) fn new(login: &str, token: SecretString, pace: Pace) -> Client {
        Client {
            pace,
            ..Client::at(login, token, API)
        }
    }

    /// Returns the client of the owner `login` against the API at `api`, bounded and naming
    /// belmont as [`crate::http::client`] does, its writes unpaced. octocrab sends each request
    /// once; [`Client::again`] sends one again as [`http::retry`] says.
    pub(crate) fn at(login: &str, token: SecretString, api: &str) -> Client {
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
            login: login.to_owned(),
            pace: Pace::default(),
        }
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
            serde_json::from_str(&text)
                .map_err(|error| Rejected::unanswered(format!("reading the answer: {error}")))
        })
        .await
    }

    /// Returns the object at `route` as `T`, with the paths of its unread members.
    async fn fetch<T: Answer>(&self, route: &str) -> Reply<(T, Unseen)> {
        T::read(self.request(&Method::GET, route, None).await?)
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
        <Vec<T>>::read(Json::Array(items))
    }

    /// Returns the owner `login`, or `None` when GitHub holds none.
    async fn owner(&self, login: &str) -> Reply<Option<UserAnswer>> {
        let owner = self.find::<UserAnswer>(&format!("users/{login}")).await?;
        Ok(owner.map(|(owner, _)| owner))
    }

    /// Returns whether the owner `login` is an organization.
    async fn is_organization(&self, login: &str) -> Reply<bool> {
        let owner = self
            .owner(login)
            .await?
            .ok_or_else(|| Rejected::refused(format!("GitHub holds no owner `{login}`")))?;
        Ok(owner.is_organization())
    }

    /// Returns the members of the organization `login`, listed by role, and those `scope` names
    /// that the lists lack: an invitation not yet accepted is a membership, held as the role it
    /// was sent with. A user is named as `scope` spells it, in whatever case GitHub lists it.
    async fn members(&self, login: &str, scope: &[&Kind]) -> Reply<Listing> {
        let mut known: BTreeMap<String, &str> = BTreeMap::new();
        for kind in scope {
            if let Kind::Membership { user } = kind {
                known.entry(user.to_lowercase()).or_insert(user.as_str());
            }
        }
        let listed = |user: &str, role: &str| membership_listed(login, user, role);
        let mut members = Listing::default();
        let mut seen = BTreeSet::new();
        for role in ["admin", "member"] {
            let route = format!("orgs/{login}/members?role={role}");
            let (users, unseen): (Vec<UserAnswer>, _) = self.list(&route).await?;
            members.unseen.extend(unseen);
            for user in users {
                let lower = user.login.to_lowercase();
                let spelled = known.get(&lower).copied().unwrap_or(user.login.as_str());
                members.listed.push(listed(spelled, role));
                seen.insert(lower);
            }
        }
        for (lower, user) in known {
            if seen.contains(&lower) {
                continue;
            }
            let route = format!("orgs/{login}/memberships/{user}");
            if let Some((membership, unseen)) = self.find::<MembershipAnswer>(&route).await? {
                members.unseen.extend(unseen);
                members.listed.push(listed(user, &membership.role));
            }
        }
        Ok(members)
    }

    /// Returns the deploy keys of the owner's repository `name`.
    async fn keys(&self, name: &str) -> Reply<Listing> {
        let route = format!("repos/{}/{name}/keys", self.login);
        let (keys, unseen): (Vec<KeyAnswer>, _) = self.list(&route).await?;
        Ok(Listing {
            listed: keys.into_iter().map(|key| key.listed(name)).collect(),
            unseen,
        })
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
        let owner = self
            .owner(login)
            .await?
            .ok_or_else(|| Rejected::refused(format!("GitHub holds no owner `{login}`")))?;
        let (repositories, unseen): (Vec<RepositoryAnswer>, _) = if owner.is_organization() {
            let (organization, unseen): (OrganizationAnswer, _) =
                self.fetch(&format!("orgs/{login}")).await?;
            let id = organization.id.to_string();
            listing.listed.push(organization.listed(id));
            listing.unseen.extend(unseen);
            listing.extend([self.members(login, scope).await?]);
            self.list(&format!("orgs/{login}/repos?type=all")).await?
        } else {
            let organization = scope
                .iter()
                .any(|kind| matches!(kind, Kind::Organization | Kind::Membership { .. }));
            if organization {
                return Err(Rejected::refused(format!(
                    "`{login}` is a user, and settings and members are an organization's"
                )));
            }
            let (token, _): (UserAnswer, _) = self.fetch("user").await?;
            if token.login != owner.login {
                return Err(Rejected::refused(format!(
                    "the token is `{}`'s, and lists no repositories of the user `{login}`",
                    token.login
                )));
            }
            self.list("user/repos?affiliation=owner").await?
        };
        listing.unseen.extend(unseen);
        for repository in repositories {
            let name = repository.name.clone();
            listing.listed.push(repository.listed());
            if keyed.contains(name.as_str()) {
                listing.extend([self.keys(&name).await?]);
            }
        }
        Ok(listing)
    }

    /// Archives the repository at `route`, or unarchives it.
    async fn archive(&self, route: &str, archived: bool) -> Reply<()> {
        self.patch(route, &json!({ "archived": archived }))
            .await
            .map(drop)
    }

    /// Sets the visibility of the repository at `route`. GitHub answers a visibility already
    /// held as an unprocessable entity, which is success, and another operation still running
    /// with the same status, which is asked again as [`BUSY`] waits.
    async fn visibility(&self, route: &str, visibility: &str) -> Reply<()> {
        let body = json!({ "visibility": visibility });
        let set = || async {
            match self.patch(route, &body).await {
                Err(rejected) if rejected.is(Refusal::Unchanged) => Ok(()),
                answer => answer.map(drop),
            }
        };
        set.retry(BUSY)
            .when(|rejected: &Rejected| rejected.is(Refusal::Busy))
            .await
    }

    /// Sets `fields` of the owner's repository `name`, in the order GitHub takes them: an
    /// unarchive, the repository's own fields, its visibility, and last an archive.
    async fn edit(&self, name: &str, fields: &Fields<Json>) -> Reply<()> {
        let route = format!("repos/{}/{name}", self.login);
        let mut settings: Map<String, Json> = fields.clone().into_iter().collect();
        let archived = settings
            .remove("archived")
            .and_then(|value| value.as_bool());
        let visibility = settings.remove(VISIBILITY);
        if archived == Some(false) {
            self.archive(&route, false).await?;
        }
        if !settings.is_empty() {
            self.patch(&route, &Json::Object(settings)).await?;
        }
        if let Some(visibility) = visibility.as_ref().and_then(Json::as_str) {
            self.visibility(&route, visibility).await?;
        }
        if archived == Some(true) {
            self.archive(&route, true).await?;
        }
        Ok(())
    }

    /// Runs `call`, a change of the owner's repository `name` or of its keys. When GitHub refuses
    /// it because the repository is archived, unarchives the repository, runs `call` again, and
    /// archives the repository again whatever the call's outcome. A repository that cannot be
    /// unarchived stays archived and the change fails; one that cannot be archived again fails
    /// the change with a message that says it was left unarchived, whether `call` succeeded or
    /// not.
    async fn writable<T>(&self, name: &str, call: impl AsyncFn() -> Reply<T>) -> Reply<T> {
        match call().await {
            Err(rejected) if rejected.is(Refusal::Archived) => {
                let route = format!("repos/{}/{name}", self.login);
                self.archive(&route, false).await.map_err(|rejected| {
                    rejected.map(|message| {
                        format!("the repository is archived, and unarchiving it failed: {message}")
                    })
                })?;
                let done = call().await;
                match (done, self.archive(&route, true).await) {
                    (done, Ok(())) => done,
                    (Ok(_), Err(left)) => Err(left.map(|message| {
                        format!(
                            "the change was made, and the repository was left unarchived, as \
                             archiving it again failed: {message}"
                        )
                    })),
                    (Err(done), Err(left)) => Err(done.map(|message| {
                        format!(
                            "{message}; the repository was left unarchived, as archiving it \
                             again failed: {}",
                            left.failure.message()
                        )
                    })),
                }
            }
            done => done,
        }
    }

    /// Returns the owner's repository `name` as GitHub holds it, read again.
    async fn repository(&self, name: &str) -> Reply<Listed> {
        let (repository, _): (RepositoryAnswer, _) =
            self.fetch(&format!("repos/{}/{name}", self.login)).await?;
        Ok(repository.listed())
    }

    /// Creates the owner's repository `name`, private, in the organization or as the token's
    /// user, then sets `fields` as an edit does.
    async fn create_repository(&self, name: &str, fields: &Fields<Json>) -> Reply<()> {
        let login = self.login.as_str();
        let route = if self.is_organization(login).await? {
            format!("orgs/{login}/repos")
        } else {
            String::from("user/repos")
        };
        let body = json!({ "name": name, "private": true });
        self.request(&Method::POST, &route, Some(&body)).await?;
        self.edit(name, fields).await
    }

    /// Creates the deploy key `title` of the owner's repository `repository` from `fields`, and
    /// returns the key GitHub answers.
    async fn create_key(
        &self,
        repository: &str,
        title: &str,
        fields: &Fields<Json>,
    ) -> Reply<Listed> {
        let key = fields
            .get("key")
            .and_then(Json::as_str)
            .ok_or_else(|| Rejected::refused("a deploy key is created from its key"))?;
        let read_only = fields
            .get("read_only")
            .and_then(Json::as_bool)
            .unwrap_or_default();
        let route = format!("repos/{}/{repository}/keys", self.login);
        let body = json!({ "title": title, "key": key, "read_only": read_only });
        let (created, _): (KeyAnswer, Unseen) = self
            .writable(repository, async || -> Reply<_> {
                KeyAnswer::read(self.request(&Method::POST, &route, Some(&body)).await?)
            })
            .await?;
        Ok(created.listed(repository))
    }

    /// Sets `fields` of `kind`, held as `id`, and returns it as GitHub holds it: an
    /// organization and a membership as GitHub answers the change, a repository read again. A
    /// change's answer reports no unread member; the next read does.
    async fn change(&self, kind: &Kind, id: &str, fields: &Fields<Json>) -> Reply<Listed> {
        let login = &self.login;
        match kind {
            Kind::Organization => {
                let route = format!("orgs/{login}");
                let mut settings: Map<String, Json> = fields.clone().into_iter().collect();
                let mut held = None;
                if settings.contains_key(INTERNAL) {
                    let (organization, _): (OrganizationAnswer, _) = self.fetch(&route).await?;
                    if !organization.is_enterprise() {
                        settings.remove(INTERNAL);
                    }
                    held = Some(organization);
                }
                let organization = match held {
                    Some(organization) if settings.is_empty() => organization,
                    _ => {
                        let answer = self.patch(&route, &Json::Object(settings)).await?;
                        OrganizationAnswer::read(answer)?.0
                    }
                };
                Ok(organization.listed(id.to_owned()))
            }
            Kind::Membership { user } => {
                let body = Json::Object(fields.clone().into_iter().collect());
                let route = format!("orgs/{login}/memberships/{user}");
                let answer = self.request(&Method::PUT, &route, Some(&body)).await?;
                let (membership, _) = MembershipAnswer::read(answer)?;
                Ok(membership_listed(login, user, &membership.role))
            }
            Kind::Repository { name } => {
                self.writable(name, async || self.edit(name, fields).await)
                    .await?;
                self.repository(name).await
            }
            Kind::DeployKey { .. } => {
                Err(Rejected::refused("GitHub changes no field of a deploy key"))
            }
        }
    }

    /// Deletes `kind`, held as `id`: see [`Provider::delete`].
    async fn remove(&self, kind: &Kind, id: &str) -> Reply<()> {
        let login = self.login.as_str();
        match kind {
            Kind::Organization | Kind::Repository { .. } => Err(Rejected::refused(format!(
                "belmont deletes no {}",
                <&str>::from(kind)
            ))),
            Kind::Membership { user } => {
                let route = format!("orgs/{login}/memberships/{user}");
                self.request(&Method::DELETE, &route, None).await.map(drop)
            }
            Kind::DeployKey { repository, .. } => {
                let key: u64 = id
                    .parse()
                    .map_err(|_| Rejected::refused(format!("`{id}` is no deploy key's id")))?;
                let route = format!("repos/{login}/{repository}/keys/{key}");
                self.writable(repository, async || -> Reply<_> {
                    self.request(&Method::DELETE, &route, None).await.map(drop)
                })
                .await
            }
        }
    }
}

impl Provider for Client {
    type Kind = Kind;

    /// One second, as GitHub asks of an integration's writes.
    const WRITE_GAP: Duration = Duration::from_secs(1);

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::Github(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists an organization's settings and members, the owner's repositories, and the deploy
    /// keys of each repository `scope` names a key of, with the paths of the answers' members
    /// belmont does not read. An owner GitHub does not hold fails the read.
    async fn read(&self, scope: &[&Kind]) -> Call<Listing> {
        Ok(self.listing(scope).await?)
    }

    /// Creates `kind` with `fields`, and returns it as GitHub holds it. A repository is created
    /// private, then given its declared fields, and read again until GitHub finds it; an
    /// organization exists with its owner and is not created.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        Ok(match kind {
            Kind::Organization => {
                return Err(Failure::Refused(String::from(
                    "GitHub creates no organization on request",
                )));
            }
            Kind::Membership { .. } => self.change(kind, "", fields).await?,
            Kind::Repository { name } => {
                self.create_repository(name, fields).await?;
                http::found(|| async { Ok(self.repository(name).await?) }).await?
            }
            Kind::DeployKey { repository, title } => {
                self.create_key(repository, title, fields).await?
            }
        })
    }

    /// Sets `fields` of `kind`, held as `held`, and returns it as GitHub holds it. A change
    /// GitHub refuses because the repository is archived is made by unarchiving the repository
    /// around it.
    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        Ok(self.change(kind, &held.id, fields).await?)
    }

    /// Deletes `kind`, held as `id`: a membership, which cancels an invitation not yet accepted,
    /// or a deploy key, unarchiving its repository around the delete when GitHub refuses it as
    /// archived. GitHub holding none is [`Failure::Absent`]. belmont deletes no organization,
    /// and archives a repository where it would delete one.
    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        self.remove(kind, id).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use crate::kind::Kind as _;
    use ::http::{HeaderMap, HeaderValue};
    use secrecy::SecretString;
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{any, body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{
        Answer, Client, INTERNAL, Kind, Owner, RepositoryAnswer, RepositoryTable, UserAnswer,
        key_tokens, limit,
    };
    use crate::http::{Call, Failure, Pace};
    use crate::plan::{Fields, Listed};
    use crate::provider::Provider as _;
    use crate::resource::Kind as ResourceKind;

    /// An owner's login and its declaration.
    type Account = (String, Owner);

    const TOKEN: &str = "ghp_token_that_names_nobody";

    /// The owner `login` declared by its `default.toml`, `default`, and its repositories'
    /// files, each by name.
    fn account(login: &str, default: &str, repositories: &[(&str, &str)]) -> Account {
        let repositories = repositories.iter().map(|(name, text)| {
            let repository = toml::from_str(text).expect("a repository");
            ((*name).to_owned(), repository)
        });
        let owner: Owner = toml::from_str(default).expect("an owner");
        (login.to_owned(), owner.with(repositories))
    }

    /// The client of `account` against `server`.
    fn client(account: &Account, server: &MockServer) -> Client {
        let api = format!("{}/github/", server.uri());
        Client::at(&account.0, SecretString::from(TOKEN), &api)
    }

    /// Reads `account` by `github`, with the kinds it declares.
    async fn read(github: &Client, account: &Account) -> Call<Vec<Listed>> {
        let kinds: Vec<Kind> = account
            .1
            .resources()
            .into_iter()
            .map(|(kind, _)| kind)
            .collect();
        github
            .read(&kinds.iter().collect::<Vec<_>>())
            .await
            .map(|listing| listing.listed)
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

    /// Returns an object GitHub holds as `id`, as an update takes it.
    fn at(id: &str) -> Listed {
        Listed {
            kind: ResourceKind::Github(Kind::Organization),
            id: id.into(),
            fields: Fields::new(),
        }
    }

    fn repository(name: &str) -> Kind {
        Kind::Repository { name: name.into() }
    }

    /// A deploy key as GitHub answers it: every field octocrab's `DeployKey` requires.
    fn deploy_key(id: u64, title: &str, key: &str, read_only: bool) -> Json {
        json!({
            "id": id, "title": title, "key": key, "read_only": read_only, "verified": true,
            "url": format!("https://api.github.com/repos/o/r/keys/{id}"),
            "created_at": "2026-01-01T00:00:00Z",
        })
    }

    /// A created repository as GitHub answers it: every field octocrab's `Repository` requires.
    fn created(id: u64, name: &str) -> Json {
        json!({ "id": id, "name": name, "url": format!("https://api.github.com/repos/o/{name}") })
    }

    fn membership(user: &str) -> Kind {
        Kind::Membership { user: user.into() }
    }

    // Every request names belmont among its agents (octocrab names itself too), the token and the
    // API version; no answer names the token.
    #[tokio::test(flavor = "multi_thread")]
    async fn requests_carry_the_token_the_agent_and_the_api_version() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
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
            .respond_with(ok(json!({ "id": 5, "name": "notes", "has_wiki": true })))
            .expect(1)
            .mount(&server)
            .await;
        serve(
            &server,
            "GET",
            "repos/someone/notes",
            ok(json!({ "id": 5, "name": "notes", "has_wiki": true })),
        )
        .await;
        let github = client(&account("someone", "", &[]), &server);
        let updated = github
            .update(
                &repository("notes"),
                &at("5"),
                &given(json!({ "has_wiki": true })),
            )
            .await
            .expect("updated");
        assert_eq!(updated.fields["has_wiki"], json!(true));
    }

    // A 404 is absent, a 403 a refusal, and a server error no answer; a rate limit is waited
    // out ([`crate::http`]'s tests).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_object_is_absent_a_forbidden_change_refused_and_a_server_error_unknown() {
        let server = MockServer::start().await;
        serve(&server, "PATCH", "repos/o/a", refused(404, "Not Found")).await;
        serve(&server, "PATCH", "repos/o/b", refused(502, "Bad Gateway")).await;
        serve(
            &server,
            "PATCH",
            "repos/o/c",
            refused(403, "Must have admin rights"),
        )
        .await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "has_wiki": true }));
        let outcome = |name: &'static str| {
            let github = github.clone();
            let fields = fields.clone();
            async move { github.update(&repository(name), &at("1"), &fields).await }
        };
        assert_eq!(
            outcome("a").await,
            Err(Failure::Absent(String::from("404: Not Found")))
        );
        assert_eq!(
            outcome("b").await,
            Err(Failure::Unknown(String::from("502: Bad Gateway")))
        );
        assert_eq!(
            outcome("c").await,
            Err(Failure::Refused(String::from(
                "403: Must have admin rights"
            )))
        );
    }

    // A repository is created private in an organization, then given its own fields and, last,
    // its visibility.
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
        serve_rest(&server, ok(created(22, "x"))).await;
        let github = client(&account("012-dev", "", &[]), &server);
        let fields = given(json!({
            "description": "d",
            "has_wiki": false,
            "visibility": "internal",
        }));
        let created = github.create(&repository("x"), &fields).await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(
            calls(&server).await,
            [
                (String::from("GET users/012-dev"), Json::Null),
                (
                    String::from("POST orgs/012-dev/repos"),
                    json!({ "name": "x", "private": true })
                ),
                (
                    String::from("PATCH repos/012-dev/x"),
                    json!({ "description": "d", "has_wiki": false })
                ),
                (
                    String::from("PATCH repos/012-dev/x"),
                    json!({ "visibility": "internal" })
                ),
                (String::from("GET repos/012-dev/x"), Json::Null),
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
        serve_rest(&server, ok(created(31, "notes"))).await;
        let github = client(&account("someone", "", &[]), &server);
        let created = github.create(&repository("notes"), &Fields::new()).await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(
            calls(&server).await,
            [
                (String::from("GET users/someone"), Json::Null),
                (
                    String::from("POST user/repos"),
                    json!({ "name": "notes", "private": true })
                ),
                (String::from("GET repos/someone/notes"), Json::Null),
            ]
        );
    }

    // GitHub answering that the visibility is already the one asked is success.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_visibility_already_held_is_success() {
        let server = MockServer::start().await;
        serve(
            &server,
            "PATCH",
            "repos/o/r",
            refused(422, "Validation Failed: Visibility is already private"),
        )
        .await;
        serve(
            &server,
            "GET",
            "repos/o/r",
            ok(json!({ "id": 1, "name": "r", "visibility": "private" })),
        )
        .await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "visibility": "private" }));
        let updated = github.update(&repository("r"), &at("1"), &fields).await;
        assert!(updated.is_ok(), "{updated:?}");
        assert_eq!(
            calls(&server).await,
            [
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "visibility": "private" })
                ),
                (String::from("GET repos/o/r"), Json::Null),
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
        serve_rest(
            &server,
            ok(json!({ "id": 1, "name": "r", "archived": false })),
        )
        .await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "visibility": "public" }));
        let updated = github.update(&repository("r"), &at("1"), &fields).await;
        assert!(updated.is_ok(), "{updated:?}");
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
        let outcome = github.update(&repository("r"), &at("1"), &fields).await;
        assert_eq!(
            outcome,
            Err(Failure::Refused(String::from("422: Validation Failed")))
        );
    }

    // A change GitHub refuses because the repository is archived is made between an unarchive
    // and an archive; one archived or unarchived by the fields is edited around the change: an
    // unarchive first, an archive last.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_archived_repository_is_unarchived_around_a_change() {
        let archived = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/github/repos/o/r"))
            .and(body_json(json!({ "description": "d" })))
            .respond_with(refused(403, "Repository was archived so is read-only."))
            .up_to_n_times(1)
            .mount(&archived)
            .await;
        serve_rest(&archived, ok(json!({ "id": 1, "name": "r" }))).await;
        let github = client(&account("o", "", &[]), &archived);
        let fields = given(json!({ "description": "d" }));
        let updated = github.update(&repository("r"), &at("1"), &fields).await;
        assert!(updated.is_ok(), "{updated:?}");
        assert_eq!(
            calls(&archived).await,
            [
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "description": "d" })
                ),
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "archived": false })
                ),
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "description": "d" })
                ),
                (String::from("PATCH repos/o/r"), json!({ "archived": true })),
                (String::from("GET repos/o/r"), Json::Null),
            ]
        );

        let archiving = MockServer::start().await;
        serve_rest(&archiving, ok(json!({ "id": 1, "name": "r" }))).await;
        let github = client(&account("o", "", &[]), &archiving);
        let fields = given(json!({ "archived": true, "description": "d" }));
        github
            .update(&repository("r"), &at("1"), &fields)
            .await
            .expect("updated");
        assert_eq!(
            calls(&archiving).await,
            [
                (
                    String::from("PATCH repos/o/r"),
                    json!({ "description": "d" })
                ),
                (String::from("PATCH repos/o/r"), json!({ "archived": true })),
                (String::from("GET repos/o/r"), Json::Null),
            ]
        );

        let unarchiving = MockServer::start().await;
        serve_rest(&unarchiving, ok(json!({ "id": 1, "name": "r" }))).await;
        let github = client(&account("o", "", &[]), &unarchiving);
        let fields = given(json!({ "archived": false, "description": "d" }));
        github
            .update(&repository("r"), &at("1"), &fields)
            .await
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
                (String::from("GET repos/o/r"), Json::Null),
            ]
        );
    }

    // belmont deletes neither a repository nor an organization.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_repository_or_organization_is_deleted() {
        let server = MockServer::start().await;
        let github = client(&account("o", "", &[]), &server);
        for kind in [repository("r"), Kind::Organization] {
            let outcome = github.delete(&kind, "1").await;
            assert!(matches!(outcome, Err(Failure::Refused(_))), "{outcome:?}");
        }
        assert!(calls(&server).await.is_empty());
    }

    // A deploy key is created with its title; a field of it is never updated; a delete GitHub
    // refuses because the repository is archived is made between an unarchive and an archive,
    // and any other refusal fails it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_deploy_key_is_created_and_deleted_from_an_archived_repository() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/github/repos/o/archived/keys/41"))
            .respond_with(refused(403, "Repository was archived so is read-only."))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        serve(
            &server,
            "DELETE",
            "repos/o/archived/keys/41",
            ResponseTemplate::new(204),
        )
        .await;
        serve(&server, "PATCH", "repos/o/archived", ok(json!({ "id": 2 }))).await;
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
            ResponseTemplate::new(201).set_body_json(deploy_key(
                42,
                "deploy",
                "ssh-ed25519 AAAA",
                true,
            )),
        )
        .await;
        let github = client(&account("o", "", &[]), &server);
        let key = |repository: &str| Kind::DeployKey {
            repository: repository.into(),
            title: "deploy".into(),
        };
        let fields = given(json!({ "key": "ssh-ed25519 AAAA me@host", "read_only": true }));
        let created = github.create(&key("open"), &fields).await.expect("created");
        assert_eq!(created.id, "42");
        assert_eq!(
            serde_json::to_value(&created.fields).expect("json"),
            json!({ "key": "ssh-ed25519 AAAA", "read_only": true })
        );
        assert_eq!(
            calls(&server).await,
            [(
                String::from("POST repos/o/open/keys"),
                json!({ "title": "deploy", "key": "ssh-ed25519 AAAA me@host", "read_only": true })
            )]
        );
        assert!(matches!(
            github.update(&key("open"), &at("42"), &fields).await,
            Err(Failure::Refused(_))
        ));
        assert_eq!(github.delete(&key("archived"), "41").await, Ok(()));
        assert_eq!(
            calls(&server).await[1..],
            [
                (String::from("DELETE repos/o/archived/keys/41"), Json::Null),
                (
                    String::from("PATCH repos/o/archived"),
                    json!({ "archived": false })
                ),
                (String::from("DELETE repos/o/archived/keys/41"), Json::Null),
                (
                    String::from("PATCH repos/o/archived"),
                    json!({ "archived": true })
                ),
            ]
        );
        assert!(matches!(
            github.delete(&key("open"), "41").await,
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
                deploy_key(41, "deploy", "ssh-ed25519 AAAA", true),
                deploy_key(42, "old", "ssh-rsa BBBB", false),
            ])),
        )
        .await;
        let notes = r#"
            [deploy-keys.deploy]
            key = "ssh-ed25519   AAAA   me@host and more"
            read_only = true
        "#;
        let github = client(&account("someone", "", &[("notes", notes)]), &server);
        let listed = read(&github, &account("someone", "", &[("notes", notes)]))
            .await
            .expect("read");
        let keys: Vec<_> = held(&listed)
            .into_iter()
            .filter(|(name, _)| name.starts_with("deploy_key"))
            .collect();
        assert_eq!(
            keys,
            [
                (
                    String::from("deploy_key/notes/deploy 41"),
                    json!({ "key": "ssh-ed25519 AAAA", "read_only": true })
                ),
                (
                    String::from("deploy_key/notes/old 42"),
                    json!({ "key": "ssh-rsa BBBB", "read_only": false })
                ),
            ]
        );
        let key = Kind::DeployKey {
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
        let organization = Kind::Organization;
        let fields = given(json!({
            "description": "",
            "blog": "",
            "has_repository_projects": false,
            "members_can_create_internal_repositories": true,
        }));
        let updated = github.update(&organization, &at("7"), &fields).await;
        assert!(updated.is_ok(), "{updated:?}");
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
            .update(&organization, &at("7"), &only)
            .await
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
            .update(&organization, &at("7"), &only)
            .await
            .expect("updated");
        assert_eq!(
            calls(&enterprise).await[1],
            (
                String::from("PATCH orgs/012-dev"),
                json!({ "members_can_create_internal_repositories": true })
            )
        );

        assert!(matches!(
            github.create(&organization, &Fields::new()).await,
            Err(Failure::Refused(_))
        ));
        assert!(matches!(
            github.delete(&organization, "7").await,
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
        let listed = read(&github, &account("012-dev", default, &[]))
            .await
            .expect("read");
        assert_eq!(
            held(&listed),
            [(
                String::from("organization 7"),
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
        let organization = Kind::Organization;
        assert!(organization.agrees(INTERNAL, None, &json!(true)));
        assert!(!organization.agrees("blog", None, &json!("")));
    }

    // A role is put, which invites a user who is not a member; a pending invitation is a
    // membership; a delete cancels it, and one of a membership already gone is absent.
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
            github.create(&membership("someone"), &fields).await,
            github
                .update(&membership("someone"), &at("012-dev/someone"), &fields)
                .await,
        ] {
            let held = outcome.expect("put");
            assert_eq!(held.fields["role"], json!("admin"));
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
                .delete(&membership("someone"), "012-dev/someone")
                .await,
            Ok(())
        );
        assert_eq!(
            github.delete(&membership("gone"), "012-dev/gone").await,
            Err(Failure::Absent(String::from("404: Not Found")))
        );
        assert!(matches!(
            github.delete(&membership("owner"), "012-dev/owner").await,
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
        let listed = read(&github, &account("012-dev", default, &[]))
            .await
            .expect("read");
        let members: Vec<_> = held(&listed)
            .into_iter()
            .filter(|(name, _)| name.starts_with("membership"))
            .collect();
        assert_eq!(
            members,
            [
                (
                    String::from("membership/boss 012-dev/boss"),
                    json!({ "role": "admin" })
                ),
                (
                    String::from("membership/Someone 012-dev/Someone"),
                    json!({ "role": "member" })
                ),
                (
                    String::from("membership/Other 012-dev/Other"),
                    json!({ "role": "member" })
                ),
                (
                    String::from("membership/Invited 012-dev/Invited"),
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
        let (users, _): (Vec<UserAnswer>, _) = github.list("orgs/o/members").await.expect("listed");
        let logins: Vec<&str> = users.iter().map(|user| user.login.as_str()).collect();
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
        let listed = read(&github, &account("someone", "", &[("notes", "")]))
            .await
            .expect("read");
        assert_eq!(
            held(&listed),
            [(
                String::from("repository/notes 31"),
                json!({ "description": "", "visibility": "private", "has_issues": true })
            )]
        );
    }

    // An owner GitHub spells with capitals, `Someone` for the account `someone`, lists its
    // repositories.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_owner_spelled_in_capitals_lists_its_repositories() {
        let server = MockServer::start().await;
        serve(
            &server,
            "GET",
            "users/someone",
            ok(json!({ "login": "Someone", "id": 5, "type": "User" })),
        )
        .await;
        serve(&server, "GET", "user", ok(json!({ "login": "Someone" }))).await;
        serve(
            &server,
            "GET",
            "user/repos",
            ok(json!([{
                "id": 31, "name": "notes", "owner": { "login": "Someone" },
                "description": "Notes", "visibility": "private",
            }])),
        )
        .await;
        let github = client(&account("someone", "", &[("notes", "")]), &server);
        let listed = read(&github, &account("someone", "", &[("notes", "")]))
            .await
            .expect("read");
        assert_eq!(
            held(&listed),
            [(
                String::from("repository/notes 31"),
                json!({ "description": "Notes", "visibility": "private" })
            )]
        );
    }

    // A 403 or 429 is a rate limit when it states a wait in `Retry-After`, or in
    // `X-RateLimit-Reset` with none remaining, or says so in its message; one that states no wait
    // is a minute, and a stated wait lies between a second and an hour. Any other answer is none.
    #[test]
    fn a_rate_limit_is_read_from_its_status_headers_and_message() {
        let headers = |pairs: &[(&'static str, String)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                let value = HeaderValue::from_str(value).expect("a header value");
                headers.insert(*name, value);
            }
            headers
        };
        let seconds = Duration::from_secs;
        let retry = |value: &str| headers(&[("retry-after", value.to_owned())]);
        assert_eq!(limit(403, Some(&retry("7")), "forbidden"), Some(seconds(7)));
        assert_eq!(limit(429, Some(&retry("7")), ""), Some(seconds(7)));
        assert_eq!(limit(403, Some(&retry("0")), ""), Some(seconds(1)));
        assert_eq!(limit(403, Some(&retry("999999")), ""), Some(seconds(3600)));
        assert_eq!(limit(404, Some(&retry("7")), "rate limit"), None);

        let reset = |remaining: &str, at: u64| {
            headers(&[
                ("x-ratelimit-remaining", remaining.to_owned()),
                ("x-ratelimit-reset", at.to_string()),
            ])
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs();
        let wait = limit(403, Some(&reset("0", now + 90)), "forbidden").expect("a rate limit");
        assert!(wait > seconds(85) && wait <= seconds(90), "{wait:?}");
        assert_eq!(
            limit(403, Some(&reset("0", now - 90)), "forbidden"),
            Some(seconds(1))
        );
        assert_eq!(limit(403, Some(&reset("5", now + 90)), "forbidden"), None);
        assert_eq!(
            limit(403, Some(&reset("5", now + 90)), "api rate limit exceeded"),
            Some(seconds(60))
        );
        assert_eq!(
            limit(403, None, "you have exceeded a secondary rate limit"),
            Some(seconds(60))
        );
        assert_eq!(limit(429, None, ""), Some(seconds(60)));
        assert_eq!(limit(403, None, "must have admin rights"), None);
        assert_eq!(limit(422, None, "rate limit"), None);
    }

    // A rate limit that outlasts the budget fails the change as rate limited, with the wait
    // GitHub stated; one within it is waited out, and the request is sent again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rate_limit_is_waited_out_within_the_budget_and_limited_past_it() {
        let server = MockServer::start().await;
        serve(
            &server,
            "PATCH",
            "repos/o/long",
            refused(403, "You have exceeded a secondary rate limit.")
                .insert_header("retry-after", "600"),
        )
        .await;
        let github = client(&account("o", "", &[]), &server);
        let fields = given(json!({ "has_wiki": true }));
        let outcome = github.update(&repository("long"), &at("1"), &fields).await;
        assert_eq!(
            outcome,
            Err(Failure::Limited {
                after: Some(Duration::from_secs(600)),
                message: String::from("403: You have exceeded a secondary rate limit."),
            })
        );
        assert_eq!(calls(&server).await.len(), 1);

        let waiting = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/github/repos/o/short"))
            .respond_with(refused(429, "Slow down").insert_header("retry-after", "1"))
            .up_to_n_times(1)
            .mount(&waiting)
            .await;
        serve_rest(&waiting, ok(json!({ "id": 1, "name": "short" }))).await;
        let github = client(&account("o", "", &[]), &waiting);
        let started = Instant::now();
        let updated = github.update(&repository("short"), &at("1"), &fields).await;
        assert!(updated.is_ok(), "{updated:?}");
        assert!(started.elapsed() >= Duration::from_secs(1));
        let patches = calls(&waiting)
            .await
            .into_iter()
            .filter(|(call, _)| call == "PATCH repos/o/short")
            .count();
        assert_eq!(patches, 2);
    }

    // GitHub asks one second between writes of a token; the client's pace keeps the gap between
    // two writes and holds no read.
    #[tokio::test(flavor = "multi_thread")]
    async fn writes_keep_the_gap_and_reads_do_not() {
        assert_eq!(Client::WRITE_GAP, Duration::from_secs(1));
        let server = MockServer::start().await;
        serve_rest(&server, ok(json!({ "id": 1, "name": "r" }))).await;
        let gap = Duration::from_millis(400);
        let github = Client {
            pace: Pace::new(gap),
            ..client(&account("o", "", &[]), &server)
        };
        let fields = given(json!({ "has_wiki": true }));
        let started = Instant::now();
        for _ in 0..2 {
            let updated = github.update(&repository("r"), &at("1"), &fields).await;
            assert!(updated.is_ok(), "{updated:?}");
        }
        assert!(started.elapsed() >= gap, "{:?}", started.elapsed());
    }

    // A 422 states what it found wanting in its errors: a visibility already held is success
    // whichever member says so, and any other is a refusal with every detail.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_validation_answer_is_read_with_its_errors() {
        let held = MockServer::start().await;
        serve(
            &held,
            "PATCH",
            "repos/o/r",
            ResponseTemplate::new(422).set_body_json(json!({
                "message": "Validation Failed",
                "errors": [{
                    "resource": "Repository", "code": "custom", "field": "visibility",
                    "message": "Visibility is already private",
                }],
            })),
        )
        .await;
        serve(
            &held,
            "GET",
            "repos/o/r",
            ok(json!({ "id": 1, "name": "r", "visibility": "private" })),
        )
        .await;
        let github = client(&account("o", "", &[]), &held);
        let fields = given(json!({ "visibility": "private" }));
        let updated = github.update(&repository("r"), &at("1"), &fields).await;
        assert!(updated.is_ok(), "{updated:?}");

        let invalid = MockServer::start().await;
        serve(
            &invalid,
            "PATCH",
            "repos/o/r",
            ResponseTemplate::new(422).set_body_json(json!({
                "message": "Validation Failed",
                "errors": [
                    { "resource": "Repository", "code": "custom", "field": "name",
                      "message": "name already exists on this account" },
                    "plain",
                    { "resource": "Repository", "code": "invalid", "field": "homepage" },
                ],
            })),
        )
        .await;
        let github = client(&account("o", "", &[]), &invalid);
        let fields = given(json!({ "has_wiki": true }));
        assert_eq!(
            github.update(&repository("r"), &at("1"), &fields).await,
            Err(Failure::Refused(String::from(
                "422: Validation Failed: name already exists on this account; plain; \
                 homepage invalid"
            )))
        );
    }

    // A repository that cannot be archived again is a failure of the change that says it was left
    // unarchived, whether the change was made or not; one that cannot be unarchived stays archived
    // and the change fails with that said.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_repository_left_unarchived_is_a_failure_that_says_so() {
        let read_only = || refused(403, "Repository was archived so is read-only.");
        let described = || {
            Mock::given(method("PATCH"))
                .and(path("/github/repos/o/r"))
                .and(body_json(json!({ "description": "d" })))
        };
        let archives = |archived: bool, response: ResponseTemplate| {
            Mock::given(method("PATCH"))
                .and(path("/github/repos/o/r"))
                .and(body_json(json!({ "archived": archived })))
                .respond_with(response)
        };
        let fields = given(json!({ "description": "d" }));

        let made = MockServer::start().await;
        archives(true, refused(403, "Must have admin rights"))
            .mount(&made)
            .await;
        described()
            .respond_with(read_only())
            .up_to_n_times(1)
            .mount(&made)
            .await;
        serve_rest(&made, ok(json!({ "id": 1, "name": "r" }))).await;
        let github = client(&account("o", "", &[]), &made);
        assert_eq!(
            github.update(&repository("r"), &at("1"), &fields).await,
            Err(Failure::Refused(String::from(
                "the change was made, and the repository was left unarchived, as archiving it \
                 again failed: 403: Must have admin rights"
            )))
        );

        let both = MockServer::start().await;
        archives(true, refused(403, "Must have admin rights"))
            .mount(&both)
            .await;
        described()
            .respond_with(read_only())
            .up_to_n_times(1)
            .mount(&both)
            .await;
        described()
            .respond_with(refused(422, "Validation Failed"))
            .mount(&both)
            .await;
        serve_rest(&both, ok(json!({ "id": 1, "name": "r" }))).await;
        let github = client(&account("o", "", &[]), &both);
        assert_eq!(
            github.update(&repository("r"), &at("1"), &fields).await,
            Err(Failure::Refused(String::from(
                "422: Validation Failed; the repository was left unarchived, as archiving it \
                 again failed: 403: Must have admin rights"
            )))
        );

        let stays = MockServer::start().await;
        archives(false, refused(403, "Must have admin rights"))
            .mount(&stays)
            .await;
        described().respond_with(read_only()).mount(&stays).await;
        let github = client(&account("o", "", &[]), &stays);
        assert_eq!(
            github.update(&repository("r"), &at("1"), &fields).await,
            Err(Failure::Refused(String::from(
                "the repository is archived, and unarchiving it failed: 403: Must have admin \
                 rights"
            )))
        );
    }

    // GitHub's reference marks no body parameter of an organization's update required, so a lone
    // field is sent alone, `billing_email` included only when it differs.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_lone_organization_field_is_sent_alone() {
        let server = MockServer::start().await;
        serve_rest(&server, ok(json!({ "id": 7, "blog": "012.dev" }))).await;
        let github = client(&account("012-dev", "", &[]), &server);
        let updated = github
            .update(
                &Kind::Organization,
                &at("7"),
                &given(json!({ "blog": "012.dev" })),
            )
            .await
            .expect("updated");
        assert_eq!(updated.fields["blog"], json!("012.dev"));
        assert_eq!(
            calls(&server).await,
            [(
                String::from("PATCH orgs/012-dev"),
                json!({ "blog": "012.dev" })
            )]
        );
    }

    // A read reports the paths of the members of GitHub's answers that belmont neither reads nor
    // names as ignored; the members of the owner's lookups are not reported.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_reports_the_members_it_does_not_read() {
        let (repositories, unseen) = <Vec<RepositoryAnswer>>::read(json!([{
            "id": 1, "name": "r", "topics": [], "url": "u", "owner": { "login": "o" },
            "brand_new": true,
        }]))
        .expect("read");
        assert_eq!(repositories.len(), 1);
        assert_eq!(unseen.into_iter().collect::<Vec<_>>(), ["[].brand_new"]);

        let server = MockServer::start().await;
        serve(
            &server,
            "GET",
            "users/someone",
            ok(json!({ "login": "someone", "id": 5, "type": "User", "bio": "unread" })),
        )
        .await;
        serve(
            &server,
            "GET",
            "user",
            ok(json!({ "login": "someone", "bio": "x" })),
        )
        .await;
        serve(
            &server,
            "GET",
            "user/repos",
            ok(json!([{ "id": 31, "name": "notes", "topics": [], "fresh": 1 }])),
        )
        .await;
        serve(
            &server,
            "GET",
            "repos/someone/notes/keys",
            ok(json!([{
                "id": 41, "title": "k", "key": "ssh-ed25519 AAAA", "read_only": true,
                "verified": true, "last_used": null, "newer": 2,
            }])),
        )
        .await;
        let notes = "[deploy-keys.k]\nkey = \"ssh-ed25519 AAAA\"";
        let declared = account("someone", "", &[("notes", notes)]);
        let github = client(&declared, &server);
        let kinds: Vec<Kind> = declared
            .1
            .resources()
            .into_iter()
            .map(|(kind, _)| kind)
            .collect();
        let listing = github
            .read(&kinds.iter().collect::<Vec<_>>())
            .await
            .expect("read");
        assert_eq!(
            listing.unseen.into_iter().collect::<Vec<_>>(),
            ["[].fresh", "[].newer"]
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
            .1
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"organization {"blog":"012.dev"}"#,
                r#"membership/someone {"role":"admin"}"#,
                r#"repository/website {"description":"012.dev","has_wiki":true,"visibility":"private"}"#,
                r#"deploy_key/website/deploy {"key":"ssh-ed25519 AAAA","read_only":true}"#,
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
