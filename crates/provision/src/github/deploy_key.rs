//! A repository's deploy keys: their declaration, the answer GitHub reads them in, and the
//! client's calls on them.

use reqwest::Method;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value as Json, json};

use crate::http::{Answer, Unseen};
use crate::kind::Info;
use crate::plan::{Listed, fields};
use crate::resource::Kind as ResourceKind;

use super::{Client, Kind, Rejected, Reply, read};

/// What the plan knows of a deploy key: GitHub changes none of its fields.
pub(super) const INFO: Info = Info {
    replaced_by: &["key", "read_only"],
    ..Info::new(super::step(crate::forge::Step::DeployKey))
};

/// `[deploy-keys."<title>"]`: a deploy key, in GitHub's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeployKey {
    /// The public key, as its type and base64.
    #[serde(deserialize_with = "normalised")]
    pub(super) key: String,
    /// Whether the key reads only.
    #[serde(default)]
    pub(super) read_only: bool,
}

/// Returns the key `deserializer` holds, [`normalise`]d.
fn normalised<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(normalise(&String::deserialize(deserializer)?))
}

/// Returns `key` as its type and base64, which identify it: its comment and the whitespace around
/// the tokens are not part of the key.
fn normalise(key: &str) -> String {
    match key_tokens(key) {
        Some((kind, data)) => format!("{kind} {data}"),
        None => key.trim().to_owned(),
    }
}

/// A deploy key as GitHub answers it, in the members locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct KeyAnswer {
    pub(super) id: u64,
    pub(super) title: String,
    key: String,
    read_only: bool,
}

impl KeyAnswer {
    /// Returns the key as GitHub holds it: its type and base64, and whether it is read-only.
    pub(super) fn state(&self) -> DeployKey {
        DeployKey {
            key: normalise(&self.key),
            read_only: self.read_only,
        }
    }

    /// Returns the key of the repository `repository` as listed.
    pub(super) fn listed(self, repository: &str) -> Listed {
        Listed {
            kind: ResourceKind::Forge(Kind::DeployKey {
                repository: repository.to_owned(),
                title: self.title.clone(),
            }),
            id: self.id.to_string(),
            fields: fields(&self.state()),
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
pub(super) fn key_tokens(key: &str) -> Option<(&str, &str)> {
    let mut tokens = key.split_whitespace();
    Some((tokens.next()?, tokens.next()?))
}

impl Client {
    /// Returns the deploy keys of the owner's repository `name`.
    pub(super) async fn keys(&self, name: &str) -> Reply<(Vec<KeyAnswer>, Unseen)> {
        self.list(&format!("repos/{}/{name}/keys", self.login))
            .await
    }

    /// Creates the deploy key `title` of the owner's repository `repository`, and returns the key
    /// GitHub answers.
    pub(super) async fn create_key(
        &self,
        repository: &str,
        title: &str,
        key: &DeployKey,
    ) -> Reply<KeyAnswer> {
        let route = format!("repos/{}/{repository}/keys", self.login);
        let body = json!({ "title": title, "key": key.key, "read_only": key.read_only });
        let answer: Json = self.request(&Method::POST, &route, Some(&body)).await?;
        Ok(read::<KeyAnswer>(answer)?.0)
    }

    /// Deletes the deploy key held as `id` of the owner's repository `repository`.
    pub(super) async fn remove_key(&self, repository: &str, id: &str) -> Reply<()> {
        let key: u64 = id
            .parse()
            .map_err(|_| Rejected::refused(format!("invalid deploy key id `{id}`")))?;
        let route = format!("repos/{}/{repository}/keys/{key}", self.login);
        self.request(&Method::DELETE, &route, None).await.map(drop)
    }
}
