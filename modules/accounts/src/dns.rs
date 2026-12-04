//! DNS names as the zones hold them: the zone of a name, and a name below another.

use provider::DomainName;

/// Returns the zone of `zones` that holds `name`: the longest that is `name` or above it.
pub(crate) fn zone<'a>(
    zones: impl IntoIterator<Item = &'a str>,
    name: &DomainName,
) -> Option<&'a str> {
    zones
        .into_iter()
        .filter(|zone| within(name, zone))
        .max_by_key(|zone| zone.len())
}

/// Returns whether `name` is `zone` or below it.
pub(crate) fn within(name: &DomainName, zone: &str) -> bool {
    let name = name.as_str();
    name == zone
        || name
            .strip_suffix(zone)
            .is_some_and(|label| label.ends_with('.'))
}

/// Returns `relative` below `base`, as `_dmarc` below `example.com`; `base` for `None`.
///
/// # Errors
///
/// [`provider::Error::DomainName`] when the joined name is longer than a DNS name holds.
pub(crate) fn join(base: &DomainName, relative: Option<&str>) -> provider::Result<DomainName> {
    match relative {
        Some(relative) => format!("{relative}.{base}").parse(),
        None => Ok(base.clone()),
    }
}
