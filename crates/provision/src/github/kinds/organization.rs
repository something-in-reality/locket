//! The organization of an owner.

use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused, Undeclared};
use crate::github::{Organization as Settings, OrganizationAnswer};
use crate::http::{Call, Failure};

use super::{Github, Login, agreeing, changed, unreturned};

/// An organization's settings. It exists with its owner: it is read only where the file states it,
/// and never created or removed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Organization;

impl Kind for Organization {
    type Provider = Github;
    type Key = Login;
    type State = Settings;

    const NAME: &'static str = "organization";
    const UNDECLARED: Undeclared<Settings> = Undeclared::Keep;

    fn desired(cx: &Context<'_, Github>) -> Result<Vec<(Login, Known<Settings>)>, Refused> {
        let Some(declared) = &cx.file.organization else {
            return Ok(Vec::new());
        };
        let key = Login::new(cx.account);
        let state = match cx.observed.get::<Organization>(cx.account, &key) {
            Some(held) => agreeing(declared, &held.state),
            None => declared.clone(),
        };
        Ok(vec![(key, Known::Now(state))])
    }

    /// Returns the organization's settings where the file states them. An owner that is a user
    /// fails the read.
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Login, Known<Settings>)],
    ) -> Call<Listing<Self>> {
        if declared.is_empty() {
            return Ok(Listing::default());
        }
        let owner = c.held_owner(&c.login).await?;
        if !owner.is_organization() {
            return Err(c.not_organization().into());
        }
        let (organization, unseen): (OrganizationAnswer, _) =
            c.fetch(&format!("orgs/{}", c.login)).await?;
        let held = vec![Held {
            key: Login::new(&c.login),
            id: organization.id.to_string(),
            state: organization.state(),
        }];
        let mut notes = crate::http::unread(unseen);
        notes.extend(unreturned(declared, &held));
        Ok(Listing {
            held,
            notes,
            failed: Vec::new(),
        })
    }

    async fn create(_: &Client<'_, Self>, key: &Login, _: &Settings) -> Call<Held<Self>> {
        Err(Failure::Refused(format!(
            "organization `{key}` exists with its owner"
        )))
    }

    /// Sets the fields of `desired` that differ from `held`.
    async fn update(
        c: &Client<'_, Self>,
        held: &Held<Self>,
        desired: &Settings,
    ) -> Call<Held<Self>> {
        let answer = c.set_organization(&changed(&held.state, desired)).await?;
        Ok(Held {
            key: held.key.clone(),
            id: held.id.clone(),
            state: answer.state(),
        })
    }

    async fn delete(_: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        Err(Failure::Refused(format!(
            "organization `{}` exists with its owner",
            held.key
        )))
    }
}
