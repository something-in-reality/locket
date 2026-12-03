//! `r2`: the R2 buckets of a Cloudflare account, `accounts/cloudflare/<account-id>.toml`.
//!
//! The file is named by the account's id, 32 hexadecimal digits, as the dashboard copies it
//! (Account ID). Each `[buckets.<name>]` declares the bucket of that name: its
//! `jurisdiction`, `location` and default `storage_class`, in Cloudflare's names
//! and values. A bucket left without a jurisdiction is in `default`, and without a storage class
//! takes `Standard`; one left without a location is placed by Cloudflare. The token needs Workers
//! R2 Storage Write on the account.
//!
//! ```toml
//! # accounts/cloudflare/0123456789abcdef0123456789abcdef.toml
//! [buckets.backups]
//! jurisdiction  = "eu"
//! location      = "weur"
//! storage_class = "Standard"
//! ```
//!
//! A bucket is identified by its name. Its jurisdiction and location are set when it is created,
//! so a change of either replaces the bucket. Its storage class is patched. A held bucket the
//! account does not declare is deleted; Cloudflare deletes an empty bucket alone, and its refusal
//! of another fails the deletion. Objects are never listed, read or written. The account's
//! buckets are listed in the `default` jurisdiction and in each jurisdiction a declared bucket
//! names, each request naming its jurisdiction in `cf-r2-jurisdiction`, a list page by page by
//! its cursor.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use reqwest::{Method, RequestBuilder};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use super::{Answer, Api};
use crate::http::{self, Call, Failure};

/// The header naming the jurisdiction a request reaches.
const JURISDICTION_HEADER: &str = "cf-r2-jurisdiction";

/// The header carrying the storage class a patch sets.
const STORAGE_CLASS_HEADER: &str = "cf-r2-storage-class";

/// The most buckets one page lists.
const PER_PAGE: u32 = 1000;

/// Cloudflare's error code of a deletion of a bucket that holds objects.
const NOT_EMPTY: &str = "10008:";

/// A jurisdiction: where a bucket's objects are stored, as Cloudflare names it.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum Jurisdiction {
    /// No jurisdiction.
    #[default]
    Default,
    /// The European Union.
    Eu,
    /// The United States.
    Us,
    /// FedRAMP.
    Fedramp,
    /// FedRAMP High.
    FedrampHigh,
}

/// A location hint: the region a bucket is created in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Location {
    /// Asia-Pacific.
    Apac,
    /// Eastern Europe.
    Eeur,
    /// Eastern North America.
    Enam,
    /// Western Europe.
    Weur,
    /// Western North America.
    Wnam,
    /// Oceania.
    Oc,
}

/// The storage class of newly uploaded objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum StorageClass {
    /// Standard.
    Standard,
    /// Infrequent Access.
    InfrequentAccess,
}

/// `[buckets.<name>]`: the bucket `name`. A field left out takes [`defaults`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bucket {
    /// The jurisdiction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) jurisdiction: Option<Jurisdiction>,
    /// The location.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) location: Option<Location>,
    /// The storage class of newly uploaded objects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) storage_class: Option<StorageClass>,
}

/// Returns whether `account`, a file's stem in `accounts/cloudflare/`, names the Cloudflare
/// account: 32 lower-case hexadecimal digits, its id.
pub(crate) fn names(account: &str) -> bool {
    account.len() == 32
        && account
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Returns the jurisdictions `buckets` are listed in: `default`, and each a bucket names.
pub(super) fn jurisdictions<'a>(
    buckets: impl IntoIterator<Item = &'a Bucket>,
) -> BTreeSet<Jurisdiction> {
    buckets
        .into_iter()
        .filter_map(|bucket| bucket.jurisdiction)
        .chain([Jurisdiction::Default])
        .collect()
}

/// Returns whether `name` is a bucket name Cloudflare's grammar allows: 3 to 63 lower-case
/// letters, digits and hyphens, starting and ending with a letter or digit.
pub(super) fn valid(name: &str) -> bool {
    name.len() >= 3 && name.parse::<identity::Name>().is_ok()
}

/// A held bucket's id: its jurisdiction and its name, written `<jurisdiction>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Id {
    pub(super) jurisdiction: Jurisdiction,
    pub(super) name: String,
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.jurisdiction, self.name)
    }
}

impl FromStr for Id {
    type Err = Failure;

    fn from_str(id: &str) -> Call<Id> {
        let invalid = || Failure::Refused(format!("invalid bucket id `{id}`"));
        let (jurisdiction, name) = id.split_once('/').ok_or_else(invalid)?;
        Ok(Id {
            jurisdiction: jurisdiction.parse().map_err(|_| invalid())?,
            name: name.to_owned(),
        })
    }
}

/// A page of buckets, as Cloudflare lists them: its buckets and its cursor, beside its success
/// and messages.
#[derive(Debug, Deserialize)]
struct Page {
    result: Buckets,
    result_info: Option<Cursor>,
}

impl http::Answer for Page {
    const IGNORED: &'static [&'static str] = &["success", "errors", "messages"];

    fn ignore(value: &mut Json) {
        http::without(value, Self::IGNORED);
        if let Some(buckets) = value.pointer_mut("/result/buckets") {
            <Vec<R2Bucket>>::ignore(buckets);
        }
        if let Some(cursor) = value.get_mut("result_info") {
            Cursor::ignore(cursor);
        }
    }
}

/// A page's buckets.
#[derive(Debug, Deserialize)]
struct Buckets {
    buckets: Vec<R2Bucket>,
}

/// A page's paging: the cursor of the next page, absent on the last.
#[derive(Debug, Deserialize)]
struct Cursor {
    cursor: Option<String>,
}

impl http::Answer for Cursor {
    const IGNORED: &'static [&'static str] = &["per_page", "total_count"];
}

/// A bucket, as Cloudflare holds it, in the members locket reads.
#[derive(Debug, Deserialize)]
pub(super) struct R2Bucket {
    pub(super) name: String,
    pub(super) jurisdiction: Option<String>,
    pub(super) location: Option<String>,
    pub(super) storage_class: Option<String>,
}

impl http::Answer for R2Bucket {
    const IGNORED: &'static [&'static str] = &["creation_date"];
}

/// One Cloudflare account's client: its token, its id and the jurisdictions it lists.
pub(crate) struct Client {
    http: reqwest::Client,
    token: SecretString,
    account: String,
    jurisdictions: BTreeSet<Jurisdiction>,
    api: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("cloudflare::r2::Client")
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of the account of id `account` listing `jurisdictions`, with `token`,
    /// against the API at `api`.
    pub(super) fn listing(
        account: &str,
        jurisdictions: BTreeSet<Jurisdiction>,
        token: SecretString,
        api: &str,
    ) -> Client {
        Client {
            http: http::client(),
            token,
            account: account.to_owned(),
            jurisdictions,
            api: api.to_owned(),
        }
    }

    /// Returns the jurisdictions the client lists.
    pub(super) fn jurisdictions(&self) -> &BTreeSet<Jurisdiction> {
        &self.jurisdictions
    }

    /// Returns the request of `method` to the account's buckets, then `path`, in `jurisdiction`,
    /// carrying the token.
    fn request(&self, method: Method, path: &str, jurisdiction: Jurisdiction) -> RequestBuilder {
        let url = format!("{}accounts/{}/r2/buckets{path}", self.api, self.account);
        self.http
            .request(method, url)
            .bearer_auth(self.token.expose_secret())
            .header(JURISDICTION_HEADER, jurisdiction.to_string())
    }

    /// Reads the buckets of `jurisdiction`, page by page, until a page is empty or holds no
    /// cursor, with the paths of the members locket does not read.
    pub(super) async fn buckets(
        &self,
        jurisdiction: Jurisdiction,
    ) -> Call<(Vec<R2Bucket>, http::Unseen)> {
        let mut buckets = Vec::new();
        let mut unseen = http::Unseen::new();
        let mut cursor: Option<String> = None;
        loop {
            let query: Vec<(&str, String)> = [("per_page", PER_PAGE.to_string())]
                .into_iter()
                .chain(cursor.take().map(|cursor| ("cursor", cursor)))
                .collect();
            let request = self.request(Method::GET, "", jurisdiction).query(&query);
            let (page, unread): (Page, _) = http::call::<Api, _>(request).await?;
            unseen.extend(unread);
            let empty = page.result.buckets.is_empty();
            buckets.extend(page.result.buckets);
            cursor = page
                .result_info
                .and_then(|info| info.cursor)
                .filter(|cursor| !cursor.is_empty());
            if empty || cursor.is_none() {
                return Ok((buckets, unseen));
            }
        }
    }

    /// Creates the bucket `name` in `jurisdiction`, with the location hint and storage class
    /// given, and returns it as Cloudflare answers it.
    pub(super) async fn make(
        &self,
        name: &str,
        jurisdiction: Jurisdiction,
        location: Option<&str>,
        class: Option<&str>,
    ) -> Call<R2Bucket> {
        let mut body = json!({ "name": name });
        if let Some(location) = location {
            body["locationHint"] = Json::from(location);
        }
        if let Some(class) = class {
            body["storageClass"] = Json::from(class);
        }
        let request = self.request(Method::POST, "", jurisdiction).json(&body);
        let (created, _): (Answer<R2Bucket>, _) = http::call::<Api, _>(request).await?;
        Ok(created.result)
    }

    /// Sets the storage class of the bucket `id` to `class`, and returns it as Cloudflare
    /// answers it.
    pub(super) async fn set_class(&self, id: &Id, class: &str) -> Call<R2Bucket> {
        let request = self
            .request(Method::PATCH, &format!("/{}", id.name), id.jurisdiction)
            .header(STORAGE_CLASS_HEADER, class);
        let (updated, _): (Answer<R2Bucket>, _) = http::call::<Api, _>(request).await?;
        Ok(updated.result)
    }

    /// Deletes the bucket `id`. Cloudflare refuses a bucket that holds objects, and the failure
    /// says so.
    pub(super) async fn remove(&self, id: &Id) -> Call<()> {
        let name = &id.name;
        let request = self.request(Method::DELETE, &format!("/{name}"), id.jurisdiction);
        match http::call::<Api, Answer<Json>>(request).await {
            Ok(_) => Ok(()),
            Err(Failure::Refused(message)) if message.contains(NOT_EMPTY) => Err(Failure::Refused(
                format!("failed to delete bucket `{name}`: not empty ({message})"),
            )),
            Err(failure) => Err(failure),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Id, Jurisdiction, names};

    #[test]
    fn an_account_file_is_named_by_its_id() {
        assert!(names("0123456789abcdef0123456789abcdef"));
        assert!(!names("012.dev"));
        assert!(!names("0123456789ABCDEF0123456789ABCDEF"));
        assert!(!names("0123456789abcdef0123456789abcde"));
    }

    #[test]
    fn an_id_is_its_jurisdiction_and_its_name() {
        let id = Id {
            jurisdiction: Jurisdiction::FedrampHigh,
            name: String::from("backups"),
        };
        assert_eq!(id.to_string(), "fedramp-high/backups");
        assert_eq!("fedramp-high/backups".parse::<Id>(), Ok(id));
        assert!("backups".parse::<Id>().is_err());
    }
}
