//! A component's settings, which it reads through `wasi:config/store`, with the locket's name and
//! id, its host, the relay if there is one, and the path of its state directory if it has one.

use std::path::Path;

use schema::declaration::Instance;
use wasmtime_wasi_config::WasiConfigVariables;

use crate::inner::Identity;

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
    variables.insert(schema::setting::HOST, identity.host().as_str());
    if let Some(relay) = identity.relay().and_then(|relay| relay.host_str()) {
        variables.insert(schema::setting::RELAY, relay);
    }
    if let Some(state) = state.and_then(Path::to_str) {
        variables.insert(schema::setting::STATE, state);
    }
    variables
}
