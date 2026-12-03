//! [`Kind`]: what the plan and the pass know of a provider's kind, stated once beside it:
//! its [`Info`], how it names a listed object, and how a held value agrees with a declared one;
//! and [`Step`], the pass's order of the kinds.

use std::cmp::Reverse;
use std::fmt;
use std::time::Duration;

use serde_json::Value as Json;

use crate::forge::{self, Forge};
use crate::plan::{Difference, Fields};

/// A kind of each provider, in the order the pass creates them; it deletes them in the reverse
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display)]
pub(crate) enum Step {
    /// Cloudflare's DNS records.
    #[strum(to_string = "cloudflare dns_record")]
    DnsRecord,
    /// Cloudflare's zone settings.
    #[strum(to_string = "cloudflare setting")]
    Setting,
    /// Cloudflare's bot management.
    #[strum(to_string = "cloudflare bot_management")]
    BotManagement,
    /// Cloudflare's R2 buckets.
    #[strum(to_string = "cloudflare r2_bucket")]
    R2Bucket,
    /// A forge's kinds, each in its own step.
    #[strum(to_string = "{forge} {kind}")]
    Forge {
        /// The forge.
        forge: Forge,
        /// Its kind's step.
        kind: forge::Step,
    },
    /// Resend's domains.
    #[strum(to_string = "resend domain")]
    Domain,
    /// Google Cloud's network of a locket in a project.
    #[strum(to_string = "google-cloud network")]
    Network,
    /// Google Cloud's subnets of a custom-mode network locket did not create.
    #[strum(to_string = "google-cloud subnetwork")]
    Subnetwork,
    /// Google Cloud's addresses.
    #[strum(to_string = "google-cloud address")]
    Address,
    /// Google Cloud's firewall rules.
    #[strum(to_string = "google-cloud firewall")]
    Firewall,
    /// Google Cloud's service account of a locket's store hosts in a project.
    #[strum(to_string = "google-cloud service_account")]
    ServiceAccount,
    /// Google Cloud's workload identity pool of a locket in a project.
    #[strum(to_string = "google-cloud pool")]
    Pool,
    /// Google Cloud's identity providers of hosts' buckets.
    #[strum(to_string = "google-cloud provider")]
    Provider,
    /// Google Cloud's buckets: the bucket of a locket's store hosts in a project, and hosts'.
    #[strum(to_string = "google-cloud bucket")]
    Bucket,
    /// Google Cloud's snapshot schedules.
    #[strum(to_string = "google-cloud snapshots")]
    Snapshots,
    /// Google Cloud's instances.
    #[strum(to_string = "google-cloud instance")]
    Instance,
    /// Google Cloud's image, upload and bucket an interrupted creation of an instance left.
    #[strum(to_string = "google-cloud staging")]
    Staging,
}

/// When the pass makes a change: in its kind's step, or in that step's deletion, which runs after
/// every step, the steps' deletions in reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    /// A creation, an update or a replacement.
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
    /// The provider creates it on request, and locket removes it as the [`Removal`] says.
    OnRequest(Removal),
    /// It exists with its parent: locket neither creates nor removes it.
    WithParent,
}

/// How locket removes an object of a kind the provider creates on request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    /// Deleted.
    Delete,
    /// Archived: its boolean `field` set to true, which the provider names `past` once done: a
    /// repository is archived.
    Archive {
        /// The field an archived object holds true.
        field: &'static str,
        /// Its past participle, as the pass reports it.
        past: &'static str,
    },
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
        replace: "replace",
        remove: "",
    };
}

/// What the plan and the pass know of a kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Info {
    /// The kind's step.
    pub(crate) step: Step,
    /// How an object of it comes to exist, and how locket removes one.
    pub(crate) exists: Exists,
    /// The fields only a new object takes.
    pub(crate) replaced_by: &'static [&'static str],
    /// The fields the provider sets after its call returns: a change requests them, and the next
    /// plan reads them.
    pub(crate) asynchronous: &'static [&'static str],
    /// What a change does, as the plan prints it.
    pub(crate) effects: Effects,
    /// How long one change has to finish.
    pub(crate) limit: Duration,
}

/// How long an account's read, and one change of a kind that states no other limit, has to
/// finish: longer than a request waits out its rate limits
/// ([`http::LIMITED`](crate::http::LIMITED)).
pub(crate) const LIMIT: Duration = Duration::from_secs(300);

impl Info {
    /// Returns the information of a kind of `step` the provider creates and deletes plainly, and
    /// whose fields it changes in place.
    pub(crate) const fn new(step: Step) -> Info {
        Info {
            step,
            exists: Exists::OnRequest(Removal::Delete),
            replaced_by: &[],
            asynchronous: &[],
            effects: Effects::PLAIN,
            limit: LIMIT,
        }
    }

    /// Returns whether a change of `field` needs a new object.
    pub(crate) fn replaces(&self, field: &str) -> bool {
        self.replaced_by.contains(&field)
    }

    /// Returns whether the provider sets `field` after its call returns.
    pub(crate) fn is_asynchronous(&self, field: &str) -> bool {
        self.asynchronous.contains(&field)
    }
}

/// A provider's kind of resource, written as `<name>/<key>`, or `<name>` for the one object of a
/// kind.
pub(crate) trait Kind: fmt::Display {
    /// Returns what the plan and the pass know of the kind.
    fn info(&self) -> &'static Info;

    /// Returns the fields the kind declares where the declaration leaves them out, each a value
    /// the provider itself takes when a create omits it: the plan compares them as declared, and
    /// a create sends them. None.
    fn defaults(&self) -> Fields<Json> {
        Fields::new()
    }

    /// Returns the fields of `declared` the plan compares with `held`, what the provider holds:
    /// each of them.
    fn compared(&self, _held: &Fields<Json>, declared: &Fields<Json>) -> Fields<Json> {
        declared.clone()
    }

    /// Returns whether `self`, a declared kind, names `listed`, a kind the provider lists: they
    /// are equal.
    fn names(&self, listed: &Self) -> bool
    where
        Self: Sized + PartialEq,
    {
        self == listed
    }

    /// Returns the kind's key without its discriminator, the member that tells apart the objects
    /// one name holds, with the field and value that hold the discriminator. Where an account
    /// declares at most one object and holds at most one under that key, the plan identifies
    /// the object by it and compares the discriminator as a field. None: the key holds no
    /// discriminator.
    fn discriminator(&self) -> Option<(Self, String, Json)>
    where
        Self: Sized,
    {
        None
    }

    /// Returns whether `held`, the value of `field` the provider holds, agrees with `declared`:
    /// they are equal.
    fn agrees(&self, _field: &str, held: Option<&Json>, declared: &Json) -> bool {
        held == Some(declared)
    }

    /// Returns whether setting `difference` needs a new object: its field is one only a new
    /// object takes ([`Info::replaces`]).
    fn replaces(&self, difference: &Difference) -> bool {
        self.info().replaces(&difference.field)
    }
}
