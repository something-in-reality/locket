//! A component's settings, which are its environment, with the locket's name and id, its own name, its
//! host and its version.

use std::collections::BTreeMap;

use schema::Name;
use schema::setting::{COMPONENT, HOST, LOCKET, LOCKET_ID, VERSION};

use crate::component::Installed;
use crate::inner::Identity;

pub(crate) fn environment(
    identity: &Identity,
    name: &Name,
    installed: &Installed,
) -> BTreeMap<String, String> {
    let mut settings = installed.component.settings.clone();
    let mut give = |name: &str, value: String| settings.insert(name.to_owned(), value);
    give(LOCKET, identity.locket_name().to_string());
    give(LOCKET_ID, identity.locket().to_string());
    give(COMPONENT, name.to_string());
    give(HOST, identity.host().to_string());
    give(VERSION, installed.version.to_string());
    settings
}
