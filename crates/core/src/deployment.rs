use std::collections::{BTreeMap, BTreeSet};

use derive_more::{Display, From};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::{
    Digest, Event, HostName, Key, PublicKey, Recipient, Signed, SignedError, StorePath, Verified,
};

/// The desired state of a locket: the value of the event `deployment`.
///
/// The event's blob is the configuration, a `tar.zst` archive of the flake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    /// The hosts of the locket, signed by the locket's key.
    pub members: Signed<Members>,
    /// The host that stores the log.
    pub log: HostName,
    /// The host that builds the NixOS systems.
    pub builder: HostName,
    /// The system of each host.
    pub systems: BTreeMap<HostName, StorePath>,
    /// The remote objects whose deletion the user confirmed, by the provider's id.
    ///
    /// An object that is created later has another id and is not covered.
    pub deletions: BTreeSet<(Namespace, RemoteId)>,
}

/// The unit that a provider lists as a whole, such as a DNS zone.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Display, From, Serialize, Deserialize,
)]
pub struct Namespace(String);

/// The id that a provider gives to a remote object.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Display, From, Serialize, Deserialize,
)]
pub struct RemoteId(String);

/// The hosts of a locket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Members {
    /// Incremented by each change.
    pub version: u64,
    /// The hosts by name.
    pub hosts: BTreeMap<HostName, Member>,
}

/// The public keys and the authority of one host.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// The host's public key, which addresses and authenticates it.
    pub endpoint_id: PublicKey,
    /// The public half of the host's age identity.
    #[serde_as(as = "DisplayFromStr")]
    pub recipient: Recipient,
    /// Whether the host can sign deployments and open shells on other hosts.
    pub deploy: bool,
}

impl Members {
    /// Returns the host that `endpoint_id` identifies.
    #[must_use]
    pub fn get(&self, endpoint_id: &PublicKey) -> Option<(&HostName, &Member)> {
        self.hosts
            .iter()
            .find(|(_, member)| member.endpoint_id == *endpoint_id)
    }
}

/// A deployment that a host has accepted.
///
/// Only [`accept`] returns one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Accepted {
    /// The signed event, which the host stores and sends to its peers.
    pub event: Signed<Event>,
    /// The public key of the locket.
    pub locket: PublicKey,
    /// The version of the deployment.
    pub version: u64,
    /// The digest of the configuration.
    pub configuration: Digest,
    /// The deployment.
    pub deployment: Deployment,
    /// The verified members of the deployment.
    pub members: Members,
}

/// An error that is returned if a host rejects a deployment.
#[derive(Debug, thiserror::Error)]
pub enum Rejected {
    /// The event or its members have an invalid signature or encoding.
    #[error("failed to read the deployment")]
    Invalid(#[from] SignedError),
    /// The event has another key than `deployment`, no value or no blob.
    #[error("the event is not a deployment")]
    NotDeployment,
    /// The given key signed the members, and it is not the locket's key.
    #[error("the members are signed by {0}, not by the locket's key")]
    Members(PublicKey),
    /// The given key signed the event, and it is neither the locket's key nor that of a member whose
    /// `deploy` is true.
    #[error("{0} is not authorized to deploy")]
    Signer(PublicKey),
    /// The version of the deployment is not greater than the accepted one, which is given second.
    #[error("version {0} is not greater than the accepted version {1}")]
    Version(u64, u64),
    /// The version of the members is lower than the accepted one, which is given second.
    #[error("version {0} of the members is lower than the accepted version {1}")]
    MembersVersion(u64, u64),
}

// r[deployment.authorized]
// r[deployment.monotonic]
/// Decides whether a host of the locket with the public key `locket` accepts a deployment.
///
/// `newest` is the newest deployment that the host has accepted. The members that the deployment
/// itself contains decide whether its signer is authorized.
///
/// # Errors
///
/// Returns [`Rejected`] if the event is not a deployment, is not authorized, or does not succeed
/// `newest`.
pub fn accept(
    event: Signed<Event>,
    locket: &PublicKey,
    newest: Option<&Accepted>,
) -> Result<Accepted, Rejected> {
    let Verified { signer, value } = event.verify()?;
    let (Key::Deployment, Some(json), Some(blob)) = (&value.key, value.value, value.blob) else {
        return Err(Rejected::NotDeployment);
    };
    let deployment: Deployment = serde_json::from_value(json).map_err(SignedError::Encoding)?;
    let members = deployment.members.verify()?;
    if members.signer != *locket {
        return Err(Rejected::Members(members.signer));
    }
    let next = Accepted {
        event,
        locket: *locket,
        version: value.version,
        configuration: blob,
        deployment,
        members: members.value,
    };
    if !next.authorizes(&signer, &Key::Deployment) {
        return Err(Rejected::Signer(signer));
    }
    if let Some(newest) = newest {
        if next.version <= newest.version {
            return Err(Rejected::Version(next.version, newest.version));
        }
        let (found, accepted) = (next.members.version, newest.members.version);
        if found < accepted {
            return Err(Rejected::MembersVersion(found, accepted));
        }
    }
    Ok(next)
}

impl Accepted {
    // r[log.signed]
    /// Returns whether `signer` is authorized to sign an event with the key `key`.
    ///
    /// A deployment requires the locket's key or a member whose `deploy` is true, and an event of a
    /// host this host. Any other event requires the locket's key or a member.
    #[must_use]
    pub fn authorizes(&self, signer: &PublicKey, key: &Key) -> bool {
        let is_locket = *signer == self.locket;
        let member = self.members.get(signer);
        match key {
            Key::Deployment => is_locket || member.is_some_and(|(_, member)| member.deploy),
            Key::Host(host, _) => member.is_some_and(|(name, _)| name == host),
            Key::App(..) => is_locket || member.is_some(),
        }
    }
}
