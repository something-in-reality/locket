//! The units of this host's software that reach the internet through the proxy
//! ([`proxy`](crate::proxy)), as the declaration lists them for the host: each unit's token,
//! derived through `locket:kernel/identity` by the unit's name and written to `egress/<unit>` in
//! the component's state directory, where the unit reads it; the unit a client authenticates as;
//! and whether the host lists a destination for the unit.

use std::collections::BTreeMap;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use locket::identity::{self, Purpose};
use locket::schema::edge::Destination;
use locket::schema::{Name, Result};

use crate::proxy::Credentials;
use crate::refusal::Refusal;
use crate::state::Served;

/// The directory of the component's state in which it writes each unit's token.
pub(crate) const DIRECTORY: &str = "egress";

/// The token of each unit of this host, in hex.
#[derive(Debug, Default)]
pub(crate) struct Tokens(BTreeMap<Name, String>);

impl Tokens {
    /// Returns the tokens of `units`, each derived for this component and the unit's name.
    ///
    /// # Errors
    ///
    /// Returns the error of `locket:kernel/identity`.
    pub(crate) async fn derive(units: impl IntoIterator<Item = &Name>) -> Result<Tokens> {
        let mut tokens = BTreeMap::new();
        for unit in units {
            let token = identity::derive(Purpose::Egress(unit.to_string())).await?;
            tokens.insert(unit.clone(), hex::encode(token));
        }
        Ok(Tokens(tokens))
    }

    /// Writes each token to `egress/<unit>` in the state directory, unless its file holds it
    /// already.
    ///
    /// # Errors
    ///
    /// Returns the error of the first file that cannot be read or written.
    pub(crate) async fn write(&self) -> Result<()> {
        for (unit, token) in &self.0 {
            let path = format!("{DIRECTORY}/{unit}");
            let written = locket::filesystem::read("/state", &path).await?;
            if written.as_deref() == Some(token.as_bytes()) {
                continue;
            }
            let state = locket::filesystem::directory("/state").await?;
            let name = unit.as_str();
            crate::certificates::write(&state, DIRECTORY, name, token.as_bytes()).await?;
        }
        Ok(())
    }

    /// Returns the unit that `credentials` authenticate: the unit their user names, whose token
    /// is their password.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Uncredentialed`] for no credentials, [`Refusal::Unknown`] for a user
    /// that names no unit of this host, and [`Refusal::Forged`] for a password that is not the
    /// unit's token.
    pub(crate) fn authenticate(
        &self,
        credentials: Option<&Credentials>,
    ) -> std::result::Result<Name, Refusal> {
        let credentials = credentials.ok_or(Refusal::Uncredentialed)?;
        let unknown = || Refusal::Unknown(credentials.user.clone());
        let unit: Name = credentials.user.parse().map_err(|_| unknown())?;
        let token = self.0.get(&unit).ok_or_else(unknown)?;
        let password = credentials.password.as_bytes();
        verify_slices_are_equal(token.as_bytes(), password)
            .map_err(|_| Refusal::Forged(unit.clone()))?;
        Ok(unit)
    }
}

/// Returns whether the declaration of `served` lists `destination` for `unit` on this host.
///
/// # Errors
///
/// Returns [`Refusal::Unlisted`] for a destination the declaration does not list for the unit.
pub(crate) fn admit(
    served: &Served,
    unit: &Name,
    destination: &Destination,
) -> std::result::Result<(), Refusal> {
    let host = (served.host.as_ref()).and_then(|host| served.declaration.hosts.get(host));
    let listed = host.and_then(|host| host.egress.get(unit));
    if listed.is_some_and(|listed| listed.contains(destination)) {
        return Ok(());
    }
    Err(Refusal::Unlisted {
        unit: unit.clone(),
        destination: destination.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    /// Returns the tokens of `stalwart`, `0f1e`.
    fn tokens() -> Tokens {
        Tokens(BTreeMap::from([(
            Name::from_static("stalwart"),
            "0f1e".to_owned(),
        )]))
    }

    /// Returns the credentials of `user` and `password`.
    fn presented(user: &str, password: &str) -> Credentials {
        Credentials {
            user: user.to_owned(),
            password: password.to_owned(),
        }
    }

    #[test]
    fn a_client_authenticates_as_the_unit_whose_token_it_presents() {
        let tokens = tokens();
        let stalwart = presented("stalwart", "0f1e");
        assert_eq!(
            tokens.authenticate(Some(&stalwart)).ok(),
            Some(Name::from_static("stalwart"))
        );
    }

    #[test]
    fn a_client_is_refused_without_a_units_name_and_token() {
        let tokens = tokens();
        let authenticate = |user, password| tokens.authenticate(Some(&presented(user, password)));
        assert_matches!(tokens.authenticate(None), Err(Refusal::Uncredentialed));
        assert_matches!(authenticate("rustic", "0f1e"), Err(Refusal::Unknown(_)));
        assert_matches!(authenticate("Stalwart!", "0f1e"), Err(Refusal::Unknown(_)));
        assert_matches!(authenticate("stalwart", "0f1f"), Err(Refusal::Forged(_)));
        assert_matches!(authenticate("stalwart", ""), Err(Refusal::Forged(_)));
    }
}
