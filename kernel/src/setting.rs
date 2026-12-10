//! A component's settings, as its `wasi:config/store` carries them.
//!
//! A [`Setting::Sealed`] holds, for each host the setting reaches, the value sealed to that host's
//! seed ([`Setting::seal`]), bound to the component's name and the setting's; on a kernel it does
//! not reach, the component lacks the setting. Beside its own, a component reads
//! [`schema::setting::LOCKET`] and [`schema::setting::LOCKET_ID`]; on a host's kernel also
//! [`schema::setting::HOST`], [`schema::setting::RELAY`] where the locket states a relay, and,
//! where it is granted `key`, [`schema::setting::KEY`]: the seed its host derives for it.

use schema::Name;
use schema::declaration::{Component, Declaration, Setting};
use wasmtime_wasi_config::WasiConfigVariables;

use crate::inner::Identity;

/// Why a component's settings are not given.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A sealed setting does not open under this host's seed.
    #[error("setting `{setting}` does not open")]
    Open {
        setting: String,
        #[source]
        source: identity::Error,
    },
}

/// Returns the settings of the component `name`, as `component` states them, on the kernel
/// `identity` is: each value, and on a host each sealed setting that reaches the host, opened.
///
/// # Errors
///
/// Returns why a sealed setting does not open.
pub(crate) fn variables(
    identity: &Identity,
    declaration: &Declaration,
    name: &Name,
    component: &Component,
) -> Result<WasiConfigVariables, Error> {
    let credential = match identity {
        Identity::Host(credential) => Some(credential),
        Identity::Operator { .. } => None,
    };
    let mut variables = WasiConfigVariables::new();
    for (setting, value) in &component.settings {
        let value = match value {
            Setting::Value(value) => value.clone(),
            Setting::Sealed(sealed) => {
                let reached = credential.and_then(|credential| {
                    let sealed = sealed.get(&credential.names().host)?;
                    Some((credential, sealed))
                });
                let Some((credential, sealed)) = reached else {
                    continue;
                };
                Setting::open(credential.seed(), name, setting, sealed).map_err(|source| {
                    Error::Open {
                        setting: setting.clone(),
                        source,
                    }
                })?
            }
        };
        variables.insert(setting.as_str(), value);
    }
    variables.insert(schema::setting::LOCKET, declaration.locket.as_str());
    variables.insert(schema::setting::LOCKET_ID, identity.locket().to_string());
    if let Some(credential) = credential {
        variables.insert(schema::setting::HOST, credential.names().host.as_str());
        if let Some(relay) = credential.relay().and_then(|relay| relay.host_str()) {
            variables.insert(schema::setting::RELAY, relay);
        }
        if component.grants.key {
            let key = credential.seed().component(name).to_hex();
            variables.insert(schema::setting::KEY, key.as_str());
        }
    }
    Ok(variables)
}
