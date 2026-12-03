//! A repository's deploy keys: their declaration, the answer GitHub reads them in, and the
//! client's calls on them.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::http::{Answer, Unseen};
use crate::kind::Info;
use crate::plan::{Fields, Listed, Listing};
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
    /// The public key.
    key: String,
    /// Whether the key reads only.
    #[serde(default)]
    read_only: bool,
}

/// A deploy key as GitHub answers it, in the members locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct KeyAnswer {
    id: u64,
    title: String,
    key: String,
    read_only: bool,
}

impl KeyAnswer {
    /// Returns the key of the repository `repository` as listed: its type and base64, and
    /// whether it is read-only.
    pub(super) fn listed(self, repository: &str) -> Listed {
        let text = match key_tokens(&self.key) {
            Some((kind, data)) => format!("{kind} {data}"),
            None => self.key.trim().to_owned(),
        };
        Listed {
            kind: ResourceKind::Forge(Kind::DeployKey {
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
pub(super) fn key_tokens(key: &str) -> Option<(&str, &str)> {
    let mut tokens = key.split_whitespace();
    Some((tokens.next()?, tokens.next()?))
}

impl Client {
    /// Returns the deploy keys of the owner's repository `name`.
    pub(super) async fn keys(&self, name: &str) -> Reply<Listing> {
        let route = format!("repos/{}/{name}/keys", self.login);
        let (keys, unseen): (Vec<KeyAnswer>, _) = self.list(&route).await?;
        Ok(Listing {
            listed: keys.into_iter().map(|key| key.listed(name)).collect(),
            unseen,
            ..Listing::default()
        })
    }

    /// Creates the deploy key `title` of the owner's repository `repository` from `fields`, and
    /// returns the key GitHub answers.
    pub(super) async fn create_key(
        &self,
        repository: &str,
        title: &str,
        fields: &Fields<Json>,
    ) -> Reply<Listed> {
        let key = fields
            .get("key")
            .and_then(Json::as_str)
            .ok_or_else(|| Rejected::refused("missing `key` of deploy key"))?;
        let read_only = fields
            .get("read_only")
            .and_then(Json::as_bool)
            .unwrap_or_default();
        let route = format!("repos/{}/{repository}/keys", self.login);
        let body = json!({ "title": title, "key": key, "read_only": read_only });
        let (created, _): (KeyAnswer, Unseen) =
            read(self.request(&Method::POST, &route, Some(&body)).await?)?;
        Ok(created.listed(repository))
    }
}
