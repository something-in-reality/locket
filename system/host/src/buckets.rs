//! How the services of a host reach its buckets: four files below `buckets/<bucket>/`, beside its password. `url` is the
//! bucket's, `token` a token of the component that places the files, `credential.json` has Google's
//! client libraries exchange that for access (workload identity federation), and `environment`
//! names the credential to a service. Only the bucket's controller knows its URL and audience, once
//! it is made: they are outputs of its [`Thing`], in the database, so nothing else waits for these
//! files.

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

/// Twice in a token's lifetime of an hour.
const REFRESH: Duration = Duration::from_secs(30 * 60);

const AGAIN: Duration = Duration::from_secs(60);

const EXCHANGE: &str = "https://sts.googleapis.com/v1/token";

/// The buckets that the newest declaration has for the host, by name, with what is known of each.
#[derive(Debug, Default)]
pub struct Buckets(RefCell<BTreeMap<String, Bucket>>);

#[derive(Debug)]
struct Bucket {
    key: Key,
    /// `None` until what its controller says of it is read.
    access: Option<Access>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Access {
    url: String,
    /// The audience of the token that its vendor exchanges for access to it.
    audience: String,
}

impl Access {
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

    fn keys(&self) -> Vec<(String, Key)> {
        let buckets = self.0.borrow();
        let keys = buckets.iter();
        keys.map(|(name, bucket)| (name.clone(), bucket.key.clone()))
            .collect()
    }

    /// Waits until the controller of a bucket says something new of it, and returns the event's
    /// position.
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

    /// Waits until the thing `key` says something new of the bucket `name`, and keeps it. Writes
    /// the bucket's token first: that of an earlier run may expire before [`refreshing`] comes to
    /// it.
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

    fn knows(&self, name: &str, access: &Access) -> bool {
        let buckets = self.0.borrow();
        let known = buckets.get(name).and_then(|bucket| bucket.access.as_ref());
        known == Some(access)
    }

    fn tokens(&self) -> BTreeMap<String, Content> {
        let buckets = self.0.borrow();
        let files = buckets.iter();
        let files = files.flat_map(|(name, bucket)| files_of(name, bucket.access.as_ref()));
        files
            .filter(|(_, content)| matches!(content, Content::Token(_)))
            .collect()
    }
}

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

/// Writes the token of each bucket again before it expires, for as long as the component runs.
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
    use super::*;

    #[test]
    fn a_service_finds_its_credential_and_that_its_token() {
        let access = Access {
            url: "gs://acme-example-cloud-backup".to_owned(),
            audience: "//iam.example.org/1".to_owned(),
        };
        let files = BTreeMap::from(files_of("backup", Some(&access)));
        let text = |file: &str| match &files[&format!("buckets/backup/{file}")] {
            Content::Bytes(bytes) => String::from_utf8(bytes.clone()).expect("a text"),
            content => panic!("{content:?}"),
        };
        assert_eq!(text("url"), access.url);
        let named = "GOOGLE_APPLICATION_CREDENTIALS=/run/secrets/buckets/backup/credential.json\n";
        assert_eq!(text("environment"), named);
        let credential = serde_json::from_str::<serde_json::Value>(&text("credential.json"));
        let token = &credential.expect("JSON")["credential_source"]["file"];
        assert_eq!(token, "/run/secrets/buckets/backup/token");
    }
}
