//! [`Info`]: what the plan and the pass know of a kind, stated once beside the kind, and
//! [`Step`], the pass's order of the kinds.

use std::cmp::Reverse;
use std::fmt;

/// A kind of each provider, in the order the pass creates them; it deletes them in the reverse
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display)]
pub(crate) enum Step {
    /// Compute Engine's static addresses.
    #[strum(to_string = "google address")]
    Address,
    /// Compute Engine's instances.
    #[strum(to_string = "google instance")]
    Instance,
    /// Compute Engine's firewall rules.
    #[strum(to_string = "google firewall")]
    Firewall,
    /// Cloudflare's DNS records.
    #[strum(to_string = "cloudflare dns_record")]
    DnsRecord,
    /// Cloudflare's zone settings.
    #[strum(to_string = "cloudflare setting")]
    Setting,
    /// Cloudflare's bot management.
    #[strum(to_string = "cloudflare bot_management")]
    BotManagement,
    /// GitHub's organizations.
    #[strum(to_string = "github organization")]
    Organization,
    /// GitHub's memberships.
    #[strum(to_string = "github membership")]
    Membership,
    /// GitHub's repositories.
    #[strum(to_string = "github repository")]
    Repository,
    /// GitHub's deploy keys.
    #[strum(to_string = "github deploy_key")]
    DeployKey,
    /// Resend's domains.
    #[strum(to_string = "resend domain")]
    Domain,
}

/// When the pass makes a change: in its kind's step, or in that step's deletion, which runs after
/// every step, the steps' deletions in reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    /// A creation, an adoption, an update, a replacement, or a deletion that runs first.
    Step(Step),
    /// A deletion or an archiving.
    Deletion(Reverse<Step>),
}

impl fmt::Display for Phase {
    /// Writes `<provider> <kind>`, then ` deletion` for a deletion.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Phase::Step(step) => write!(f, "{step}"),
            Phase::Deletion(Reverse(step)) => write!(f, "{step} deletion"),
        }
    }
}

/// How an object of a kind comes to exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exists {
    /// The provider creates it on request, and belmont removes it as [`Removal`] says.
    OnRequest,
    /// It exists with its parent: belmont neither creates nor removes it, and orphans it.
    WithParent,
}

/// How belmont removes an object of a kind the provider creates on request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    /// Deleted in its kind's deletion step, after every creation.
    Delete,
    /// Deleted in its kind's own step, before its successor is created: a host's machine, so one
    /// host's seed runs on one machine.
    DeleteFirst,
    /// Archived, then orphaned.
    Archive,
}

/// What a change of a resource of a kind does beside setting its fields, as the plan prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Effects {
    /// What an update does beside setting the fields.
    pub(crate) update: Option<&'static str>,
    /// What a replacement does.
    pub(crate) replace: &'static str,
    /// What a removal does.
    pub(crate) remove: &'static str,
}

impl Effects {
    /// The effects of a kind deleted and created plainly.
    pub(crate) const PLAIN: Effects = Effects {
        update: None,
        replace: "deletes it, then creates it",
        remove: "deletes it",
    };
}

/// What the plan and the pass know of a kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Info {
    /// The kind's step.
    pub(crate) step: Step,
    /// How an object of it comes to exist.
    pub(crate) exists: Exists,
    /// How belmont removes one.
    pub(crate) removal: Removal,
    /// The fields only a new object takes.
    pub(crate) replaced_by: &'static [&'static str],
    /// The kinds whose objects may hold a field an object of this kind assigns: while one of
    /// them can only be orphaned, an object of this kind is kept.
    pub(crate) pointed_at_by: &'static [Step],
    /// What a change does, as the plan prints it.
    pub(crate) effects: Effects,
}

impl Info {
    /// Returns the information of a kind of `step` the provider creates and deletes plainly, and
    /// whose fields it changes in place.
    pub(crate) const fn new(step: Step) -> Info {
        Info {
            step,
            exists: Exists::OnRequest,
            removal: Removal::Delete,
            replaced_by: &[],
            pointed_at_by: &[],
            effects: Effects::PLAIN,
        }
    }

    /// Returns whether a change of `field` needs a new object.
    pub(crate) fn replaces(&self, field: &str) -> bool {
        self.replaced_by.contains(&field)
    }
}
