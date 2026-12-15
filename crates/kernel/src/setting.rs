//! A component's settings, as provided through its `wasi:config/store`.
//!
//! A [`Setting::Sealed`] contains, for each host the setting is sealed to, the value sealed to
//! that host's seed ([`Setting::seal`]) and bound to the names of the component and the setting.
//! On a kernel the setting is not sealed to, the component does not have the setting. In addition
//! to its own settings, a component can read [`schema::setting::LOCKET`] and
//! [`schema::setting::LOCKET_ID`]. On a host's kernel it can also read [`schema::setting::HOST`],
//! [`schema::setting::RELAY`] if the locket configures a relay, and [`schema::setting::STATE`] if
//! it has the grant `state`.

use std::path::Path;

use schema::Name;
use schema::declaration::{Component, Setting};
use wasmtime_wasi_config::WasiConfigVariables;

use crate::inner::Identity;

/// An error that prevents a component's settings from being provided.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A sealed setting cannot be opened with this host's seed.
    #[error("failed to decrypt setting `{setting}`")]
    Open {
        setting: String,
        #[source]
        source: identity::Error,
    },
}

/// Returns the settings of the component `name`, as declared by `component`, on the kernel
/// identified by `identity`: each plain value, and on a host each sealed setting for that host,
/// opened, with the locket's name and id and, on a host, the host's name, its relay, and `state`,
/// the path of the component's directory where it has one.
///
/// # Errors
///
/// Returns [`Error::Open`] if a sealed setting cannot be opened.
pub(crate) fn variables(
    identity: &Identity,
    name: &Name,
    component: &Component,
    state: Option<&Path>,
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
    variables.insert(schema::setting::LOCKET, identity.locket_name().as_str());
    variables.insert(schema::setting::LOCKET_ID, identity.locket().to_string());
    if let Some(credential) = credential {
        variables.insert(schema::setting::HOST, credential.names().host.as_str());
        if let Some(relay) = credential.relay().and_then(|relay| relay.host_str()) {
            variables.insert(schema::setting::RELAY, relay);
        }
        if let Some(state) = state.and_then(Path::to_str) {
            variables.insert(schema::setting::STATE, state);
        }
    }
    Ok(variables)
}
