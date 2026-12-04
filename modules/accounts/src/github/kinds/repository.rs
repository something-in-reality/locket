//! A repository of the owner.

use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::github::Repository as Settings;
use crate::http::{self, Call, Failure};

use super::{Github, Login, agreeing, changed, members, unreturned};

/// A repository: archived where the file no longer states it, never deleted. An archived
/// repository is frozen, so only its `archived` is compared, unless the file states it
/// unarchived: it is then unarchived first and set as the file states in the same update.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Repository;

impl Kind for Repository {
    type Provider = Github;
    type Key = Login;
    type State = Settings;

    const NAME: &'static str = "repository";
    const UNDECLARED: Undeclared<Settings> = Undeclared::Retire(|held| Settings {
        archived: Some(true),
        ..held.clone()
    });

    /// An undeclared repository is archived: GitHub then holds it read-only.
    fn effect(_: &Login, _: &Settings, desired: Option<&Settings>) -> Option<&'static str> {
        desired
            .is_some_and(|desired| desired.archived == Some(true))
            .then_some("read-only once archived")
    }

    /// Returns each repository with its own settings over the shared `[repository]` ones.
    fn desired(cx: &Context<'_, Github>) -> Result<Vec<(Login, Known<Settings>)>, Refused> {
        Ok(cx
            .file
            .repositories
            .iter()
            .map(|(name, table)| {
                let key = Login::new(name);
                let declared = table.settings.over(&cx.file.repository);
                let state = match cx.observed.get::<Repository>(cx.account, &key) {
                    Some(held)
                        if held.state.archived == Some(true)
                            && declared.archived != Some(false) =>
                    {
                        let archived = Settings {
                            archived: declared.archived,
                            ..Settings::default()
                        };
                        agreeing(&archived, &held.state)
                    }
                    Some(held) => agreeing(&declared, &held.state),
                    None => declared,
                };
                (key, Known::Now(state))
            })
            .collect())
    }

    /// Lists the organization's repositories, or the token's user's own.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Login, Known<Settings>)],
    ) -> Call<Listing<Self>> {
        let owner = c.held_owner(&c.login).await?;
        let repositories = c.repositories(&owner).await?;
        let held: Vec<Held<Self>> = repositories
            .into_iter()
            .map(|repository| Held {
                state: repository.state(),
                id: repository.id.to_string(),
                key: Login::new(&repository.name),
            })
            .collect();
        let notes = unreturned(declared, &held);
        Ok(Listing {
            held,
            notes,
            ..Listing::default()
        })
    }

    /// Creates the repository private, sets `desired`, and reads it until GitHub finds it.
    async fn create(c: &Client<'_, Self>, key: &Login, desired: &Settings) -> Call<Held<Self>> {
        c.create_repository(key.as_str(), &members(desired)).await?;
        let reading = || c.repository(key.as_str());
        let created = http::settled(http::Attempt::is_absent, reading).await?;
        Ok(Held {
            key: key.clone(),
            id: created.id.to_string(),
            state: created.state(),
        })
    }

    /// Sets the fields of `desired` that differ from `held`, and reads the repository again.
    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &Settings,
    ) -> Call<Held<Self>> {
        let name = held.key.as_str();
        c.edit(name, &changed(&held.state, desired)).await?;
        let updated = c.repository(name).await?;
        Ok(Held {
            key: held.key.clone(),
            id: held.id.clone(),
            state: updated.state(),
        })
    }

    async fn delete(_: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        Err(Failure::Refused(format!(
            "repository `{}` is archived, never deleted",
            held.key
        )))
    }
}
