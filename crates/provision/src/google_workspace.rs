//! `google_workspace`: a Google Workspace domain's users with their aliases, the users' send-as
//! addresses, and the domain's groups with their members and settings.
//!
//! An account is a domain of a Workspace customer, `services/google-workspace/<domain>/`, which
//! the customer holds before belmont reads it: a domain it does not hold fails the account's
//! read. Its `default.toml` names `admin`, the administrator the service account acts as; each
//! other `<name>.toml` is the user or the group `<name>@<domain>`. The provider's token,
//! `services/google-workspace/token.secret`, is a service account's key as JSON, whose client id
//! the admin console delegates the domain-wide scopes `admin.directory.user`,
//! `admin.directory.group`, `apps.groups.settings`, `gmail.settings.basic` and
//! `gmail.settings.sharing`.
//!
//! Each call carries an access token of the OAuth 2.0 JWT bearer grant (RFC 7523) whose subject
//! is the user the call acts as: the administrator for the Directory and Groups Settings APIs,
//! and the address's user for Gmail's send-as settings. `google-cloud-auth` signs the assertion
//! with the key; its service account credential has no subject. The APIs are called over
//! belmont's `reqwest` client.
//!
//! Fields are Google's names, and a field the declaration leaves out is Google's. A user's
//! aliases and a group's members are compared as sets of addresses in lower case; a group's
//! settings by the settings declared. belmont never sets a known password or reads one: Google
//! takes a password with each new user, so a user belmont creates gets 192 random bits nobody
//! holds and must change at its first sign-in, after an administrator resets it.
//!
//! ```toml
//! # services/google-workspace/012.dev/default.toml
//! admin = "someone@012.dev"
//!
//! # services/google-workspace/012.dev/someone.toml
//! [user]
//! givenName = "Some"
//! aliases   = ["hello@012.dev"]
//!
//! [user.send-as."hello@012.dev"]
//! displayName  = "012"
//! treatAsAlias = true
//!
//! # services/google-workspace/012.dev/team.toml
//! [group]
//! name    = "Team"
//! members = ["someone@012.dev"]
//!
//! [group.settings]
//! whoCanPostMessage = "ALL_MEMBERS_CAN_POST"
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use backon::{ExponentialBuilder, Retryable as _};
use data_encoding::BASE64URL_NOPAD;
use google_cloud_auth::credentials::service_account;
use google_cloud_auth::signer::Signer;
use reqwest::Method;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use tokio::sync::Mutex;

use crate::http::{self, Call, Failure};
use crate::kind::{self, Effects, Info, Step};
use crate::plan::{Fields, Listed, fields};
use crate::provider::Provider;
use crate::resource::Kind as ResourceKind;

/// The Directory API.
const DIRECTORY: &str = "https://admin.googleapis.com/admin/directory/v1/";

/// The Groups Settings API's groups.
const SETTINGS: &str = "https://www.googleapis.com/groups/v1/groups/";

/// Gmail's send-as addresses of the user a token acts as.
const SEND_AS: &str = "https://gmail.googleapis.com/gmail/v1/users/me/settings/sendAs";

/// Google's OAuth 2.0 token endpoint, the audience of every assertion.
const TOKEN: &str = "https://oauth2.googleapis.com/token";

/// The grant of an assertion a service account's key signs (RFC 7523).
const GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// The scopes of a token that acts as the administrator.
const ADMIN_SCOPES: &str = "https://www.googleapis.com/auth/admin.directory.user \
                            https://www.googleapis.com/auth/admin.directory.group \
                            https://www.googleapis.com/auth/apps.groups.settings";

/// The scopes of a token that acts as a user for its send-as addresses: `basic` lists and
/// patches them, `sharing` creates and deletes them.
const GMAIL_SCOPES: &str = "https://www.googleapis.com/auth/gmail.settings.basic \
                            https://www.googleapis.com/auth/gmail.settings.sharing";

/// How long an assertion asks its token to hold: Google's longest.
const LIFETIME: Duration = Duration::from_secs(3600);

/// How long before its expiry a token is asked for again.
const MARGIN: Duration = Duration::from_secs(60);

/// The longest page of users, and of groups and members, a list asks for.
const USERS_PAGE: &str = "500";
const GROUPS_PAGE: &str = "200";

/// The retry of a 429 or a server error, and of a lost connection but a POST's.
const RETRY: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(500))
    .with_max_delay(Duration::from_secs(8))
    .with_max_times(3)
    .with_jitter();

/// A user's fields: its given and family names, organisational unit and aliases.
const GIVEN_NAME: &str = "givenName";
const FAMILY_NAME: &str = "familyName";
const ORG_UNIT: &str = "orgUnitPath";
const ALIASES: &str = "aliases";

/// A group's fields: its name, description, members and settings.
const NAME: &str = "name";
const DESCRIPTION: &str = "description";
const MEMBERS: &str = "members";
const GROUP_SETTINGS: &str = "settings";

/// A Google Workspace resource of the account's domain, by the local part of its address.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// A user, with its aliases.
    User {
        /// The local part of the user's primary address.
        name: String,
    },
    /// A send-as address of a user.
    SendAs {
        /// The local part of the user's primary address.
        user: String,
        /// The address, in lower case.
        address: String,
    },
    /// A group, with its members and settings.
    Group {
        /// The local part of the group's address.
        name: String,
    },
}

impl kind::Kind for Kind {
    /// Returns what the plan and the pass know of the kind. A user's removal deletes its mailbox
    /// and files.
    fn info(&self) -> &'static Info {
        const USER: Info = Info {
            effects: Effects {
                update: None,
                replace: "deletes the user with its mailbox and files, then creates it",
                remove: "deletes the user with its mailbox and files; the admin console restores \
                         it within 20 days",
            },
            ..Info::new(Step::User)
        };
        const SEND_AS: Info = Info::new(Step::SendAs);
        const GROUP: Info = Info {
            effects: Effects {
                remove: "deletes the group with its conversations",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Group)
        };
        match self {
            Kind::User { .. } => &USER,
            Kind::SendAs { .. } => &SEND_AS,
            Kind::Group { .. } => &GROUP,
        }
    }

    /// Returns whether `held`, the value of `field` Google holds, agrees with `declared`: aliases
    /// and members as sets of addresses in lower case, settings by each setting declared, and any
    /// other value by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (field, held) {
            (ALIASES | MEMBERS, Some(held)) => addresses(Some(held)) == addresses(Some(declared)),
            (GROUP_SETTINGS, Some(Json::Object(held))) => {
                declared.as_object().is_some_and(|declared| {
                    declared
                        .iter()
                        .all(|(setting, value)| held.get(setting) == Some(value))
                })
            }
            (_, held) => held == Some(declared),
        }
    }
}

impl fmt::Display for Kind {
    /// Writes `user/<name>`, `send_as/<user>/<address>` or `group/<name>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::User { name } => write!(f, "user/{name}"),
            Kind::SendAs { user, address } => write!(f, "send_as/{user}/{address}"),
            Kind::Group { name } => write!(f, "group/{name}"),
        }
    }
}

/// `<domain>/default.toml`: the administrator, with the users and groups of the other files.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Domain {
    /// The primary address of the administrator the service account acts as.
    admin: String,
    /// The users and groups, by the local part of their address.
    #[serde(skip)]
    things: BTreeMap<String, Thing>,
}

/// `<domain>/<name>.toml`: a `[user]` or a `[group]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Thing {
    /// A user.
    User(User),
    /// A group.
    Group(Group),
}

/// The fields of a user belmont sets: Google's names, with its send-as addresses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct User {
    #[serde(skip_serializing_if = "Option::is_none")]
    given_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    family_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    org_unit_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aliases: Option<BTreeSet<String>>,
    /// The send-as addresses, by address.
    #[serde(rename = "send-as", default, skip_serializing)]
    send_as: BTreeMap<String, SendAs>,
}

/// `[user.send-as."<address>"]`: the fields of a send-as address belmont sets, Google's names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SendAs {
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    treat_as_alias: Option<bool>,
}

/// The fields of a group belmont sets: Google's names, its members' addresses, and its settings
/// as the Groups Settings API states them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members: Option<BTreeSet<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<BTreeMap<String, String>>,
}

impl Domain {
    /// Returns the domain holding `things`, each by the local part of its address.
    pub(crate) fn with(mut self, things: impl IntoIterator<Item = (String, Thing)>) -> Domain {
        self.things.extend(things);
        self
    }

    /// Returns the resources the domain declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let mut resources = Vec::new();
        for (name, thing) in &self.things {
            match thing {
                Thing::User(user) => {
                    resources.push((Kind::User { name: name.clone() }, fields(user)));
                    resources.extend(user.send_as.iter().map(|(address, send_as)| {
                        let kind = Kind::SendAs {
                            user: name.clone(),
                            address: address.to_lowercase(),
                        };
                        (kind, fields(send_as))
                    }));
                }
                Thing::Group(group) => {
                    resources.push((Kind::Group { name: name.clone() }, fields(group)));
                }
            }
        }
        resources
    }
}

/// Returns the addresses of `value`, an array of strings, in lower case.
fn addresses(value: Option<&Json>) -> BTreeSet<String> {
    value
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(Json::as_str)
        .map(str::to_lowercase)
        .collect()
}

/// Returns `addresses` in lower case, in order, as an array.
fn sorted(addresses: impl IntoIterator<Item = String>) -> Json {
    let set: BTreeSet<String> = addresses.into_iter().map(|a| a.to_lowercase()).collect();
    Json::from(set.into_iter().collect::<Vec<_>>())
}

/// Returns the members of `fields` that `names` names, as an object.
fn pick(fields: &Fields<Json>, names: &[&str]) -> Map<String, Json> {
    names
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), fields.get(*name)?.clone())))
        .collect()
}

/// Returns a user's body of `fields`: its `name` of the declared names, and its organisational
/// unit.
fn user_body(fields: &Fields<Json>) -> Map<String, Json> {
    let mut body = pick(fields, &[ORG_UNIT]);
    let name = pick(fields, &[GIVEN_NAME, FAMILY_NAME]);
    if !name.is_empty() {
        body.insert(String::from("name"), Json::Object(name));
    }
    body
}

/// Returns a password of 192 random bits, which nobody holds.
fn password() -> Call<String> {
    let mut random = [0_u8; 24];
    getrandom::fill(&mut random)
        .map_err(|error| Failure::Refused(format!("drawing a password: {error}")))?;
    Ok(BASE64URL_NOPAD.encode(&random))
}

/// Returns the message of a Google error body: an API's `error.message`, or the token
/// endpoint's `error: error_description`.
fn message(body: &[u8]) -> Option<String> {
    let body: Json = serde_json::from_slice(body).ok()?;
    match &body["error"] {
        Json::Object(error) => error.get("message")?.as_str().map(str::to_owned),
        Json::String(error) => Some(match body["error_description"].as_str() {
            Some(description) => format!("{error}: {description}"),
            None => error.clone(),
        }),
        _ => None,
    }
}

/// A page of a list: its items, under the name the list gives them, and the next page's token.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    #[serde(
        default = "Vec::new",
        alias = "users",
        alias = "groups",
        alias = "members",
        alias = "sendAs"
    )]
    items: Vec<T>,
    #[serde(default)]
    next_page_token: Option<String>,
}

/// A user, as the Directory API answers it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleUser {
    id: String,
    primary_email: String,
    #[serde(default)]
    name: GoogleName,
    #[serde(default)]
    org_unit_path: String,
    #[serde(default)]
    aliases: Vec<String>,
}

/// A user's names.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleName {
    #[serde(default)]
    given_name: String,
    #[serde(default)]
    family_name: String,
}

impl GoogleUser {
    /// Returns the user's fields as the plan holds them.
    fn fields(self) -> Fields<Json> {
        Fields::from([
            (String::from(GIVEN_NAME), Json::from(self.name.given_name)),
            (String::from(FAMILY_NAME), Json::from(self.name.family_name)),
            (String::from(ORG_UNIT), Json::from(self.org_unit_path)),
            (String::from(ALIASES), sorted(self.aliases)),
        ])
    }
}

/// A group, as the Directory API answers it.
#[derive(Debug, Deserialize)]
struct GoogleGroup {
    id: String,
    email: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
}

/// A member of a group: a customer member has no address.
#[derive(Debug, Deserialize)]
struct GoogleMember {
    email: Option<String>,
}

/// A send-as address, as Gmail answers it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleSendAs {
    send_as_email: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    reply_to_address: String,
    #[serde(default)]
    treat_as_alias: bool,
    #[serde(default)]
    is_primary: bool,
}

impl GoogleSendAs {
    /// Returns the address of `user` as the plan holds it.
    fn listed(self, user: &str) -> Listed {
        let kind = Kind::SendAs {
            user: user.to_owned(),
            address: self.send_as_email.to_lowercase(),
        };
        let fields = Fields::from([
            (String::from("displayName"), Json::from(self.display_name)),
            (
                String::from("replyToAddress"),
                Json::from(self.reply_to_address),
            ),
            (
                String::from("treatAsAlias"),
                Json::from(self.treat_as_alias),
            ),
        ]);
        listed(kind, self.send_as_email, fields)
    }
}

/// The id of what a create made.
#[derive(Debug, Deserialize)]
struct Created {
    id: String,
}

/// Returns every scope the admin console delegates to the service account, joined by commas as
/// the console takes them.
fn delegated() -> String {
    let scopes = [ADMIN_SCOPES, GMAIL_SCOPES];
    let scopes: Vec<&str> = scopes.iter().flat_map(|scopes| scopes.split(' ')).collect();
    scopes.join(",")
}

/// The token endpoint's answer.
#[derive(Deserialize)]
struct Granted {
    access_token: String,
    expires_in: u64,
}

/// Returns a listed resource of `kind`, held as `id` with `fields`.
fn listed(kind: Kind, id: String, fields: Fields<Json>) -> Listed {
    Listed {
        kind: ResourceKind::GoogleWorkspace(kind),
        id,
        fields,
    }
}

/// Where the client reaches Google's APIs and its token endpoint.
#[derive(Debug, Clone)]
pub(crate) struct Route {
    directory: String,
    settings: String,
    send_as: String,
    token: String,
}

impl Route {
    /// Returns Google's endpoints.
    pub(crate) fn google() -> Route {
        Route {
            directory: DIRECTORY.to_owned(),
            settings: SETTINGS.to_owned(),
            send_as: SEND_AS.to_owned(),
            token: TOKEN.to_owned(),
        }
    }

    /// Returns each endpoint's path under `base`.
    #[cfg(test)]
    pub(crate) fn local(base: &str) -> Route {
        Route {
            directory: format!("{base}/admin/directory/v1/"),
            settings: format!("{base}/groups/v1/groups/"),
            send_as: format!("{base}/gmail/v1/users/me/settings/sendAs"),
            token: format!("{base}/token"),
        }
    }
}

/// An access token and when it is asked for again.
#[derive(Debug)]
struct Token {
    authorization: HeaderValue,
    until: Instant,
}

/// A request's attempt that did not answer it: a 429 or a server error, or a lost connection.
enum Unanswered {
    Again(reqwest::Response),
    Lost(reqwest::Error),
}

/// One account's client: the domain, the administrator, the key's signer with its client id, and
/// the tokens it holds by subject and scopes.
pub(crate) struct Client {
    domain: String,
    admin: String,
    signer: Signer,
    client_id: String,
    http: reqwest::Client,
    route: Route,
    tokens: Mutex<BTreeMap<(String, &'static str), Token>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("google_workspace::Client")
            .field("domain", &self.domain)
            .field("admin", &self.admin)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns the client of `domain`, declared as `account`, authenticated by the service
    /// account key `key`.
    ///
    /// # Errors
    ///
    /// [`Error::Token`](crate::Error::Token) when `key` is not a service account's key as JSON.
    pub(crate) fn new(domain: &str, account: &Domain, key: &str) -> crate::Result<Client> {
        http::install_ring();
        let token = |source| crate::Error::Token {
            provider: crate::Provider::GoogleWorkspace,
            source,
        };
        let key: Json = serde_json::from_str(key)
            .map_err(|_| token("expected a service account's key as JSON".into()))?;
        let client_id = key["client_id"]
            .as_str()
            .ok_or_else(|| token("expected a service account's key with its client_id".into()))?
            .to_owned();
        let signer = service_account::Builder::new(key)
            .build_signer()
            .map_err(|error| token(error.into()))?;
        Ok(Client::at(
            domain,
            &account.admin,
            (signer, client_id),
            Route::google(),
        ))
    }

    /// Returns the client of `domain` acting as `admin`, signing with `signer`, the key of the
    /// service account `client_id`, reaching Google by `route`.
    pub(crate) fn at(
        domain: &str,
        admin: &str,
        (signer, client_id): (Signer, String),
        route: Route,
    ) -> Client {
        Client {
            domain: domain.to_owned(),
            admin: admin.to_owned(),
            signer,
            client_id,
            http: http::client(),
            route,
            tokens: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns the address of the local part `name` in the domain.
    fn address(&self, name: &str) -> String {
        format!("{name}@{}", self.domain)
    }

    /// Returns the local part of `address` in lower case, when it is in the domain.
    fn local(&self, address: &str) -> Option<String> {
        address
            .to_lowercase()
            .strip_suffix(&format!("@{}", self.domain))
            .map(str::to_owned)
    }

    /// Returns the authorization of a token acting as `subject` with `scopes`: the one held
    /// while it lasts, otherwise a new one.
    async fn token(&self, subject: &str, scopes: &'static str) -> Call<HeaderValue> {
        let mut tokens = self.tokens.lock().await;
        let key = (subject.to_owned(), scopes);
        if let Some(token) = tokens
            .get(&key)
            .filter(|token| Instant::now() < token.until)
        {
            return Ok(token.authorization.clone());
        }
        let token = self.grant(subject, scopes).await?;
        let authorization = token.authorization.clone();
        tokens.insert(key, token);
        Ok(authorization)
    }

    /// Returns the authorization of a token acting as the administrator.
    async fn admin(&self) -> Call<HeaderValue> {
        self.token(&self.admin, ADMIN_SCOPES).await
    }

    /// Asks the token endpoint for a token acting as `subject` with `scopes`, by an assertion
    /// the key signs: `iss` the service account, `sub` the subject, `aud` the endpoint.
    async fn grant(&self, subject: &str, scopes: &'static str) -> Call<Token> {
        let refused =
            |what: &str, error: &dyn fmt::Display| Failure::Refused(format!("{what}: {error}"));
        let issuer = self
            .signer
            .client_email()
            .await
            .map_err(|error| refused("reading the key", &error))?;
        let issued = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| refused("reading the clock", &error))?
            .as_secs();
        let header = BASE64URL_NOPAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = json!({
            "iss": issuer,
            "sub": subject,
            "scope": scopes,
            "aud": self.route.token,
            "iat": issued,
            "exp": issued + LIFETIME.as_secs(),
        });
        let claims = BASE64URL_NOPAD.encode(claims.to_string().as_bytes());
        let signed = format!("{header}.{claims}");
        let signature = self
            .signer
            .sign(signed.as_bytes())
            .await
            .map_err(|error| refused("signing the assertion", &error))?;
        let assertion = format!("{signed}.{}", BASE64URL_NOPAD.encode(&signature));
        let sent = self
            .http
            .post(&self.route.token)
            .form(&[("grant_type", GRANT), ("assertion", assertion.as_str())])
            .send()
            .await;
        let granted: Granted = http::read(sent, message).await.map_err(|failure| {
            let mut text = format!("a token acting as {subject}: {}", failure.message());
            if text.contains("unauthorized_client") {
                text.push_str(&format!(
                    "; in the admin console, Security > Access and data control > API controls > \
                     Manage domain-wide delegation, add client id {} with the scopes {}",
                    self.client_id,
                    delegated()
                ));
            }
            match failure {
                Failure::Refused(_) => Failure::Refused(text),
                Failure::Unknown(_) => Failure::Unknown(text),
            }
        })?;
        let mut authorization = HeaderValue::try_from(format!("Bearer {}", granted.access_token))
            .map_err(|_| {
            Failure::Refused(String::from("the access token is no header value"))
        })?;
        authorization.set_sensitive(true);
        let lasts = Duration::from_secs(granted.expires_in).saturating_sub(MARGIN);
        Ok(Token {
            authorization,
            until: Instant::now() + lasts,
        })
    }

    /// Sends `method` to `url` with `query` and `body` under `authorization`, and reads the
    /// answer as `T`. A 429, a server error and a lost connection (but a POST's, which may have
    /// been served) are sent again as [`RETRY`] says.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &Method,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&Json>,
        authorization: &HeaderValue,
    ) -> Call<T> {
        let send = move || async move {
            let request = self
                .http
                .request(method.clone(), url)
                .query(query)
                .header(AUTHORIZATION, authorization.clone());
            let request = match body {
                Some(body) => request.json(body),
                None => request,
            };
            match request.send().await {
                Ok(response)
                    if response.status().as_u16() == 429 || response.status().is_server_error() =>
                {
                    Err(Unanswered::Again(response))
                }
                Ok(response) => Ok(response),
                Err(error) => Err(Unanswered::Lost(error)),
            }
        };
        let sent = send
            .retry(RETRY)
            .when(|unanswered| match unanswered {
                Unanswered::Again(_) => true,
                Unanswered::Lost(_) => *method != Method::POST,
            })
            .await;
        let sent = match sent {
            Ok(response) | Err(Unanswered::Again(response)) => Ok(response),
            Err(Unanswered::Lost(error)) => Err(error),
        };
        http::read(sent, message).await
    }

    /// Returns every item of the list at `url` with `query`, page by page.
    async fn list<T: DeserializeOwned>(
        &self,
        url: &str,
        query: &[(&str, &str)],
        authorization: &HeaderValue,
    ) -> Call<Vec<T>> {
        let mut items = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let page: Page<T> = {
                let mut paged = query.to_vec();
                if let Some(token) = &next {
                    paged.push(("pageToken", token.as_str()));
                }
                self.call(&Method::GET, url, &paged, None, authorization)
                    .await?
            };
            items.extend(page.items);
            next = page.next_page_token.filter(|token| !token.is_empty());
            if next.is_none() {
                return Ok(items);
            }
        }
    }

    /// Makes the collection at `url` hold the addresses `declared`, from `held`: adds each it
    /// lacks as `{ <field>: <address> }` and deletes each it holds beyond them.
    async fn set(
        &self,
        authorization: &HeaderValue,
        url: &str,
        field: &str,
        declared: &BTreeSet<String>,
        held: &BTreeSet<String>,
    ) -> Call<()> {
        for address in declared.difference(held) {
            let body = Json::Object(Map::from_iter([(
                field.to_owned(),
                Json::from(address.as_str()),
            )]));
            let _: Json = self
                .call(&Method::POST, url, &[], Some(&body), authorization)
                .await?;
        }
        for address in held.difference(declared) {
            let url = format!("{url}/{address}");
            let _: Json = self
                .call(&Method::DELETE, &url, &[], None, authorization)
                .await?;
        }
        Ok(())
    }

    /// Sets the members and the settings of the group `name`, held as `id` with the members
    /// `held`, where `fields` declares them.
    async fn group(
        &self,
        admin: &HeaderValue,
        name: &str,
        id: &str,
        fields: &Fields<Json>,
        held: &BTreeSet<String>,
    ) -> Call<()> {
        if let Some(members) = fields.get(MEMBERS) {
            let url = format!("{}groups/{id}/members", self.route.directory);
            let declared = addresses(Some(members));
            self.set(admin, &url, "email", &declared, held).await?;
        }
        if let Some(settings) = fields.get(GROUP_SETTINGS) {
            let url = format!("{}{}", self.route.settings, self.address(name));
            let _: Json = self
                .call(
                    &Method::PATCH,
                    &url,
                    &[("alt", "json")],
                    Some(settings),
                    admin,
                )
                .await?;
        }
        Ok(())
    }

    /// Lists the send-as addresses of the user `user` but its primary one, acting as the user.
    async fn send_as(&self, user: &str) -> Call<Vec<Listed>> {
        let authorization = self.token(&self.address(user), GMAIL_SCOPES).await?;
        let page: Page<GoogleSendAs> = self
            .call(&Method::GET, &self.route.send_as, &[], None, &authorization)
            .await?;
        Ok(page
            .items
            .into_iter()
            .filter(|send_as| !send_as.is_primary)
            .map(|send_as| send_as.listed(user))
            .collect())
    }

    /// Returns the group's fields as the plan holds them: its name and description, and with
    /// `whole` its members and settings.
    async fn group_fields(
        &self,
        admin: &HeaderValue,
        group: &GoogleGroup,
        whole: bool,
    ) -> Call<Fields<Json>> {
        let mut fields = Fields::from([
            (String::from(NAME), Json::from(group.name.as_str())),
            (
                String::from(DESCRIPTION),
                Json::from(group.description.as_str()),
            ),
        ]);
        if whole {
            let url = format!("{}groups/{}/members", self.route.directory, group.id);
            let members: Vec<GoogleMember> = self
                .list(&url, &[("maxResults", GROUPS_PAGE)], admin)
                .await?;
            let members = sorted(members.into_iter().filter_map(|member| member.email));
            fields.insert(String::from(MEMBERS), members);
            let url = format!("{}{}", self.route.settings, group.email);
            let settings: Json = self
                .call(&Method::GET, &url, &[("alt", "json")], None, admin)
                .await?;
            fields.insert(String::from(GROUP_SETTINGS), settings);
        }
        Ok(fields)
    }
}

impl Provider for Client {
    type Kind = Kind;

    fn kind(kind: &ResourceKind) -> Option<&Kind> {
        match kind {
            ResourceKind::GoogleWorkspace(kind) => Some(kind),
            _ => None,
        }
    }

    /// Lists the domain's users and groups, the send-as addresses of each listed user `scope`
    /// names one of, and the members and settings of each group `scope` names.
    async fn read(&self, scope: &[&Kind]) -> Call<Vec<Listed>> {
        let admin = self.admin().await?;
        let domain = self.domain.as_str();
        let mut held = Vec::new();
        let url = format!("{}users", self.route.directory);
        let query = [
            ("domain", domain),
            ("maxResults", USERS_PAGE),
            ("projection", "basic"),
        ];
        let users: Vec<GoogleUser> = self.list(&url, &query, &admin).await?;
        for user in users {
            let Some(name) = self.local(&user.primary_email) else {
                continue;
            };
            let sends = scope
                .iter()
                .any(|kind| matches!(kind, Kind::SendAs { user: owner, .. } if *owner == name));
            if sends {
                held.extend(self.send_as(&name).await?);
            }
            let id = user.id.clone();
            held.push(listed(Kind::User { name }, id, user.fields()));
        }
        let url = format!("{}groups", self.route.directory);
        let query = [("domain", domain), ("maxResults", GROUPS_PAGE)];
        let groups: Vec<GoogleGroup> = self.list(&url, &query, &admin).await?;
        for group in groups {
            let Some(name) = self.local(&group.email) else {
                continue;
            };
            let kind = Kind::Group { name };
            let fields = self
                .group_fields(&admin, &group, scope.contains(&&kind))
                .await?;
            held.push(listed(kind, group.id, fields));
        }
        Ok(held)
    }

    /// Creates `kind` with `fields`. A user takes a random password it must change at its first
    /// sign-in; its aliases, and a group's members and settings, follow the create, and one
    /// Google refuses fails the create, which the next plan holds as an update.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<()> {
        match kind {
            Kind::User { name } => {
                let admin = self.admin().await?;
                let address = self.address(name);
                let mut body = user_body(fields);
                body.insert(String::from("primaryEmail"), Json::from(address.as_str()));
                body.insert(String::from("password"), Json::from(password()?));
                body.insert(String::from("changePasswordAtNextLogin"), Json::from(true));
                let url = format!("{}users", self.route.directory);
                let created: Created = self
                    .call(&Method::POST, &url, &[], Some(&Json::Object(body)), &admin)
                    .await?;
                let url = format!("{}users/{}/aliases", self.route.directory, created.id);
                let aliases = addresses(fields.get(ALIASES));
                self.set(&admin, &url, "alias", &aliases, &BTreeSet::new())
                    .await
                    .map_err(|failure| {
                        failure.context(&format!("{address} is created; its aliases"))
                    })
            }
            Kind::SendAs { user, address } => {
                let authorization = self.token(&self.address(user), GMAIL_SCOPES).await?;
                let mut body: Map<String, Json> = fields.clone().into_iter().collect();
                body.insert(String::from("sendAsEmail"), Json::from(address.as_str()));
                let _: GoogleSendAs = self
                    .call(
                        &Method::POST,
                        &self.route.send_as,
                        &[],
                        Some(&Json::Object(body)),
                        &authorization,
                    )
                    .await?;
                Ok(())
            }
            Kind::Group { name } => {
                let admin = self.admin().await?;
                let address = self.address(name);
                let mut body = pick(fields, &[NAME, DESCRIPTION]);
                body.insert(String::from("email"), Json::from(address.as_str()));
                let url = format!("{}groups", self.route.directory);
                let created: Created = self
                    .call(&Method::POST, &url, &[], Some(&Json::Object(body)), &admin)
                    .await?;
                self.group(&admin, name, &created.id, fields, &BTreeSet::new())
                    .await
                    .map_err(|failure| {
                        failure.context(&format!("{address} is created; its members and settings"))
                    })
            }
        }
    }

    /// Sets `fields` of `kind`, held as `held`: a user's names and unit, then its aliases as a
    /// set against those held; a send-as address's fields; a group's name and description, then
    /// its members as a set against those held, and its declared settings.
    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<()> {
        let id = &held.id;
        let held = |field: &str| addresses(held.fields.get(field));
        match kind {
            Kind::User { .. } => {
                let admin = self.admin().await?;
                let body = user_body(fields);
                if !body.is_empty() {
                    let url = format!("{}users/{id}", self.route.directory);
                    let body = Json::Object(body);
                    let _: Json = self
                        .call(&Method::PATCH, &url, &[], Some(&body), &admin)
                        .await?;
                }
                if let Some(aliases) = fields.get(ALIASES) {
                    let url = format!("{}users/{id}/aliases", self.route.directory);
                    let declared = addresses(Some(aliases));
                    self.set(&admin, &url, "alias", &declared, &held(ALIASES))
                        .await?;
                }
            }
            Kind::SendAs { user, .. } => {
                let authorization = self.token(&self.address(user), GMAIL_SCOPES).await?;
                let url = format!("{}/{id}", self.route.send_as);
                let body = Json::Object(fields.clone().into_iter().collect());
                let _: Json = self
                    .call(&Method::PATCH, &url, &[], Some(&body), &authorization)
                    .await?;
            }
            Kind::Group { name } => {
                let admin = self.admin().await?;
                let body = pick(fields, &[NAME, DESCRIPTION]);
                if !body.is_empty() {
                    let url = format!("{}groups/{id}", self.route.directory);
                    let body = Json::Object(body);
                    let _: Json = self
                        .call(&Method::PATCH, &url, &[], Some(&body), &admin)
                        .await?;
                }
                self.group(&admin, name, id, fields, &held(MEMBERS)).await?;
            }
        }
        Ok(())
    }

    /// Deletes `kind`, held as `id`: a user with its mailbox, a send-as address, or a group.
    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        let (authorization, url) = match kind {
            Kind::User { .. } => (
                self.admin().await?,
                format!("{}users/{id}", self.route.directory),
            ),
            Kind::SendAs { user, .. } => (
                self.token(&self.address(user), GMAIL_SCOPES).await?,
                format!("{}/{id}", self.route.send_as),
            ),
            Kind::Group { .. } => (
                self.admin().await?,
                format!("{}groups/{id}", self.route.directory),
            ),
        };
        let _: Json = self
            .call(&Method::DELETE, &url, &[], None, &authorization)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use google_cloud_auth::signer::{self, Signer, SigningProvider};
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{body_partial_json, body_string_contains, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Client, Domain, Kind, Route, Thing};
    use crate::kind::Kind as _;
    use crate::plan::{Fields, Listed};
    use crate::provider::Provider as _;

    /// A signer of a fixed signature, which the served token endpoint takes.
    #[derive(Debug)]
    struct Unsigned;

    impl SigningProvider for Unsigned {
        async fn client_email(&self) -> signer::Result<String> {
            Ok(String::from("belmont@project.iam.gserviceaccount.com"))
        }

        async fn sign(&self, _: &[u8]) -> signer::Result<bytes::Bytes> {
            Ok(bytes::Bytes::from_static(b"signature"))
        }
    }

    fn client(server: &MockServer) -> Client {
        Client::at(
            "012.dev",
            "admin@012.dev",
            (Signer::from(Unsigned), String::from("1234567890")),
            Route::local(&server.uri()),
        )
    }

    fn given(value: Json) -> Fields<Json> {
        serde_json::from_value(value).expect("fields")
    }

    async fn tokens(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains(
                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "ya29.test", "expires_in": 3599, "token_type": "Bearer",
            })))
            .mount(server)
            .await;
    }

    async fn requests(server: &MockServer) -> Vec<(String, String, Json)> {
        server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() != "/token")
            .map(|request| {
                let body = serde_json::from_slice(&request.body).unwrap_or(Json::Null);
                (
                    request.method.to_string(),
                    request.url.path().to_owned(),
                    body,
                )
            })
            .collect()
    }

    #[test]
    fn a_domain_declares_its_users_send_as_addresses_and_groups() {
        let domain: Domain = toml::from_str("admin = \"admin@012.dev\"").expect("a domain");
        let user: Thing = toml::from_str(
            "[user]\ngivenName = \"Some\"\naliases = [\"Hello@012.dev\"]\n\
             [user.send-as.\"Hello@012.dev\"]\ntreatAsAlias = true\n",
        )
        .expect("a user");
        let group: Thing = toml::from_str(
            "[group]\nname = \"Team\"\nmembers = [\"someone@012.dev\"]\n\
             [group.settings]\nwhoCanJoin = \"INVITED_CAN_JOIN\"\n",
        )
        .expect("a group");
        let domain = domain.with([
            (String::from("someone"), user),
            (String::from("team"), group),
        ]);
        let lines: Vec<String> = domain
            .resources()
            .iter()
            .map(|(kind, fields)| {
                format!("{kind} {}", serde_json::to_string(fields).expect("json"))
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"user/someone {"aliases":["Hello@012.dev"],"givenName":"Some"}"#,
                r#"send_as/someone/hello@012.dev {"treatAsAlias":true}"#,
                r#"group/team {"members":["someone@012.dev"],"name":"Team","settings":{"whoCanJoin":"INVITED_CAN_JOIN"}}"#,
            ]
        );
        assert!(toml::from_str::<Thing>("[user]\npassword = \"x\"").is_err());
        assert!(toml::from_str::<Thing>("[project]\nname = \"x\"").is_err());
        assert!(toml::from_str::<Domain>("admin = \"a@012.dev\"\ncustomer = \"x\"").is_err());
    }

    #[test]
    fn addresses_agree_as_sets_and_settings_by_those_declared() {
        let user = Kind::User {
            name: String::from("someone"),
        };
        let group = Kind::Group {
            name: String::from("team"),
        };
        let held = json!(["b@012.dev", "a@012.dev"]);
        assert!(user.agrees("aliases", Some(&held), &json!(["A@012.dev", "b@012.dev"])));
        assert!(!user.agrees("aliases", Some(&held), &json!(["a@012.dev"])));
        assert!(group.agrees("members", Some(&held), &json!(["a@012.dev", "b@012.dev"])));
        let settings = json!({ "whoCanJoin": "INVITED_CAN_JOIN", "isArchived": "false" });
        assert!(group.agrees(
            "settings",
            Some(&settings),
            &json!({ "isArchived": "false" })
        ));
        assert!(!group.agrees(
            "settings",
            Some(&settings),
            &json!({ "isArchived": "true" })
        ));
        assert!(user.agrees("givenName", Some(&json!("Some")), &json!("Some")));
    }

    #[test]
    fn a_users_removal_says_it_deletes_the_mailbox() {
        let user = Kind::User {
            name: String::from("someone"),
        };
        assert!(user.info().effects.remove.contains("mailbox"));
        assert!(user.info().replaced_by.is_empty());
    }

    // The read lists the domain's users and groups as the administrator, a scoped user's send-as
    // addresses as that user, and a scoped group's members and settings.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_domain_is_read_with_its_scoped_send_as_members_and_settings() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("GET"))
            .and(path("/admin/directory/v1/users"))
            .and(query_param("domain", "012.dev"))
            .and(query_param("projection", "basic"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "users": [
                    { "id": "1", "primaryEmail": "someone@012.dev",
                      "name": { "givenName": "Some", "familyName": "One" },
                      "orgUnitPath": "/", "aliases": ["Hello@012.dev"] },
                    { "id": "2", "primaryEmail": "other@012.dev", "orgUnitPath": "/" },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/gmail/v1/users/me/settings/sendAs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "sendAs": [
                    { "sendAsEmail": "someone@012.dev", "isPrimary": true, "isDefault": true },
                    { "sendAsEmail": "hello@012.dev", "displayName": "012",
                      "treatAsAlias": true, "verificationStatus": "accepted" },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/admin/directory/v1/groups"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "groups": [
                    { "id": "g1", "email": "team@012.dev", "name": "Team" },
                    { "id": "g2", "email": "else@012.dev", "name": "Else" },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/admin/directory/v1/groups/g1/members"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "members": [{ "email": "Someone@012.dev", "role": "OWNER" }, { "id": "C01" }],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/groups/v1/groups/team@012.dev"))
            .and(query_param("alt", "json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "kind": "groupsSettings#groups", "whoCanJoin": "INVITED_CAN_JOIN",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let send_as = Kind::SendAs {
            user: String::from("someone"),
            address: String::from("hello@012.dev"),
        };
        let team = Kind::Group {
            name: String::from("team"),
        };
        let listed = client(&server)
            .read(&[&send_as, &team])
            .await
            .expect("a read");
        let held: BTreeMap<String, Json> = listed
            .iter()
            .map(
                |Listed {
                     kind, id, fields, ..
                 }| {
                    (
                        format!("{kind:?} {id}"),
                        serde_json::to_value(fields).expect("json"),
                    )
                },
            )
            .collect();
        let line = |kind: Kind, id: &str| format!("{:?} {id}", crate::Kind::GoogleWorkspace(kind));
        assert_eq!(held.len(), 5);
        assert_eq!(
            held[&line(send_as.clone(), "hello@012.dev")],
            json!({ "displayName": "012", "replyToAddress": "", "treatAsAlias": true })
        );
        assert_eq!(
            held[&line(
                Kind::User {
                    name: String::from("someone")
                },
                "1"
            )],
            json!({ "givenName": "Some", "familyName": "One", "orgUnitPath": "/",
                    "aliases": ["hello@012.dev"] })
        );
        assert_eq!(
            held[&line(team, "g1")]["members"],
            json!(["someone@012.dev"])
        );
        assert_eq!(
            held[&line(
                Kind::Group {
                    name: String::from("else")
                },
                "g2"
            )],
            json!({ "name": "Else", "description": "" })
        );
        // One token as the administrator and one as the user, each asked once.
        let grants = server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .filter(|request| request.url.path() == "/token")
            .count();
        assert_eq!(grants, 2);
    }

    // A created user takes a random password it changes at its first sign-in, then its aliases.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_is_created_with_a_random_password_then_its_aliases() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/users"))
            .and(body_partial_json(json!({
                "primaryEmail": "someone@012.dev",
                "name": { "givenName": "Some", "familyName": "One" },
                "changePasswordAtNextLogin": true,
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "1" })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/users/1/aliases"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "alias": "x" })))
            .expect(2)
            .mount(&server)
            .await;
        let client = client(&server);
        let kind = Kind::User {
            name: String::from("someone"),
        };
        let fields = given(json!({
            "givenName": "Some", "familyName": "One", "aliases": ["hello@012.dev"],
        }));
        for _ in 0..2 {
            assert_eq!(client.create(&kind, &fields).await, Ok(()));
        }
        let requests = requests(&server).await;
        let passwords: Vec<&str> = requests
            .iter()
            .filter(|(_, path, _)| path == "/admin/directory/v1/users")
            .filter_map(|(_, _, body)| body["password"].as_str())
            .collect();
        assert_eq!(passwords.len(), 2);
        assert!(passwords.iter().all(|password| password.len() == 32));
        assert_ne!(passwords[0], passwords[1]);
        assert!(
            requests
                .iter()
                .any(|(_, path, body)| path.ends_with("/aliases")
                    && *body == json!({ "alias": "hello@012.dev" }))
        );
    }

    // A group's members are set as a set against those held, and its settings patched.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_groups_members_are_set_as_a_set() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/groups/g1/members"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "m" })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/admin/directory/v1/groups/g1/members/a@012.dev"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/groups/v1/groups/team@012.dev"))
            .and(body_partial_json(
                json!({ "whoCanJoin": "INVITED_CAN_JOIN" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let kind = Kind::Group {
            name: String::from("team"),
        };
        let held = Listed {
            kind: crate::Kind::GoogleWorkspace(kind.clone()),
            id: String::from("g1"),
            fields: given(json!({ "members": ["a@012.dev", "b@012.dev"] })),
        };
        let fields = given(json!({
            "members": ["B@012.dev", "c@012.dev"],
            "settings": { "whoCanJoin": "INVITED_CAN_JOIN" },
        }));
        let done = client(&server).update(&kind, &held, &fields).await;
        assert_eq!(done, Ok(()));
        let requests = requests(&server).await;
        assert_eq!(
            requests[0],
            (
                String::from("POST"),
                String::from("/admin/directory/v1/groups/g1/members"),
                json!({ "email": "c@012.dev" })
            )
        );
        assert_eq!(requests.len(), 3);
    }

    // A refusal of the token endpoint names the subject and Google's error, and a client without
    // domain-wide delegation the console step that grants it: the client id and every scope.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_grant_names_its_subject() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                "error": "unauthorized_client",
                "error_description": "Client is unauthorized to retrieve access tokens using this method.",
            })))
            .mount(&server)
            .await;
        let failure = client(&server).read(&[]).await.expect_err("a refusal");
        assert_eq!(
            failure.message(),
            "a token acting as admin@012.dev: 401: unauthorized_client: Client is unauthorized \
             to retrieve access tokens using this method.; in the admin console, Security > \
             Access and data control > API controls > Manage domain-wide delegation, add client \
             id 1234567890 with the scopes \
             https://www.googleapis.com/auth/admin.directory.user,\
             https://www.googleapis.com/auth/admin.directory.group,\
             https://www.googleapis.com/auth/apps.groups.settings,\
             https://www.googleapis.com/auth/gmail.settings.basic,\
             https://www.googleapis.com/auth/gmail.settings.sharing"
        );
    }
}
