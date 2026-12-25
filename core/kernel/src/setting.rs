//! A component's settings, which are its environment, with the locket's name and id, its own name, its
//! host, its version, and the path of its state directory if it has one.

use std::collections::BTreeMap;
use std::path::Path;

use schema::Name;
use schema::setting::{COMPONENT, HOST, LOCKET, LOCKET_ID, STATE, VERSION};

use crate::component::Installed;
use crate::inner::Identity;

pub(crate) fn environment(
    identity: &Identity,
    name: &Name,
    installed: &Installed,
    state: Option<&Path>,
) -> BTreeMap<String, String> {
    let mut settings = installed.component.settings.clone();
    let mut give = |name: &str, value: String| settings.insert(name.to_owned(), value);
    give(LOCKET, identity.locket_name().to_string());
    give(LOCKET_ID, identity.locket().to_string());
    give(COMPONENT, name.to_string());
    give(HOST, identity.host().to_string());
    give(VERSION, installed.version.to_string());
    if let Some(state) = state.and_then(Path::to_str) {
        give(STATE, state.to_owned());
    }
    settings
}
