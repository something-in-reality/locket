//! How the services of a host reach its buckets, as four files below `buckets/<bucket>/`:
//!
//! - `url`, the bucket's URL.
//! - `token`, a token of the component that places the files, which [`refreshing`] writes again every
//!   `REFRESH`.
//! - `credential.json`, with which Google's client libraries exchange the token for access to the
//!   bucket (workload identity federation), so no key of the vendor's is stored.
//! - `environment`, the line that names the credential to a service.
//!
//! The declaration says which buckets a host has. Where a bucket is, and for which audience its
//! vendor takes a token, only its controller knows, once the bucket is made: they are the outputs
//! `url` and `audience` of the bucket's [`Thing`]. A host reads them from the database, which may
//! be away, so nothing else waits for them: a file that lacks them is made once they are read, and
//! what an earlier run of the component placed stays until then.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::pending;
use std::time::Duration;

use futures::future::select_all;
use locket::schema::database::Position;
use locket::schema::declaration::{self, Declaration};
use locket::schema::thing::{At, Key, Thing};
use locket::schema::{Name, Report};
use locket::{Topic, retry, sleep};
use serde_json::json;

use crate::files::{Content, DIRECTORY, Files, place};
use crate::{Error, Result};

/// How often each token is written again: twice during a token's one-hour lifetime.
const REFRESH: Duration = Duration::from_secs(30 * 60);

/// The wait before the database is read again after it refused.
const AGAIN: Duration = Duration::from_secs(60);

/// Google's Security Token Service, which exchanges a token for access.
const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// The buckets that the newest declaration has for the host, by name, with what is known of each.
#[derive(Debug, Default)]
pub struct Buckets(RefCell<BTreeMap<String, Bucket>>);

/// What is known of a bucket.
#[derive(Debug)]
struct Bucket {
    /// The key of its thing.
    key: Key,
    /// What its controller last said of it, or `None` until that is read.
    access: Option<Access>,
}

/// How a bucket is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Access {
    /// Its URL, such as `gs://<name>`.
    url: String,
    /// The audience of the token that its vendor exchanges for access to it.
    audience: String,
}

impl Access {
    /// Returns what the outputs of `thing` say, or `None` where the bucket cannot be written yet.
    fn of(thing: &Thing) -> Option<Access> {
        let output = |name| thing.outputs.get(name).cloned();
        Some(Access {
            url: output("url")?,
            audience: output("audience")?,
        })
    }
}

impl Buckets {
    /// Returns the files of each bucket that `declaration` has for `host`, and forgets every other
    /// bucket.
    pub(crate) fn wanted(&self, declaration: &Declaration, host: &Name) -> Files {
        let declared = declaration.hosts.get(host).map(|host| &host.buckets);
        let mut buckets = self.0.borrow_mut();
        let mut before = std::mem::take(&mut *buckets);
        for (name, bucket) in declared.into_iter().flatten() {
            let Some(key) = key(declaration, bucket) else {
                continue;
            };
            let known = before.remove(name).filter(|known| known.key == key);
            let access = known.and_then(|known| known.access);
            buckets.insert(name.clone(), Bucket { key, access });
        }
        let files = buckets.iter();
        let files = files.flat_map(|(name, bucket)| files_of(name, bucket.access.as_ref()));
        files.map(|(path, content)| (path, Ok(content))).collect()
    }

    /// Returns the name of each bucket, and the key of its thing.
    fn keys(&self) -> Vec<(String, Key)> {
        let buckets = self.0.borrow();
        let keys = buckets.iter();
        keys.map(|(name, bucket)| (name.clone(), bucket.key.clone()))
            .collect()
    }

    /// Waits until the controller of a bucket says something else of it than is known, and returns
    /// the position of the event. The next `wanted` has it.
    pub async fn changed(&self) -> Position {
        loop {
            let keys = self.keys();
            if keys.is_empty() {
                return pending().await;
            }
            let newer = keys
                .iter()
                .map(|(name, key)| Box::pin(self.newer(name, key)));
            match select_all(newer).await.0 {
                Ok(position) => return position,
                Err(error) => eprintln!("failed to follow the buckets: {}", Report::new(&error)),
            }
            sleep(AGAIN).await;
        }
    }

    /// Waits until the thing `key` says something else of the bucket `name` than is known, and keeps
    /// it. Writes the bucket's token first: one that an earlier run of the component wrote may expire
    /// before [`refreshing`] comes to it.
    async fn newer(&self, name: &str, key: &Key) -> Result<Position> {
        let mut things = Topic::<Thing>::new().follow_key(key).await?;
        loop {
            if let Some(event) = things.table().get(&key.to_string())
                && let Some(access) = event.value.as_ref().and_then(Access::of)
                && !self.knows(name, &access)
            {
                let token = Content::Token(access.audience.clone());
                place(&format!("buckets/{name}/token"), &token).await?;
                if let Some(bucket) = self.0.borrow_mut().get_mut(name) {
                    bucket.access = Some(access);
                }
                return Ok(event.position);
            }
            things.changed().await?;
        }
    }

    /// Returns whether `access` is what is known of the bucket `name`.
    fn knows(&self, name: &str, access: &Access) -> bool {
        let buckets = self.0.borrow();
        let known = buckets.get(name).and_then(|bucket| bucket.access.as_ref());
        known == Some(access)
    }

    /// Returns the token of each bucket that is known to take one, by the path of its file.
    fn tokens(&self) -> BTreeMap<String, Content> {
        let buckets = self.0.borrow();
        let files = buckets.iter();
        let files = files.flat_map(|(name, bucket)| files_of(name, bucket.access.as_ref()));
        files
            .filter(|(_, content)| matches!(content, Content::Token(_)))
            .collect()
    }
}

/// Returns the key of the thing that is `bucket`, or `None` if its controller runs on no host.
fn key(declaration: &Declaration, bucket: &declaration::Bucket) -> Option<Key> {
    let controller = declaration.components.get(&bucket.provider)?;
    Some(Key {
        host: controller.hosts.first()?.clone(),
        controller: bucket.provider.clone(),
        thing: Some(At {
            place: bucket.place.clone(),
            name: format!("bucket {}", bucket.name),
        }),
    })
}

/// Returns the files of the bucket `name`, by path, which `access` says how to reach.
fn files_of(name: &str, access: Option<&Access>) -> [(String, Content); 4] {
    let paths = ["url", "token", "credential.json", "environment"];
    let paths = paths.map(|file| format!("buckets/{name}/{file}"));
    let Some(Access { url, audience }) = access else {
        let why = format!("the controller of the bucket `{name}` has not said how to reach it");
        return paths.map(|path| (path, Content::Awaited(why.clone())));
    };
    let [address, token, credential, environment] = paths;
    let exchanged = json!({
        "type": "external_account",
        "audience": audience,
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "token_url": EXCHANGE,
        "credential_source": {
            "file": format!("{DIRECTORY}/{token}"),
            "format": { "type": "text" },
        },
    });
    let named = format!("GOOGLE_APPLICATION_CREDENTIALS={DIRECTORY}/{credential}\n");
    let text = |text: String| Content::Bytes(text.into_bytes());
    [
        (address, text(url.clone())),
        (token, Content::Token(audience.clone())),
        (credential, text(exchanged.to_string())),
        (environment, text(named)),
    ]
}

/// Writes the token of each of `buckets` again every `REFRESH`, for as long as the component runs.
/// A write that fails transiently is retried with backoff.
pub async fn refreshing(buckets: &Buckets) -> Infallible {
    loop {
        sleep(REFRESH).await;
        let written = retry("writing the tokens", || async {
            for (path, token) in buckets.tokens() {
                place(&path, &token).await?;
            }
            Ok::<_, Error>(())
        });
        if let Err(error) = written.await {
            eprintln!("failed to write the tokens: {}", Report::new(&error));
        }
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::{Bucket, Writer};
    use locket::schema::test::{CLOUD, SITE, declaration};

    use super::*;

    #[test]
    fn a_bucket_awaits_what_its_event_says_and_has_four_files_from_it() {
        let mut declaration = declaration();
        let bucket = Bucket {
            provider: SITE,
            place: "acme".to_owned(),
            name: "acme-example-cloud-backup".to_owned(),
            writer: Writer {
                issuer: "https://relay.example.org".to_owned(),
                subject: "component:nixos@cloud".to_owned(),
            },
        };
        let host = declaration.hosts.get_mut(&CLOUD).expect("cloud");
        host.buckets.insert("backup".to_owned(), bucket);
        let buckets = Buckets::default();
        let awaited = buckets.wanted(&declaration, &CLOUD);
        assert_eq!(awaited.len(), 4);
        let awaits = |content: &_| matches!(content, Ok(Content::Awaited(_)));
        assert!(awaited.values().all(awaits));

        let access = Access {
            url: "gs://acme-example-cloud-backup".to_owned(),
            audience: "//iam.example.org/1".to_owned(),
        };
        let mut known = buckets.0.borrow_mut();
        known.get_mut("backup").expect("the bucket").access = Some(access);
        drop(known);
        let files = buckets.wanted(&declaration, &CLOUD);
        let text = |file: &str| match &files[&format!("buckets/backup/{file}")] {
            Ok(Content::Bytes(bytes)) => String::from_utf8(bytes.clone()).expect("a text"),
            content => panic!("{content:?}"),
        };
        assert_eq!(text("url"), "gs://acme-example-cloud-backup");
        let named = "GOOGLE_APPLICATION_CREDENTIALS=/run/secrets/buckets/backup/credential.json\n";
        assert_eq!(text("environment"), named);
        let credential = text("credential.json");
        let credential: serde_json::Value = serde_json::from_str(&credential).expect("JSON");
        let token = "/run/secrets/buckets/backup/token";
        assert_eq!(credential["credential_source"]["file"], token);
        assert_eq!(credential["audience"], "//iam.example.org/1");
        let token = Content::Token("//iam.example.org/1".to_owned());
        let tokens = BTreeMap::from([("buckets/backup/token".to_owned(), token)]);
        assert_eq!(buckets.tokens(), tokens);
    }
}
