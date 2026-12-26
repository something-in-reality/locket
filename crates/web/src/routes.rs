//! The choice of what answers a web request.

use std::collections::BTreeSet;

use http::Uri;
use locket_core::{Declared, Route, is_private};

// r[proxy.match]
/// Returns the route with the longest address that `url` begins with, in whole segments.
pub(crate) fn route<'a>(url: &Uri, of: &'a Declared, with_private: bool) -> Option<&'a Route> {
    let host = url.host()?;
    // r[proxy.private]
    if is_private(host) && !with_private {
        return None;
    }
    let url = format!("{}{}", host.to_ascii_lowercase(), url.path());
    let matching = of.routes.iter().filter(|(address, _)| {
        let rest = url.strip_prefix(address.trim_end_matches('/'));
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    matching.max_by_key(|(address, _)| address.len()).map(|(_, route)| route)
}

/// Returns the domain names of the public addresses.
pub(crate) fn names(of: &Declared) -> BTreeSet<String> {
    let names = of.routes.keys().filter_map(|address| address.split('/').next());
    names.filter(|name| !is_private(name)).map(str::to_ascii_lowercase).collect()
}
