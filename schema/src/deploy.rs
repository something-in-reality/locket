//! The values of `locket:deploy/deploy`, generated from its WIT, and the request of each of its
//! functions.
//!
//! `evaluate` returns what nix states of the configurations of the locket's flake and of its apps'
//! flakes: each [`Host`]'s system, as a [`Derivation`], the names its modules state, the ports its
//! machine's firewall admits and the sealed files it reads; and each [`App`]'s flake locked to
//! the revision evaluated, its derivation, its world and its `component.toml`. `build` copies each
//! derivation's closure to the cache and publishes it.

pub use crate::provider::bindings::locket::deploy::types::{
    App, Derivation, Evaluated, Forward, Host, Network, Secrets, Source,
};

use crate::native::Request;
use crate::{Error, nix};

/// The interface, as a world names it.
pub const INTERFACE: &str = "locket:deploy/deploy@1.0.0";

/// `evaluate`: what nix states of the configurations `hosts` and of `apps`.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
)]
pub struct Evaluate {
    /// The configurations of the locket's flake, each by its name.
    pub hosts: Vec<String>,
    /// The apps, each by its name.
    pub apps: Vec<(String, Source)>,
}

impl Request for Evaluate {
    const INTERFACE: &'static str = INTERFACE;
    const FUNCTION: &'static str = "evaluate";
    type Response = Evaluated;
}

/// `build`: publishes each derivation once its closure is in the cache.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
)]
pub struct Build {
    /// The derivations.
    pub derivations: Vec<Derivation>,
}

impl Request for Build {
    const INTERFACE: &'static str = INTERFACE;
    const FUNCTION: &'static str = "build";
    type Response = ();
}

impl From<nix::Derivation> for Derivation {
    /// Returns the derivation as the interface carries it.
    fn from(derivation: nix::Derivation) -> Derivation {
        Derivation {
            path: derivation.path.0,
            platform: derivation.platform.into(),
        }
    }
}

impl TryFrom<Derivation> for nix::Derivation {
    type Error = Error;

    /// Returns the derivation as `locket:derivation` holds it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where its path is no store path.
    fn try_from(derivation: Derivation) -> Result<nix::Derivation, Error> {
        Ok(nix::Derivation {
            path: derivation.path.parse()?,
            platform: derivation.platform.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::machine::Platform;

    // An app crosses as the postcard of its WIT record: its locked address, its derivation's path
    // and platform, its world's imports and exports, then its `component.toml`'s case and text.
    #[test]
    fn an_app_is_laid_out_as_its_wit_record() {
        let app = App {
            locked: "github:o/site/0c7ydlc".into(),
            derivation: Derivation {
                path: "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv".into(),
                platform: Platform::X8664Linux,
            },
            imports: vec!["a:b/c@1.0.0".into()],
            exports: Vec::new(),
            requirements: Some("memory = \"1 MiB\"".into()),
        };
        let mut expected = crate::encode(&app.locked);
        expected.extend(crate::encode(&app.derivation.path));
        expected.push(1);
        expected.extend(crate::encode(&app.imports));
        expected.extend(crate::encode(&app.exports));
        expected.push(1);
        expected.extend(crate::encode("memory = \"1 MiB\""));
        assert_eq!(crate::encode(&app), expected);
    }
}
