//! `r2`: the R2 buckets of a Cloudflare account, `services/cloudflare/<account-id>/`.
//!
//! The directory is named by the account's id, 32 hexadecimal digits, as the dashboard copies it
//! (Account ID). Its `default.toml` is empty, and each other `<name>.toml` declares the bucket of
//! that name: its `jurisdiction`, `location` and default `storage_class`, in Cloudflare's names
//! and values. A bucket left without a jurisdiction is in `default`, and without a storage class
//! takes `Standard`; one left without a location is placed by Cloudflare. The token needs Workers
//! R2 Storage Write on the account.
//!
//! ```toml
//! # services/cloudflare/0123456789abcdef0123456789abcdef/backups.toml
//! jurisdiction  = "eu"
//! location      = "weur"
//! storage_class = "Standard"
//! ```
//!
//! A bucket is identified by its name. Its jurisdiction and location are set when it is created:
//! an update that sets either is refused, and the bucket stays as held. Its storage class is
//! patched. A held bucket the account does not declare is deleted only once agreed to by name;
//! Cloudflare deletes an empty bucket alone, and its refusal of another fails the deletion.
//! Objects are never listed, read or written. The account's buckets are listed in the `default`
//! jurisdiction and in each jurisdiction a declared bucket names, each request naming its
//! jurisdiction in `cf-r2-jurisdiction`, a list page by page by its cursor.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use reqwest::header::AUTHORIZATION;
use reqwest::{Method, RequestBuilder};
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use super::{Answer, bearer, message};
use crate::http::{self, Call, Failure, Unseen};
use crate::kind::{self, Effects, Info, Step};
use crate::plan::{Fields, Listed, Listing, fields};
use crate::provider::Provider;
use crate::resource::Kind as ResourceKind;

/// The field a bucket holds its jurisdiction in.
const JURISDICTION: &str = "jurisdiction";

/// The field a bucket holds its location in.
const LOCATION: &str = "location";

/// The field a bucket holds the storage class of newly uploaded objects in.
const STORAGE_CLASS: &str = "storage_class";

/// The fields a bucket takes only when it is created.
const FIXED: [&str; 2] = [JURISDICTION, LOCATION];

/// The header naming the jurisdiction a request reaches.
const JURISDICTION_HEADER: &str = "cf-r2-jurisdiction";

/// The header carrying the storage class a patch sets.
const STORAGE_CLASS_HEADER: &str = "cf-r2-storage-class";

/// The most buckets one page lists.
const PER_PAGE: u32 = 1000;

/// Cloudflare's error code of a deletion of a bucket that holds objects.
const NOT_EMPTY: &str = "10008:";

/// An R2 resource of the Cloudflare account.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
pub enum Kind {
    /// A bucket, by its name.
    #[strum(serialize = "r2_bucket")]
    Bucket {
        /// The bucket's name.
        name: String,
    },
}

impl kind::Kind for Kind {
    /// Returns what the plan and the pass know of a bucket: created and deleted on request, its
    /// removal deleting every object in it.
    fn info(&self) -> &'static Info {
        const BUCKET: Info = Info {
            effects: Effects {
                remove: "deletes the bucket and every object in it",
                ..Effects::PLAIN
            },
            ..Info::new(Step::R2Bucket)
        };
        match self {
            Kind::Bucket { .. } => &BUCKET,
        }
    }

    /// Returns what a bucket declares where its file leaves it out, as Cloudflare creates one:
    /// the `default` jurisdiction and the `Standard` storage class.
    fn defaults(&self) -> Fields<Json> {
        fields(&Bucket {
            jurisdiction: Some(Jurisdiction::Default),
            location: None,
            storage_class: Some(StorageClass::Standard),
        })
    }

    /// Returns whether `held`, the value of a bucket's `field`, agrees with `declared`: a location
    /// up to case, as Cloudflare's REST reference writes it in lower case and its S3 API in upper
    /// case, and any other field by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (held, declared) {
            (Some(Json::String(held)), Json::String(declared)) if field == LOCATION => {
                held.eq_ignore_ascii_case(declared)
            }
            _ => held == Some(declared),
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `r2_bucket/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Bucket { name } => write!(f, "r2_bucket/{name}"),
        }
    }
}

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
pub(crate) enum Jurisdiction {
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

/// `<account-id>/<name>.toml`: the bucket `name`. A field left out takes [`defaults`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bucket {
    /// The jurisdiction.
    #[serde(skip_serializing_if = "Option::is_none")]
    jurisdiction: Option<Jurisdiction>,
    /// The location.
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<Location>,
    /// The storage class of newly uploaded objects.
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_class: Option<StorageClass>,
}

/// `<account-id>/default.toml`, empty, with the account's buckets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    /// The buckets, by name.
    #[serde(skip)]
    buckets: BTreeMap<String, Bucket>,
}

impl Account {
    /// Returns whether `directory`, a directory of `services/cloudflare/`, names the Cloudflare
    /// account: 32 lower-case hexadecimal digits, its id.
    pub(crate) fn names(directory: &str) -> bool {
        directory.len() == 32
            && directory
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    /// Returns the account holding `buckets`, declared in `dir`, each by its file's name.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`](crate::Error::Declared) when a name breaks Cloudflare's grammar of
    /// bucket names.
    pub(crate) fn with(
        mut self,
        dir: &str,
        buckets: impl IntoIterator<Item = (String, Bucket)>,
    ) -> crate::Result<Account> {
        for (name, bucket) in buckets {
            if name.len() < 3 || name.parse::<identity::Name>().is_err() {
                return Err(crate::Error::declared(format!(
                    "invalid bucket `{dir}/{name}.toml`: must be 3 to 63 lower-case letters, \
                     digits and hyphens, starting and ending with a letter or digit"
                )));
            }
            self.buckets.insert(name, bucket);
        }
        Ok(self)
    }

    /// Returns the buckets the account declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        self.buckets
            .iter()
            .map(|(name, bucket)| (Kind::Bucket { name: name.clone() }, fields(bucket)))
            .collect()
    }

    /// Returns the jurisdictions the account's buckets are listed in: `default`, and each a
    /// declared bucket names.
    fn jurisdictions(&self) -> BTreeSet<Jurisdiction> {
        self.buckets
            .values()
            .filter_map(|bucket| bucket.jurisdiction)
            .chain([Jurisdiction::Default])
            .collect()
    }
}

/// A held bucket's id: its jurisdiction and its name, written `<jurisdiction>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Id {
    jurisdiction: Jurisdiction,
    name: String,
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
    #[serde(rename = "success", default)]
    _success: Json,
    #[serde(rename = "errors", default)]
    _errors: Json,
    #[serde(rename = "messages", default)]
    _messages: Json,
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
    #[serde(rename = "per_page", default)]
    _per_page: Json,
    #[serde(rename = "total_count", default)]
    _total_count: Json,
}

/// A bucket, as Cloudflare holds it: the members belmont reads, then its creation date, which it
/// knows and does not read.
#[derive(Debug, Deserialize)]
struct R2Bucket {
    name: String,
    jurisdiction: Option<String>,
    location: Option<String>,
    storage_class: Option<String>,
    #[serde(rename = "creation_date", default)]
    _creation_date: Json,
}

/// Returns `bucket`, reached in `jurisdiction`, as listed: its jurisdiction, as answered or else
/// as reached, its location and its storage class.
fn listed(jurisdiction: Jurisdiction, bucket: R2Bucket) -> Listed {
    let held = [
        (
            JURISDICTION,
            Some(
                bucket
                    .jurisdiction
                    .unwrap_or_else(|| jurisdiction.to_string()),
            ),
        ),
        (LOCATION, bucket.location),
        (STORAGE_CLASS, bucket.storage_class),
    ];
    Listed {
        id: Id {
            jurisdiction,
            name: bucket.name.clone(),
        }
        .to_string(),
        kind: ResourceKind::R2(Kind::Bucket { name: bucket.name }),
        fields: held
            .into_iter()
            .filter_map(|(field, value)| Some((String::from(field), Json::from(value?))))
            .collect(),
    }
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
    /// Returns the client of the account of id `account`, declared as `declared`, with `token`,
    /// against the API at `api`.
    pub(super) fn at(account: &str, declared: &Account, token: SecretString, api: &str) -> Client {
        Client {
            http: http::client(),
            token,
            account: account.to_owned(),
            jurisdictions: declared.jurisdictions(),
            api: api.to_owned(),
        }
    }

    /// Returns the request of `method` to the account's buckets, then `path`, in `jurisdiction`.
    fn request(
        &self,
        method: &Method,
        path: &str,
        jurisdiction: Jurisdiction,
    ) -> Call<RequestBuilder> {
        Ok(self
            .http
            .request(
                method.clone(),
                format!("{}accounts/{}/r2/buckets{path}", self.api, self.account),
            )
            .header(AUTHORIZATION, bearer(&self.token)?)
            .header(JURISDICTION_HEADER, jurisdiction.to_string()))
    }

    /// Sends `request`, of `method`, again as [`http::retry`] says, and reads its answer.
    async fn send<T: DeserializeOwned>(
        method: &Method,
        request: RequestBuilder,
    ) -> Call<(T, Unseen)> {
        http::call::<Client, T>(method, request).await
    }

    /// Lists the buckets of `jurisdiction`, page by page, until a page is empty or holds no
    /// cursor.
    async fn list(&self, jurisdiction: Jurisdiction) -> Call<Listing> {
        let mut listing = Listing::default();
        let mut cursor: Option<String> = None;
        loop {
            let query: Vec<(&str, String)> = [("per_page", PER_PAGE.to_string())]
                .into_iter()
                .chain(cursor.take().map(|cursor| ("cursor", cursor)))
                .collect();
            let request = self.request(&Method::GET, "", jurisdiction)?.query(&query);
            let (page, unseen): (Page, _) = Client::send(&Method::GET, request).await?;
            listing.unseen.extend(unseen);
            let empty = page.result.buckets.is_empty();
            listing.listed.extend(
                page.result
                    .buckets
                    .into_iter()
                    .map(|bucket| listed(jurisdiction, bucket)),
            );
            cursor = page
                .result_info
                .and_then(|info| info.cursor)
                .filter(|cursor| !cursor.is_empty());
            if empty || cursor.is_none() {
                return Ok(listing);
            }
        }
    }
}

impl http::Api for Client {
    fn message(body: &[u8]) -> Option<String> {
        message(body)
    }
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::R2(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the account's buckets in each of its jurisdictions.
    async fn read(&self, _scope: &[&Kind]) -> Call<Listing> {
        let mut listing = Listing::default();
        for jurisdiction in &self.jurisdictions {
            listing.extend([self.list(*jurisdiction).await?]);
        }
        Ok(listing)
    }

    /// Creates the bucket `kind` in the jurisdiction `fields` name, with their location as its
    /// location hint and their storage class, and returns it as Cloudflare answers it.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        let Kind::Bucket { name } = kind;
        let jurisdiction = match fields.get(JURISDICTION) {
            Some(value) => Jurisdiction::deserialize(value).map_err(|_| {
                Failure::Refused(format!(
                    "invalid jurisdiction of bucket `{name}`: `{value}`"
                ))
            })?,
            None => Jurisdiction::Default,
        };
        let mut body = json!({ "name": name });
        if let Some(location) = fields.get(LOCATION) {
            body["locationHint"] = location.clone();
        }
        if let Some(class) = fields.get(STORAGE_CLASS) {
            body["storageClass"] = class.clone();
        }
        let request = self.request(&Method::POST, "", jurisdiction)?.json(&body);
        let (created, _): (Answer<R2Bucket>, _) = Client::send(&Method::POST, request).await?;
        Ok(listed(jurisdiction, created.result))
    }

    /// Sets the storage class of the bucket `kind`, held as `held`, and returns it as Cloudflare
    /// answers it. A jurisdiction or a location is refused: a bucket takes them when created.
    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        let Kind::Bucket { name } = kind;
        if let Some(field) = FIXED.iter().find(|field| fields.contains_key(**field)) {
            return Err(Failure::Refused(format!(
                "cannot change `{field}` of existing bucket `{name}`"
            )));
        }
        let id: Id = held.id.parse()?;
        let class = fields
            .get(STORAGE_CLASS)
            .and_then(Json::as_str)
            .ok_or_else(|| {
                Failure::Refused(format!("missing `storage_class` of bucket `{name}`"))
            })?;
        let request = self
            .request(&Method::PATCH, &format!("/{}", id.name), id.jurisdiction)?
            .header(STORAGE_CLASS_HEADER, class);
        let (updated, _): (Answer<R2Bucket>, _) = Client::send(&Method::PATCH, request).await?;
        Ok(listed(id.jurisdiction, updated.result))
    }

    /// Deletes the bucket `kind`, held as `id`. Cloudflare refuses a bucket that holds objects,
    /// and the failure says so.
    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        let Kind::Bucket { name } = kind;
        let id: Id = id.parse()?;
        let request = self.request(&Method::DELETE, &format!("/{}", id.name), id.jurisdiction)?;
        match Client::send::<Answer<Json>>(&Method::DELETE, request).await {
            Ok(_) => Ok(()),
            Err(Failure::Refused(message)) if message.contains(NOT_EMPTY) => Err(Failure::Refused(
                format!("cannot delete bucket `{name}`: not empty ({message})"),
            )),
            Err(failure) => Err(failure),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value as Json, json};

    use super::{Account, Bucket, Id, Jurisdiction, Kind};
    use crate::kind::Kind as _;

    #[test]
    fn an_account_directory_is_named_by_its_id() {
        assert!(Account::names("0123456789abcdef0123456789abcdef"));
        assert!(!Account::names("012.dev"));
        assert!(!Account::names("0123456789ABCDEF0123456789ABCDEF"));
        assert!(!Account::names("0123456789abcdef0123456789abcde"));
    }

    #[test]
    fn a_bucket_name_breaking_cloudflares_grammar_is_refused() {
        for name in ["ab", "-backups", "Backups", "back_ups"] {
            let refused = Account::default()
                .with(
                    "services/cloudflare/a",
                    [(String::from(name), Bucket::default())],
                )
                .expect_err(name);
            assert!(refused.to_string().contains("invalid bucket"), "{refused}");
        }
        Account::default()
            .with(
                "services/cloudflare/a",
                [(String::from("abc"), Bucket::default())],
            )
            .expect("a bucket");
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

    #[test]
    fn a_location_agrees_up_to_case() {
        fn agrees(field: &str, held: Option<&Json>, declared: &Json) -> bool {
            let name = String::from("backups");
            Kind::Bucket { name }.agrees(field, held, declared)
        }
        assert!(agrees("location", Some(&json!("WEUR")), &json!("weur")));
        assert!(!agrees("location", Some(&json!("ENAM")), &json!("weur")));
        assert!(!agrees(
            "storage_class",
            Some(&json!("standard")),
            &json!("Standard")
        ));
        assert!(!agrees("location", None, &json!("weur")));
    }
}
