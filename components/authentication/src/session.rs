//! The session a person signs in to: whose address it is, the cookie that carries its token, and
//! where the person is sent back to.

use std::time::Duration;

use url::{Host, Url};

/// How long a token is valid.
pub(crate) const LIFETIME: Duration = Duration::from_hours(7 * 24);

/// The longest address (RFC 5321 §4.5.3.1.3).
const LONGEST: usize = 254;

/// Returns the address `entered` names, in lowercase, or `None` where it is no address: one `@`
/// between a local part and a domain, with no space or control character.
pub(crate) fn address(entered: &str) -> Option<String> {
    let address = entered.trim().to_lowercase();
    let (local, domain) = address.split_once('@')?;
    let printable = !address.chars().any(|c| c.is_whitespace() || c.is_control());
    let valid = !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && printable
        && address.len() <= LONGEST;
    valid.then_some(address)
}

/// Returns the URL `to` where a person may be sent back to it: an `https` URL at the default
/// port, with no credentials, at a name of `domain`, which is where the session cookie goes.
pub(crate) fn target(to: &str, domain: &str) -> Option<Url> {
    let url = Url::parse(to).ok()?;
    let Some(Host::Domain(host)) = url.host() else {
        return None;
    };
    let within = host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|sub| sub.ends_with('.'));
    let plain = url.username().is_empty() && url.password().is_none() && url.port().is_none();
    (url.scheme() == "https" && plain && within).then_some(url)
}

/// Returns the `Set-Cookie` value that carries `token` to every name of `domain` for its
/// [`LIFETIME`], over HTTPS only and out of reach of the page's script.
pub(crate) fn cookie(token: &str, domain: &str) -> String {
    format!(
        "{}={token}; Domain={domain}; Path=/; Max-Age={}; Secure; HttpOnly; SameSite=Lax",
        locket::SESSION,
        LIFETIME.as_secs()
    )
}

/// Returns whether a form was sent from the page of `authority`: its `origin` is that page's, or
/// it has none.
pub(crate) fn same_origin(origin: Option<&str>, authority: &str) -> bool {
    origin.is_none_or(|origin| origin.strip_prefix("https://") == Some(authority))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_address() {
        assert_eq!(
            address(" Alice@Example.org ").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(address("alice"), None);
        assert_eq!(address("@example.org"), None);
        assert_eq!(address("alice@"), None);
        assert_eq!(address("a@b@example.org"), None);
        assert_eq!(address("al ice@example.org"), None);
        assert_eq!(address(&format!("{}@example.org", "a".repeat(250))), None);
    }

    #[test]
    fn sends_back_within_the_domain() {
        let target = |to| target(to, "example.org").map(String::from);
        assert_eq!(
            target("https://app.example.org/a?b").as_deref(),
            Some("https://app.example.org/a?b")
        );
        assert_eq!(
            target("https://example.org/").as_deref(),
            Some("https://example.org/")
        );
        assert_eq!(
            target("https://APP.example.org/").as_deref(),
            Some("https://app.example.org/")
        );
    }

    #[test]
    fn sends_nowhere_else() {
        let target = |to| target(to, "example.org");
        assert_eq!(target("https://evil.org/"), None);
        assert_eq!(target("https://badexample.org/"), None);
        assert_eq!(target("https://example.org.evil.org/"), None);
        assert_eq!(target("http://app.example.org/"), None);
        assert_eq!(target("https://app.example.org:8443/"), None);
        assert_eq!(target("https://user@app.example.org/"), None);
        assert_eq!(target("//evil.org/"), None);
        assert_eq!(target("/relative"), None);
        assert_eq!(target("javascript:alert(1)"), None);
        assert_eq!(target("https://127.0.0.1/"), None);
    }

    #[test]
    fn makes_the_cookie() {
        let cookie = cookie("v4.public.abc", "example.org");
        assert!(cookie.starts_with(&format!(
            "{}=v4.public.abc; Domain=example.org;",
            locket::SESSION
        )));
        assert!(cookie.contains("Secure; HttpOnly; SameSite=Lax"));
    }

    #[test]
    fn checks_the_origin() {
        assert!(same_origin(None, "auth.example.org"));
        assert!(same_origin(
            Some("https://auth.example.org"),
            "auth.example.org"
        ));
        assert!(!same_origin(Some("https://evil.org"), "auth.example.org"));
        assert!(!same_origin(Some("null"), "auth.example.org"));
    }
}
