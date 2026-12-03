//! A deploy key of a repository of the owner.

use std::collections::BTreeSet;
use std::fmt;

use crate::engine::{Address, Client, Context, Held, Kind, Known, Listing, Refused};
use crate::github::DeployKey as Settings;
use crate::http::{Attempt as _, Call};

use super::{Github, Login, Repository};

/// A deploy key's repository and title.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Titled {
    /// The repository.
    pub(crate) repository: Login,
    /// The key's title, which GitHub tells keys of a repository apart by.
    pub(crate) title: String,
}

impl fmt::Display for Titled {
    /// Writes `<repository>/<title>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.repository, self.title)
    }
}

/// A deploy key of a repository. GitHub changes none of its fields: a difference replaces it.
#[derive(Debug)]
pub(crate) struct DeployKey;

impl Kind for DeployKey {
    type Provider = Github;
    type Key = Titled;
    type State = Settings;

    const NAME: &'static str = "deploy_key";
    const AFTER: &[&'static str] = &[Repository::NAME];

    /// Returns each key the file states, waiting on its repository where GitHub holds none yet.
    fn desired(cx: &Context<'_, Github>) -> Result<Vec<(Titled, Known<Settings>)>, Refused> {
        let mut keys = Vec::new();
        for (name, table) in &cx.file.repositories {
            let repository = Login::new(name);
            let exists = cx
                .observed
                .get::<Repository>(cx.account, &repository)
                .is_some();
            for (title, key) in &table.deploy_keys {
                let known = if exists {
                    Known::Now(key.clone())
                } else {
                    Known::After(Address {
                        provider: <Github as crate::engine::Provider>::NAME,
                        account: cx.account.to_owned(),
                        kind: Repository::NAME,
                        key: repository.to_string(),
                    })
                };
                let key = Titled {
                    repository: repository.clone(),
                    title: title.clone(),
                };
                keys.push((key, known));
            }
        }
        Ok(keys)
    }

    fn replaces(_: &Settings, _: &Settings) -> bool {
        true
    }

    /// Lists the keys of each repository the file states a key of. A repository GitHub holds none
    /// of holds no key.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Titled, Known<Settings>)],
    ) -> Call<Listing<Self>> {
        let keyed: BTreeSet<&str> = declared
            .iter()
            .map(|(key, _)| key.repository.as_str())
            .collect();
        let mut listing = Listing::default();
        for name in keyed {
            let (keys, unseen) = match c.keys(name).await {
                Ok(keys) => keys,
                Err(rejected) if rejected.is_absent() => continue,
                Err(rejected) => return Err(rejected.into()),
            };
            listing.notes.extend(crate::http::unread(unseen));
            listing.held.extend(keys.into_iter().map(|key| Held {
                state: key.state(),
                id: key.id.to_string(),
                key: Titled {
                    repository: Login::new(name),
                    title: key.title,
                },
            }));
        }
        Ok(listing)
    }

    async fn create(c: &Client<'_, Self>, key: &Titled, desired: &Settings) -> Call<Held<Self>> {
        let created = c
            .create_key(key.repository.as_str(), &key.title, desired)
            .await?;
        Ok(Held {
            key: key.clone(),
            id: created.id.to_string(),
            state: created.state(),
        })
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &Settings) -> Call<Held<Self>> {
        unreachable!("a difference of a deploy key replaces it (`Kind::replaces`)")
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        Ok(c.remove_key(held.key.repository.as_str(), &held.id).await?)
    }
}
