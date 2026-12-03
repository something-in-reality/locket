//! An organization's members: their declaration, the answer GitHub reads them in, and the
//! client's read of them.

use std::collections::{BTreeMap, BTreeSet};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::to_value;

use super::{Client, Reply, UserAnswer, read};

/// A user's role in an organization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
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
    pub(super) role: Role,
}

/// A membership as GitHub answers it, in the member locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct MembershipAnswer {
    pub(super) role: Role,
}

impl Client {
    /// Returns the members of the organization `login`, listed by role, and those of `declared`
    /// that the lists lack: an invitation not yet accepted is a membership, held as the role it
    /// was sent with. A user is named as `declared` spells it, in whatever case GitHub lists it.
    pub(super) async fn members(
        &self,
        login: &str,
        declared: &[&str],
    ) -> Reply<Vec<(String, Role)>> {
        let known: BTreeMap<String, &str> = declared
            .iter()
            .rev()
            .map(|user| (user.to_lowercase(), *user))
            .collect();
        let mut members = Vec::new();
        let mut seen = BTreeSet::new();
        for role in [Role::Admin, Role::Member] {
            let name: &str = role.into();
            let route = format!("orgs/{login}/members?role={name}");
            let users: Vec<UserAnswer> = self.list(&route).await?;
            for user in users {
                let lower = user.login.to_lowercase();
                let spelled = known.get(&lower).copied().unwrap_or(user.login.as_str());
                members.push((spelled.to_owned(), role));
                seen.insert(lower);
            }
        }
        for (lower, user) in known {
            if seen.contains(&lower) {
                continue;
            }
            let route = format!("orgs/{login}/memberships/{user}");
            if let Some(membership) = self.find::<MembershipAnswer>(&route).await? {
                members.push((user.to_owned(), membership.role));
            }
        }
        Ok(members)
    }

    /// Sets the role of `user` in the owner's organization, which invites a user who is not a
    /// member, and returns GitHub's answer.
    pub(super) async fn set_membership(
        &self,
        user: &str,
        member: &Member,
    ) -> Reply<MembershipAnswer> {
        let route = format!("orgs/{}/memberships/{user}", self.login);
        let body = to_value(member).expect("a role serializes");
        let answer = self.request(&Method::PUT, &route, Some(&body)).await?;
        read(answer)
    }

    /// Removes `user` from the owner's organization, or cancels the invitation not yet accepted.
    pub(super) async fn remove_membership(&self, user: &str) -> Reply<()> {
        let route = format!("orgs/{}/memberships/{user}", self.login);
        self.request(&Method::DELETE, &route, None).await.map(drop)
    }
}
