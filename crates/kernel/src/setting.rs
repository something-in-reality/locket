//! A component's settings, as provided through its `wasi:config/store`.
//!
//! A setting is a plain value. In addition to its own settings, a component can read
//! [`schema::setting::LOCKET`] and [`schema::setting::LOCKET_ID`]. On a host's kernel it can also
//! read [`schema::setting::HOST`], [`schema::setting::RELAY`] if the locket configures a relay, and
//! [`schema::setting::STATE`] if it is connected for the directory `/state`. What is sealed to a
//! component it opens through `locket:key` ([`Signer::open`](crate::signer::Signer::open)).

use std::path::Path;

use schema::declaration::Instance;
use wasmtime_wasi_config::WasiConfigVariables;

use crate::inner::Identity;

/// Returns the settings of an instance created from `instance` on the kernel identified by
/// `identity`: each of its values, with the locket's name and id and, on a host, the host's name,
/// its relay, and `state`, the path of the component's directory where it has one.
pub(crate) fn variables(
    identity: &Identity,
    instance: &Instance,
    state: Option<&Path>,
) -> WasiConfigVariables {
    let mut variables = WasiConfigVariables::new();
    for (setting, value) in &instance.settings {
        variables.insert(setting.as_str(), value.as_str());
    }
    variables.insert(schema::setting::LOCKET, identity.locket_name().as_str());
    variables.insert(schema::setting::LOCKET_ID, identity.locket().to_string());
    if let Identity::Host(credential) = identity {
        variables.insert(schema::setting::HOST, credential.names().host.as_str());
        if let Some(relay) = credential.relay().and_then(|relay| relay.host_str()) {
            variables.insert(schema::setting::RELAY, relay);
        }
        if let Some(state) = state.and_then(Path::to_str) {
            variables.insert(schema::setting::STATE, state);
        }
    }
    variables
}
