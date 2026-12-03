//! A user's membership of the owner's organization.

use crate::engine::{Context, Held, Kind, Known, Listing, Refused};
use crate::github::{Client, Member};
use crate::http::Call;

use super::{Github, Login, kept, notes};

/// A user's membership of an organization: a member or an owner of it. A user invited and not
/// yet a member holds the role invited with.
#[derive(Debug)]
pub(crate) struct Membership;

impl Kind for Membership {
    type Provider = Github;
    type Key = Login;
    type State = Member;

    const NAME: &'static str = "membership";

    fn desired(cx: &Context<'_, Github>) -> Result<Vec<(Login, Known<Member>)>, Refused> {
        Ok(cx
            .file
            .members
            .iter()
            .map(|(user, member)| (Login::new(user), Known::Now(*member)))
            .collect())
    }

    /// Lists the organization's members by role, and the users the file names that the lists
    /// lack. An owner that is a user holds none, and fails the read where the file names one.
    async fn list(c: &Client) -> Call<Listing<Self>> {
        let owner = c.held_owner(&c.login).await?;
        if !owner.is_organization() {
            return if c.scope.members.is_empty() {
                Ok(Listing::default())
            } else {
                Err(c.not_organization().into())
            };
        }
        let declared: Vec<&str> = c.scope.members.iter().map(String::as_str).collect();
        let (members, unseen) = c.members(&c.login, &declared).await?;
        Ok(Listing {
            held: members
                .into_iter()
                .map(|(user, role)| Held {
                    id: format!("{}/{user}", c.login),
                    key: Login::new(&user),
                    state: Member { role },
                })
                .collect(),
            notes: notes(unseen),
        })
    }

    async fn create(c: &Client, key: &Login, desired: &Member) -> Call<Held<Self>> {
        set(c, key, format!("{}/{key}", c.login), desired).await
    }

    async fn update(c: &Client, held: &Held<Self>, desired: &Member) -> Call<Held<Self>> {
        set(c, &held.key, held.id.clone(), desired).await
    }

    /// Removes the user, which cancels an invitation not yet accepted.
    async fn delete(c: &Client, held: &Held<Self>) -> Call<()> {
        Ok(c.remove_membership(held.key.as_str()).await?)
    }
}

/// Sets the role of `key`, held as `id`, to `desired`.
async fn set(c: &Client, key: &Login, id: String, desired: &Member) -> Call<Held<Membership>> {
    let answer = c.set_membership(key.as_str(), desired).await?;
    let state = Member { role: answer.role };
    kept(desired, &state)?;
    Ok(Held {
        key: key.clone(),
        id,
        state,
    })
}
