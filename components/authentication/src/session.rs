//! A person's session: whose address it is, the token that proves it, the cookie that carries the
//! token, and where the person is sent once signed in.

use std::time::Duration;

use identity::SecretKey;
use identity::paseto::{self, Claims};
use url::{Host, Url};

/// How long a person's token is valid.
pub const LIFETIME: Duration = Duration::from_hours(7 * 24);

/// The longest address (RFC 5321 §4.5.3.1.3).
const LONGEST: usize = 254;

/// Returns the address `entered` names, in lowercase, or `None` where it is no address: one `@`
/// between a local part and a domain, with no space or control character.
pub fn address(entered: &str) -> Option<String> {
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

/// Returns the token of `address`, issued at `now` in seconds since the Unix epoch, valid for
/// `lifetime` and signed by `key`.
pub fn token(key: &SecretKey, address: &str, now: u64, lifetime: Duration) -> String {
    let claims = Claims {
        subject: address.to_owned(),
        issued: now,
        expires: now + lifetime.as_secs(),
    };
    paseto::sign(key, &claims)
}

/// Returns the URL `to` where a person may be sent to it once signed in: an `https` URL at the
/// default port, with no credentials, at a name of `domain`, where the session cookie goes.
pub fn target(to: &str, domain: &str) -> Option<Url> {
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
/// [`LIFETIME`], over HTTPS only and out of reach of a page's script.
pub fn cookie(token: &str, domain: &str) -> String {
    format!(
        "{}={token}; Domain={domain}; Path=/; Max-Age={}; Secure; HttpOnly; SameSite=Lax",
        locket::SESSION,
        LIFETIME.as_secs()
    )
}

/// Returns whether a form was sent from the page of `authority`: its `origin` is that page's, or
/// it has none.
pub fn same_origin(origin: Option<&str>, authority: &str) -> bool {
    origin.is_none_or(|origin| origin.strip_prefix("https://") == Some(authority))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_one_at_between_a_local_part_and_a_domain_in_lowercase() {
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
    fn a_token_names_its_address_for_its_lifetime() {
        let key = SecretKey::from_bytes(&[7; 32]);
        let now = 1_767_225_600;
        let token = token(&key, "alice@example.org", now, LIFETIME);
        let claims = paseto::verify(&token, key.public().as_bytes(), now).expect("it verifies");
        assert_eq!(claims.subject, "alice@example.org");
        assert_eq!(claims.expires, now + LIFETIME.as_secs());
    }

    #[test]
    fn a_person_is_sent_on_within_the_domain() {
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
    fn a_person_is_sent_nowhere_else() {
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
    fn the_cookie_carries_the_token_to_every_name_of_the_domain_over_https_alone() {
        let cookie = cookie("v4.public.abc", "example.org");
        assert!(cookie.starts_with(&format!(
            "{}=v4.public.abc; Domain=example.org;",
            locket::SESSION
        )));
        assert!(cookie.contains("Secure; HttpOnly; SameSite=Lax"));
    }

    #[test]
    fn a_form_is_taken_from_its_own_page_alone() {
        assert!(same_origin(None, "sign-in.example.org"));
        assert!(same_origin(
            Some("https://sign-in.example.org"),
            "sign-in.example.org"
        ));
        assert!(!same_origin(
            Some("https://evil.org"),
            "sign-in.example.org"
        ));
        assert!(!same_origin(Some("null"), "sign-in.example.org"));
    }
}
