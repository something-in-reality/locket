//! An organization's members: their declaration, the answer GitHub reads them in, and the
//! client's read of them.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::http::Answer;
use crate::kind::Info;
use crate::plan::{Fields, Listed, Listing};
use crate::resource::Kind as ResourceKind;

use super::{Client, Kind, Reply, UserAnswer};

/// What the plan knows of a membership.
pub(super) const INFO: Info = Info::new(super::step(crate::forge::Step::Membership));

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

/// A membership as GitHub answers it, in the member locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct MembershipAnswer {
    pub(super) role: String,
}

impl Answer for MembershipAnswer {
    #[rustfmt::skip]
    const IGNORED: &'static [&'static str] = &[
        "url", "state", "direct_membership", "enterprise_teams_providing_indirect_membership",
        "organization_url", "organization", "user", "permissions",
    ];
}

/// Returns the membership of `user` in the organization `login`, of `role`, as listed.
pub(super) fn membership_listed(login: &str, user: &str, role: &str) -> Listed {
    Listed {
        kind: ResourceKind::Forge(Kind::Membership {
            user: user.to_owned(),
        }),
        id: format!("{login}/{user}"),
        fields: Fields::from([(String::from("role"), Json::from(role))]),
    }
}

impl Client {
    /// Returns the members of the organization `login`, listed by role, and those `scope` names
    /// that the lists lack: an invitation not yet accepted is a membership, held as the role it
    /// was sent with. A user is named as `scope` spells it, in whatever case GitHub lists it.
    pub(super) async fn members(&self, login: &str, scope: &[&Kind]) -> Reply<Listing> {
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
}
