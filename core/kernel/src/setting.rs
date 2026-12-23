//! A component's settings, which are its environment, with the locket's name and id, its host, and the
//! path of its state directory if it has one.

use std::collections::BTreeMap;
use std::path::Path;

use schema::declaration::Instance;
use schema::setting::{HOST, LOCKET, LOCKET_ID, STATE};

use crate::inner::Identity;

pub(crate) fn environment(
    identity: &Identity,
    instance: &Instance,
    state: Option<&Path>,
) -> BTreeMap<String, String> {
    let mut settings = instance.settings.clone();
    let mut give = |name: &str, value: String| settings.insert(name.to_owned(), value);
    give(LOCKET, identity.locket_name().to_string());
    give(LOCKET_ID, identity.locket().to_string());
    give(HOST, identity.host().to_string());
    if let Some(state) = state.and_then(Path::to_str) {
        give(STATE, state.to_owned());
    }
    settings
}
