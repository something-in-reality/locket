//! An owner's repositories: their declaration, the answer GitHub reads them in, and the client's
//! calls on them.

use std::collections::BTreeMap;

use backon::Retryable as _;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::http::{self, Answer};
use crate::kind::{Effects, Exists, Info, Removal};
use crate::plan::{Listed, fields};
use crate::resource::Kind as ResourceKind;

use super::deploy_key::DeployKey;
use super::{Client, Kind, Refusal, Rejected, Reply};

/// What the plan knows of a repository: it is archived, never deleted.
pub(super) const INFO: Info = Info {
    exists: Exists::OnRequest(Removal::Archive {
        field: ARCHIVED,
        past: "archived",
    }),
    effects: Effects {
        remove: "archive",
        ..Effects::PLAIN
    },
    ..Info::new(super::step(crate::forge::Step::Repository))
};

/// A repository's visibility: `public`, `private` or `internal`.
pub(super) const VISIBILITY: &str = "visibility";

/// Whether a repository is archived, which GitHub then holds read-only.
pub(super) const ARCHIVED: &str = "archived";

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

/// The fields of a repository locket sets: GitHub's names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repository {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) visibility: Option<Visibility>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) has_issues: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) has_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) has_wiki: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) archived: Option<bool>,
}

impl Repository {
    /// Returns these settings over `shared`: each field this holds, else the field `shared`
    /// holds.
    pub(super) fn over(&self, shared: &Repository) -> Repository {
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

/// `[repositories.<name>]`: a repository's settings beside its deploy keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RepositoryFile")]
pub(crate) struct RepositoryTable {
    /// The repository's own settings.
    pub(super) settings: Repository,
    /// The deploy keys, by title.
    pub(super) deploy_keys: BTreeMap<String, DeployKey>,
}

/// A repository's table as written: its deploy keys, and the remaining keys, its settings.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct RepositoryFile {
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

/// A repository as GitHub answers it, in the members locket reads: a list's answer and a
/// repository's own.
#[derive(Debug, Deserialize)]
pub(super) struct RepositoryAnswer {
    pub(super) id: u64,
    pub(super) name: String,
    description: Option<String>,
    private: Option<bool>,
    visibility: Option<String>,
    has_issues: Option<bool>,
    has_projects: Option<bool>,
    has_wiki: Option<bool>,
    archived: Option<bool>,
}

impl RepositoryAnswer {
    /// Returns the repository's settings as GitHub holds them: `description` as `""` where
    /// GitHub holds none, and `visibility` as `private` states it where GitHub names none.
    pub(super) fn state(&self) -> Repository {
        let visibility = self.visibility.as_deref().or(match self.private {
            Some(true) => Some("private"),
            Some(false) => Some("public"),
            None => None,
        });
        Repository {
            description: Some(self.description.clone().unwrap_or_default()),
            visibility: visibility.and_then(|visibility| match visibility {
                "public" => Some(Visibility::Public),
                "private" => Some(Visibility::Private),
                "internal" => Some(Visibility::Internal),
                _ => None,
            }),
            has_issues: self.has_issues,
            has_projects: self.has_projects,
            has_wiki: self.has_wiki,
            archived: self.archived,
        }
    }

    /// Returns the repository as listed.
    pub(super) fn listed(self) -> Listed {
        Listed {
            fields: fields(&self.state()),
            id: self.id.to_string(),
            kind: ResourceKind::Forge(Kind::Repository { name: self.name }),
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
        // Settings locket does not manage.
        "homepage", "default_branch", "is_template", "topics", "has_pages", "has_downloads",
        "has_discussions", "has_pull_requests", "pull_request_creation_policy",
        "allow_forking", "web_commit_signoff_required", "allow_merge_commit",
        "allow_squash_merge", "allow_rebase_merge", "allow_auto_merge", "allow_update_branch",
        "delete_branch_on_merge", "use_squash_pr_title_as_default", "squash_merge_commit_title",
        "squash_merge_commit_message", "merge_commit_title", "merge_commit_message",
        "security_and_analysis", "custom_properties",
    ];
}

impl Client {
    /// Archives the repository at `route`, or unarchives it.
    pub(super) async fn archive(&self, route: &str, archived: bool) -> Reply<()> {
        self.patch(route, &json!({ ARCHIVED: archived }))
            .await
            .map(drop)
    }

    /// Sets the visibility of the repository at `route`. GitHub answers a visibility already
    /// held as an unprocessable entity, which is success, and another operation still running
    /// with the same status, which is asked again as [`http::SETTLING`] waits.
    pub(super) async fn visibility(&self, route: &str, visibility: &str) -> Reply<()> {
        let body = json!({ "visibility": visibility });
        let set = || async {
            match self.patch(route, &body).await {
                Err(rejected) if rejected.is(Refusal::Unchanged) => Ok(()),
                answer => answer.map(drop),
            }
        };
        set.retry(http::SETTLING)
            .when(|rejected: &Rejected| rejected.is(Refusal::Busy))
            .await
    }

    /// Sets `settings` of the owner's repository `name`, in the order GitHub takes them: an
    /// unarchive, the repository's own fields, its visibility, and last an archive.
    pub(super) async fn edit(&self, name: &str, settings: &Map<String, Json>) -> Reply<()> {
        let route = format!("repos/{}/{name}", self.login);
        let mut settings = settings.clone();
        let archived = settings.remove(ARCHIVED).and_then(|value| value.as_bool());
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

    /// Returns the owner's repository `name` as GitHub holds it, read again.
    pub(super) async fn repository(&self, name: &str) -> Reply<RepositoryAnswer> {
        let (repository, _) = self.fetch(&format!("repos/{}/{name}", self.login)).await?;
        Ok(repository)
    }

    /// Creates the owner's repository `name`, private, in the organization or as the token's
    /// user, then sets `settings` as an edit does.
    pub(super) async fn create_repository(
        &self,
        name: &str,
        settings: &Map<String, Json>,
    ) -> Reply<()> {
        let login = self.login.as_str();
        let route = if self.is_organization(login).await? {
            format!("orgs/{login}/repos")
        } else {
            String::from("user/repos")
        };
        let body = json!({ "name": name, "private": true });
        self.request(&Method::POST, &route, Some(&body)).await?;
        self.edit(name, settings).await
    }
}
