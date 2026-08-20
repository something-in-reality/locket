//! The embedded register: reserved by the lock's grammar, composed by
//! nothing. It implements [`Build`] so the register set is complete at the
//! type level, and reaching it refuses by name.

use anyhow::{Result, bail};
use identity::Name;
use lock::{Cluster, Lock};

use crate::nix::Options;
use crate::{Artifact, Build};

/// A host declared under `[embedded]`. The grammar validates the table and
/// composes no closure for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Embedded;

impl Build for Embedded {
    async fn build(
        &self,
        _lock: &Lock,
        _cluster: &Cluster,
        host: &Name,
        _options: &Options,
    ) -> Result<Artifact> {
        bail!("the embedded register is not implemented; it builds no artifact for `{host}`")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal names the register, that it is not implemented, and the
    /// host — reaching it compiles, and says so out loud.
    #[tokio::test]
    async fn an_embedded_host_refuses_by_name() {
        let cluster = crate::fixture::cluster();
        let lock = crate::fixture::lock(&cluster);

        let err = Embedded
            .build(
                &lock,
                &cluster,
                &"dev-3".parse::<Name>().unwrap(),
                &Options::default(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("embedded register"), "{err}");
        assert!(err.contains("not implemented"), "{err}");
        assert!(err.contains("dev-3"), "{err}");
    }
}
