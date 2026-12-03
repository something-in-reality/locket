//! [`Forge`]: the host of the owner's source, as `accounts/<forge>/<owner>.toml` declares it: an
//! owner's organization settings and members, its repositories and their deploy keys
//! ([`Kind`]). The crate reaches a forge through this module alone: its owner's file, its kinds
//! and their [`Step`]s, and its client. GitHub is the one forge. An app's `source` and every
//! flake input are flake references, which name no forge.

pub use crate::github::Kind;
pub(crate) use crate::github::Owner;

/// A forge: the service whose API holds an owner's repositories.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    strum::Display,
    strum::EnumString,
    strum::VariantNames,
)]
#[strum(serialize_all = "lowercase")]
pub enum Forge {
    /// GitHub.
    Github,
}

/// A forge's kinds, in the order the pass creates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum Step {
    /// An organization's settings.
    Organization,
    /// A user's membership of an organization.
    Membership,
    /// A repository.
    Repository,
    /// A repository's deploy key.
    DeployKey,
}
