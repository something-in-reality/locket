//! The mark of an object a locket makes in an account, by which each read tells the locket's
//! objects from others and never by a name: the text `locket <id>`, the locket's id in iroh's
//! z-base-32 form, as a Compute object's description and as the comment of a Cloudflare record
//! the locket's own modules state; `locket <id> <host>` as the comment of a Cloudflare record,
//! naming the host that states or derives it; and the label [`LABEL`] holding the id, on a Cloud
//! Storage bucket, which has no description.

/// The text a mark starts with, before the locket's id.
const PREFIX: &str = "locket ";

/// The label holding the id of the locket a bucket is of.
pub(crate) const LABEL: &str = "locket-cluster";

/// Returns the mark of an object of the locket `id`: `locket <id>`.
pub(crate) fn locket(id: &str) -> String {
    format!("{PREFIX}{id}")
}

/// Returns the mark of an object `host` of the locket `id` derives: `locket <id> <host>`.
pub(crate) fn host(id: &str, host: &str) -> String {
    format!("{PREFIX}{id} {host}")
}

/// Returns what follows `locket ` in `text`, the id of the locket it marks an object of, when it
/// is a mark.
pub(crate) fn id(text: &str) -> Option<&str> {
    text.strip_prefix(PREFIX)
}

/// Returns the locket id `text` marks an object of, and the host it names, none where it names
/// no host, when it is a mark.
#[must_use]
pub(crate) fn marked(text: &str) -> Option<(&str, Option<&str>)> {
    let marked = id(text)?;
    match marked.split_once(' ') {
        Some((id, host)) => Some((id, Some(host))),
        None if !marked.is_empty() => Some((marked, None)),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A mark is `locket ` and the id, then a host's name where a host states or derives the
    // object; text of another start is no mark.
    #[test]
    fn a_mark_names_the_locket_and_the_host() {
        assert_eq!(locket("own"), "locket own");
        assert_eq!(host("own", "mail"), "locket own mail");
        assert_eq!(id("locket own"), Some("own"));
        assert_eq!(marked("locket own mail"), Some(("own", Some("mail"))));
        assert_eq!(marked("locket own"), Some(("own", None)));
        assert_eq!(marked("locket "), None);
        assert_eq!(id("a comment"), None);
    }
}
