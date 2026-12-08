//! The sign-in link: the URL a person is mailed, which carries a token of their address, and the
//! event that records the link's one use.

use std::time::Duration;

use identity::SecretKey;
use identity::paseto::{self, Claims};
use locket::declaration::Declaration;
use locket::{Event, Hash, Schema};
use serde::{Deserialize, Serialize};

/// How long a link's token is valid.
pub const LIFETIME: Duration = Duration::from_mins(15);

/// The path of a link.
pub const PATH: &str = "/link";

/// The topic of the links used: one event per link, keyed by [`id`].
pub const LINKS: &str = "authentication:links@1";

/// A link's one use: published as the link gives its person their token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Used {
    /// The link, by [`id`] of its token.
    pub link: String,
    /// The address its token names.
    pub address: String,
}

impl Event for Used {
    const TOPIC: &'static str = LINKS;
    type Key = String;

    fn key(&self) -> String {
        self.link.clone()
    }
}

/// Returns the token of a link for `address`, issued at `now` in seconds since the Unix epoch,
/// valid for [`LIFETIME`] and signed by `key`: a link's, which is no person's token.
pub fn token(key: &SecretKey, address: &str, now: u64) -> String {
    let claims = Claims {
        subject: address.to_owned(),
        issued: now,
        expires: now + LIFETIME.as_secs(),
    };
    paseto::sign_link(key, &claims)
}

/// Returns the claims of the link token `token` at `now`, where one of the keys `declaration`
/// states for its issuer signed it, on whichever host it runs.
pub fn opened(token: &str, declaration: &Declaration, now: u64) -> Option<Claims> {
    let mut keys = declaration.issuer.iter().flat_map(|issuer| &issuer.keys);
    keys.find_map(|key| paseto::verify_link(token, key, now).ok())
}

/// Returns the name of the link whose token is `token`: the BLAKE3 hash of the token, in hex.
pub fn id(token: &str) -> String {
    Hash::of(token.as_bytes()).to_string()
}

/// Returns the link at `authority` that carries `token`, and `to`, where the person is sent once
/// signed in, where there is one.
pub fn url(authority: &str, token: &str, to: Option<&str>) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("token", token);
    if let Some(to) = to {
        query.append_pair("to", to);
    }
    format!("https://{authority}{PATH}?{}", query.finish())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use expect_test::expect;
    use locket::declaration::Issuer;

    use super::*;

    const NOW: u64 = 1_767_225_600;

    /// Returns a declaration whose issuer signs with the keys of `seeds`.
    fn declaration(seeds: &[u8]) -> Declaration {
        let key = |seed: &u8| *SecretKey::from_bytes(&[*seed; 32]).public().as_bytes();
        Declaration {
            locket: "test".into(),
            serial: 1,
            hosts: BTreeMap::new(),
            stores: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
            issuer: Some(Issuer {
                component: "authentication".into(),
                keys: seeds.iter().map(key).collect(),
            }),
        }
    }

    #[test]
    fn a_link_signed_on_any_host_of_the_issuer_opens_until_it_expires() {
        let token = token(&SecretKey::from_bytes(&[2; 32]), "alice@example.org", NOW);
        let opened = opened(&token, &declaration(&[1, 2]), NOW).expect("it opens");
        assert_eq!(opened.subject, "alice@example.org");
        assert_eq!(opened.expires, NOW + LIFETIME.as_secs());
        assert!(super::opened(&token, &declaration(&[1]), NOW).is_none());
        let expired = NOW + LIFETIME.as_secs();
        assert!(super::opened(&token, &declaration(&[2]), expired).is_none());
    }

    #[test]
    fn a_person_s_token_is_no_link() {
        let key = SecretKey::from_bytes(&[2; 32]);
        let claims = Claims {
            subject: "alice@example.org".into(),
            issued: NOW,
            expires: NOW + 60,
        };
        let person = paseto::sign(&key, &claims);
        assert!(opened(&person, &declaration(&[2]), NOW).is_none());
    }

    #[test]
    fn a_link_carries_its_token_and_where_the_person_is_sent() {
        assert_eq!(
            url("sign-in.example.org", "v4.public.a-b_c", None),
            "https://sign-in.example.org/link?token=v4.public.a-b_c"
        );
        assert_eq!(
            url(
                "sign-in.example.org",
                "t",
                Some("https://app.example.org/a?b=c")
            ),
            "https://sign-in.example.org/link?token=t&to=https%3A%2F%2Fapp.example.org%2Fa%3Fb%3Dc"
        );
    }

    #[test]
    fn a_use_is_keyed_by_its_link_s_token_and_holds_no_token() {
        let used = Used {
            link: id("v4.public.abc"),
            address: "alice@example.org".into(),
        };
        assert_eq!(used.key(), id("v4.public.abc"));
        assert_ne!(id("v4.public.abc"), id("v4.public.abd"));
        assert!(!used.link.contains("v4.public"));
    }

    #[test]
    fn schemas() {
        let hash: String = locket::schema_hash::<Used>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        expect![[r#"
            Used 86a82d42b0c1b2e8
        "#]]
        .assert_eq(&format!("Used {hash}\n"));
    }
}
