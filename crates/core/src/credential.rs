use derive_more::Debug;
use serde::{Deserialize, Serialize};

use crate::{HostName, PublicKey, SecretKey};

/// What a host needs to join its locket.
///
/// `locket key` writes it, and `locket host` reads it. Its file is JSON.
///
/// # Examples
///
/// ```
/// use locket_core::{Credential, SecretKey, Storage, derive_key};
///
/// let locket = SecretKey::generate();
/// let key = derive_key(&locket, "server");
/// let credential = Credential {
///     name: "server".parse()?,
///     locket: locket.public(),
///     log_host: key.public(),
///     storage: Some(Storage { url: "file:///var/lib/locket/log".into(), key: None }),
///     key,
/// };
///
/// let file = serde_json::to_string(&credential)?;
/// assert_eq!(serde_json::from_str::<Credential>(&file)?.name, credential.name);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credential {
    /// The name of the host.
    pub name: HostName,
    /// The key of the host, which is derived from that of the locket.
    pub key: SecretKey,
    /// The public key of the locket.
    pub locket: PublicKey,
    /// The endpoint ID of the log host.
    pub log_host: PublicKey,
    /// The storage of the log, on the log host.
    pub storage: Option<Storage>,
}

/// Where the log host stores the log.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Storage {
    /// The bucket, `gs://<name>`, or the directory, `file:///<path>`.
    pub url: String,
    /// The JSON key of the service account that accesses the bucket.
    #[debug(skip)]
    pub key: Option<String>,
}
