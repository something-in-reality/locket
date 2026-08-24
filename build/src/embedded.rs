//! The embedded category: reserved by the lock's grammar, composed by
//! nothing. It implements [`Build`] so the category set is complete at the
//! type level, and reaching it refuses by name.

use belmont_nix::Options;
use identity::Name;
use lock::{Cluster, Lock};
use protocol::StorePath;

use crate::Build;
use crate::error::{Error, Result};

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
    ) -> Result<StorePath> {
        Err(Error::declared(format!(
            "the embedded category is not implemented for host `{host}`"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn embedded_host_refuses_by_name() {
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
        assert!(err.contains("embedded category"), "{err}");
        assert!(err.contains("not implemented"), "{err}");
        assert!(err.contains("dev-3"), "{err}");
    }
}
