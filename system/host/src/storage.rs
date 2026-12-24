//! How the services of a host reach the locket's storage where that is a bucket, by two files below
//! `storage/`: `token` is one of the component that places the files, and with `credential.json` Google's
//! client libraries exchange it for access (workload identity federation).

use std::convert::Infallible;
use std::pin::pin;
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::{Either, select};
use locket::schema::declaration::Declaration;
use locket::schema::{Name, Report};
use locket::{declarations, retry, sleep};
use serde_json::json;

use crate::files::{Content, DIRECTORY, Files, place};

const TOKEN: &str = "storage/token";

const CREDENTIAL: &str = "storage/credential.json";

/// Twice in a token's lifetime of an hour.
const REFRESH: Duration = Duration::from_secs(30 * 60);

const AGAIN: Duration = Duration::from_secs(60);

const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// Returns the files by which `host` reaches the storage of `declaration`.
pub(crate) fn wanted(declaration: &Declaration, host: &Name) -> Files {
    let Some(audience) = declaration.audience(host) else {
        return Files::new();
    };
    let credential = json!({
        "type": "external_account",
        "audience": audience,
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "token_url": EXCHANGE,
        "credential_source": {
            "file": format!("{DIRECTORY}/{TOKEN}"),
            "format": { "type": "text" },
        },
    });
    let credential = Content::Bytes(credential.to_string().into_bytes());
    Files::from([
        (TOKEN.to_owned(), Ok(Content::Token(audience))),
        (CREDENTIAL.to_owned(), Ok(credential)),
    ])
}

/// Writes the token of `host` at each declaration, and again before it expires, for as long as the
/// component runs.
pub async fn refreshing(host: &Name) -> Infallible {
    let mut declared = declarations();
    let mut audience = None;
    loop {
        if let Some(audience) = &audience {
            let token = Content::Token(String::clone(audience));
            let written = retry("writing the token of the storage", || place(TOKEN, &token));
            if let Err(error) = written.await {
                eprintln!(
                    "failed to write the token of the storage: {}",
                    Report::new(&error)
                );
            }
        }
        match select(pin!(declared.next()), pin!(sleep(REFRESH))).await {
            Either::Left((Some(Ok(declared)), _)) => audience = declared.declaration.audience(host),
            Either::Left(_) => sleep(AGAIN).await,
            Either::Right(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::Storage;
    use locket::schema::test::CLOUD;

    use super::*;

    #[test]
    fn a_service_finds_its_hosts_credential_and_that_its_token() {
        let mut declaration = Declaration::default();
        assert_eq!(wanted(&declaration, &CLOUD), Files::new());
        declaration.storage = Storage {
            address: "gs://example".to_owned(),
            audience: Some("//iam.example.org/host-".to_owned()),
        };
        let files = wanted(&declaration, &CLOUD);
        let audience = "//iam.example.org/host-cloud";
        assert_eq!(files[TOKEN], Ok(Content::Token(audience.to_owned())));
        let Ok(Content::Bytes(credential)) = &files[CREDENTIAL] else {
            panic!("{files:?}");
        };
        let credential: serde_json::Value = serde_json::from_slice(credential).expect("JSON");
        assert_eq!(credential["audience"], audience);
        let token = &credential["credential_source"]["file"];
        assert_eq!(token, "/run/secrets/storage/token");
    }
}
