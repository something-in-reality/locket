//! [`Region`] and [`Sender`]: a Resend domain a host sends from, as its `locket.resend.<domain>`
//! states it.

use protocol::process::SecretName;
use serde::{Deserialize, Serialize};

/// A region Resend sends from.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::Display,
)]
pub enum Region {
    /// North Virginia.
    #[serde(rename = "us-east-1")]
    #[strum(serialize = "us-east-1")]
    UsEast1,
    /// Ireland.
    #[serde(rename = "eu-west-1")]
    #[strum(serialize = "eu-west-1")]
    EuWest1,
    /// São Paulo.
    #[serde(rename = "sa-east-1")]
    #[strum(serialize = "sa-east-1")]
    SaEast1,
    /// Tokyo.
    #[serde(rename = "ap-northeast-1")]
    #[strum(serialize = "ap-northeast-1")]
    ApNortheast1,
}

/// A Resend domain a host sends from, as its `locket.resend.<domain>` states it: the region
/// Resend sends from, and the sealed secret of a module the host lists that holds the API key
/// `deploy` manages the domain with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sender {
    /// Where Resend sends the domain's mail from.
    pub region: Region,
    /// The name of the sealed secret that holds the API key.
    pub key: SecretName,
}
