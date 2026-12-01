//! `google_workspace`: a Google Workspace domain's users, their aliases and send-as addresses,
//! and the domain's groups with their settings and members.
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
//! Fields are Google's names, and a field the declaration leaves out is Google's, except a user's
//! `suspended`, which is false. Each alias of a user and each member of a group is a resource of
//! its own, named by its address in lower case, so one held and not declared is undeclared like
//! any other; a member's `role` is the group's list that names it, `members`, `managers` or
//! `owners`. A group's settings are compared by the settings declared, and a declaration states
//! none that Google rewrites or refuses together. Names and addresses match in any case, as
//! Google's do. A user held and not declared is suspended, its mailbox and files kept, and
//! declared again is signed in; belmont deletes no user. belmont never sets a known password or
//! reads one: Google takes a password with each new user, so a user belmont creates gets 192
//! random bits nobody holds and must change at its first sign-in, after an administrator resets
//! it.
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
//! name     = "Team"
//! owners   = ["someone@012.dev"]
//! managers = ["other@012.dev"]
//! members  = ["third@012.dev"]
//!
//! [group.settings]
//! whoCanPostMessage = "ALL_MEMBERS_CAN_POST"
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use data_encoding::BASE64URL_NOPAD;
use google_cloud_auth::credentials::service_account;
use google_cloud_auth::signer::Signer;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use tokio::sync::Mutex;

use crate::http::{self, Call, Failure, Unseen};
use crate::kind::{self, Asked, Effects, Exists, Info, Kind as _, Removal, Step};
use crate::plan::{Fields, Listed, Listing, Note, fields};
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

/// A user's fields: its given and family names, organisational unit, and suspension.
const GIVEN_NAME: &str = "givenName";
const FAMILY_NAME: &str = "familyName";
const ORG_UNIT: &str = "orgUnitPath";
const SUSPENDED: &str = "suspended";

/// A group's fields: its name, description and settings.
const NAME: &str = "name";
const DESCRIPTION: &str = "description";
const GROUP_SETTINGS: &str = "settings";

/// A member's field, its role in the group, and the roles the Directory API names.
const ROLE: &str = "role";
const OWNER: &str = "OWNER";
const MANAGER: &str = "MANAGER";
const MEMBER: &str = "MEMBER";

/// The message of a 400 with which Google answers a write whose parent it has made and not yet
/// shows, as it answers a 412.
const UNSETTLED: &str = "Invalid Input: resource_id";

/// A Google Workspace resource of the account's domain, by the local part of its address.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum Kind {
    /// A user.
    User {
        /// The local part of the user's primary address.
        name: String,
    },
    /// An alias of a user: another address its mail arrives at.
    Alias {
        /// The local part of the user's primary address.
        user: String,
        /// The address, in lower case.
        address: String,
    },
    /// A send-as address of a user.
    SendAs {
        /// The local part of the user's primary address.
        user: String,
        /// The address, in lower case.
        address: String,
    },
    /// A group, with its settings.
    Group {
        /// The local part of the group's address.
        name: String,
    },
    /// A member of a group.
    Member {
        /// The local part of the group's address.
        group: String,
        /// The member's address, in lower case.
        address: String,
    },
}

impl kind::Kind for Kind {
    /// Returns what the plan and the pass know of the kind. A user is suspended where it would be
    /// removed, and a change of its suspension, which signs it in or out, is asked; a group's
    /// settings say who may read and join it, so their change is asked; a member whose role
    /// rises, to manager or owner of its group, is asked.
    fn info(&self) -> &'static Info {
        const USER: Info = Info {
            exists: Exists::OnRequest(Removal::Archive {
                field: SUSPENDED,
                verb: "suspend",
                past: "suspended",
            }),
            asked: &[Asked::Any(SUSPENDED)],
            effects: Effects {
                remove: "suspends the user; its mailbox and files are kept",
                ..Effects::PLAIN
            },
            ..Info::new(Step::User)
        };
        const ALIAS: Info = Info {
            effects: Effects {
                remove: "deletes the alias; mail to it is refused",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Alias)
        };
        const SEND_AS: Info = Info::new(Step::SendAs);
        const GROUP: Info = Info {
            asked: &[Asked::Any(GROUP_SETTINGS)],
            effects: Effects {
                remove: "deletes the group with its conversations",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Group)
        };
        const MEMBER: Info = Info {
            asked: &[Asked::Rise(ROLE, &[self::MEMBER, MANAGER, OWNER])],
            effects: Effects {
                remove: "removes the member from the group",
                ..Effects::PLAIN
            },
            ..Info::new(Step::Member)
        };
        match self {
            Kind::User { .. } => &USER,
            Kind::Alias { .. } => &ALIAS,
            Kind::SendAs { .. } => &SEND_AS,
            Kind::Group { .. } => &GROUP,
            Kind::Member { .. } => &MEMBER,
        }
    }

    /// Returns the fields the kind declares where the file leaves them out: a user is not
    /// suspended.
    fn defaults(&self) -> Fields<Json> {
        match self {
            Kind::User { .. } => Fields::from([(String::from(SUSPENDED), Json::Bool(false))]),
            _ => Fields::new(),
        }
    }

    /// Returns whether `self` names `listed`: their names agree in any case, as Google's do.
    fn names(&self, listed: &Kind) -> bool {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        match (self, listed) {
            (Kind::User { name }, Kind::User { name: other })
            | (Kind::Group { name }, Kind::Group { name: other }) => same(name, other),
            (
                Kind::Alias { user, address },
                Kind::Alias {
                    user: other,
                    address: held,
                },
            )
            | (
                Kind::SendAs { user, address },
                Kind::SendAs {
                    user: other,
                    address: held,
                },
            )
            | (
                Kind::Member {
                    group: user,
                    address,
                },
                Kind::Member {
                    group: other,
                    address: held,
                },
            ) => same(user, other) && same(address, held),
            _ => false,
        }
    }

    /// Returns whether `held`, the value of `field` Google holds, agrees with `declared`: settings
    /// by each setting declared, and any other value by equality.
    fn agrees(&self, field: &str, held: Option<&Json>, declared: &Json) -> bool {
        match (field, held) {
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
    /// Writes `user/<name>`, `alias/<user>/<address>`, `send_as/<user>/<address>`,
    /// `group/<name>` or `member/<group>/<address>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::User { name } => write!(f, "user/{name}"),
            Kind::Alias { user, address } => write!(f, "alias/{user}/{address}"),
            Kind::SendAs { user, address } => write!(f, "send_as/{user}/{address}"),
            Kind::Group { name } => write!(f, "group/{name}"),
            Kind::Member { group, address } => write!(f, "member/{group}/{address}"),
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
    resources: BTreeMap<String, Resource>,
}

/// `<domain>/<name>.toml`: a `[user]` or a `[group]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Resource {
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
    suspended: Option<bool>,
    /// The aliases, each a resource of its own.
    #[serde(default, skip_serializing)]
    aliases: BTreeSet<String>,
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

/// The fields of a group belmont sets: Google's names, its members' addresses by role, and its
/// settings as the Groups Settings API states them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// The addresses of the members whose role is `MEMBER`, each a resource of its own.
    #[serde(default, skip_serializing)]
    members: BTreeSet<String>,
    /// The addresses of the members whose role is `MANAGER`.
    #[serde(default, skip_serializing)]
    managers: BTreeSet<String>,
    /// The addresses of the members whose role is `OWNER`.
    #[serde(default, skip_serializing)]
    owners: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<Settings>,
}

/// A group's settings by name, each a string as the Groups Settings API states it, of a
/// combination Google accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<String, String>")]
pub(crate) struct Settings(BTreeMap<String, String>);

impl TryFrom<BTreeMap<String, String>> for Settings {
    type Error = String;

    /// Returns the settings `settings`, unless they state `archiveOnly` with a `whoCanPostMessage`
    /// Google rewrites or refuses: `archiveOnly` true sets it to `NONE_CAN_POST`, and false
    /// refuses it.
    fn try_from(settings: BTreeMap<String, String>) -> Result<Settings, String> {
        const NONE: &str = "NONE_CAN_POST";
        let setting = |name: &str| settings.get(name).map(String::as_str);
        match (setting("archiveOnly"), setting("whoCanPostMessage")) {
            (Some("true"), Some(post)) if post != NONE => Err(format!(
                "invalid `whoCanPostMessage` `{post}`: must be `{NONE}` when `archiveOnly` is \
                 `true`"
            )),
            (Some("false"), Some(NONE)) => Err(format!(
                "invalid `archiveOnly` `false`: must be `true` when `whoCanPostMessage` is \
                 `{NONE}`"
            )),
            _ => Ok(Settings(settings)),
        }
    }
}

impl Domain {
    /// Returns the domain holding `resources`, each by the local part of its address.
    pub(crate) fn with(
        mut self,
        resources: impl IntoIterator<Item = (String, Resource)>,
    ) -> Domain {
        self.resources.extend(resources);
        self
    }

    /// Returns the resources the domain declares, each with its declared fields.
    pub(crate) fn resources(&self) -> Vec<(Kind, Fields<Json>)> {
        let mut resources = Vec::new();
        for (name, resource) in &self.resources {
            match resource {
                Resource::User(user) => {
                    resources.push((Kind::User { name: name.clone() }, fields(user)));
                    resources.extend(user.aliases.iter().map(|address| {
                        let kind = Kind::Alias {
                            user: name.clone(),
                            address: address.to_lowercase(),
                        };
                        (kind, Fields::new())
                    }));
                    resources.extend(user.send_as.iter().map(|(address, send_as)| {
                        let kind = Kind::SendAs {
                            user: name.clone(),
                            address: address.to_lowercase(),
                        };
                        (kind, fields(send_as))
                    }));
                }
                Resource::Group(group) => {
                    resources.push((Kind::Group { name: name.clone() }, fields(group)));
                    let roles = [
                        (MEMBER, &group.members),
                        (MANAGER, &group.managers),
                        (OWNER, &group.owners),
                    ];
                    for (role, addresses) in roles {
                        resources.extend(addresses.iter().map(|address| {
                            let kind = Kind::Member {
                                group: name.clone(),
                                address: address.to_lowercase(),
                            };
                            (kind, Fields::from([(String::from(ROLE), Json::from(role))]))
                        }));
                    }
                }
            }
        }
        resources
    }
}

/// Returns the members of `fields` that `names` names, as an object.
fn pick(fields: &Fields<Json>, names: &[&str]) -> Map<String, Json> {
    names
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), fields.get(*name)?.clone())))
        .collect()
}

/// Returns a user's body of `fields`: its `name` of the declared names, its organisational unit,
/// and its suspension.
fn user_body(fields: &Fields<Json>) -> Map<String, Json> {
    let mut body = pick(fields, &[ORG_UNIT, SUSPENDED]);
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
        .map_err(|error| Failure::Refused(format!("failed to draw a password: {error}")))?;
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
/// The members named with a leading underscore here and below are documented, and not read: they
/// are read as JSON, which the note of unread members does not list.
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
    _kind: Option<Json>,
    _etag: Option<Json>,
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
    #[serde(default)]
    suspended: bool,
    _kind: Option<Json>,
    _etag: Option<Json>,
    _is_admin: Option<Json>,
    _is_delegated_admin: Option<Json>,
    _is_guest_user: Option<Json>,
    _last_login_time: Option<Json>,
    _creation_time: Option<Json>,
    _archival_time: Option<Json>,
    _suspension_reason: Option<Json>,
    _suspension_time: Option<Json>,
    _agreed_to_terms: Option<Json>,
    _archived: Option<Json>,
    _change_password_at_next_login: Option<Json>,
    _ip_whitelisted: Option<Json>,
    _customer_id: Option<Json>,
    _is_mailbox_setup: Option<Json>,
    #[serde(rename = "isEnrolledIn2Sv")]
    _is_enrolled_in_2sv: Option<Json>,
    #[serde(rename = "isEnforcedIn2Sv")]
    _is_enforced_in_2sv: Option<Json>,
    _include_in_global_address_list: Option<Json>,
    _non_editable_aliases: Option<Json>,
    _recovery_email: Option<Json>,
    _recovery_phone: Option<Json>,
    _thumbnail_photo_url: Option<Json>,
    _thumbnail_photo_etag: Option<Json>,
    _emails: Option<Json>,
    _languages: Option<Json>,
    _addresses: Option<Json>,
    _external_ids: Option<Json>,
    _gender: Option<Json>,
    _ims: Option<Json>,
    _keywords: Option<Json>,
    _locations: Option<Json>,
    _notes: Option<Json>,
    _organizations: Option<Json>,
    _phones: Option<Json>,
    _posix_accounts: Option<Json>,
    _relations: Option<Json>,
    _ssh_public_keys: Option<Json>,
    _websites: Option<Json>,
}

/// A user's names.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleName {
    #[serde(default)]
    given_name: String,
    #[serde(default)]
    family_name: String,
    _full_name: Option<Json>,
    _display_name: Option<Json>,
}

impl GoogleUser {
    /// Returns the user's fields as the plan holds them.
    fn fields(&self) -> Fields<Json> {
        Fields::from([
            (
                String::from(GIVEN_NAME),
                Json::from(self.name.given_name.as_str()),
            ),
            (
                String::from(FAMILY_NAME),
                Json::from(self.name.family_name.as_str()),
            ),
            (
                String::from(ORG_UNIT),
                Json::from(self.org_unit_path.as_str()),
            ),
            (String::from(SUSPENDED), Json::from(self.suspended)),
        ])
    }
}

/// A group, as the Directory API answers it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleGroup {
    id: String,
    email: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    _kind: Option<Json>,
    _etag: Option<Json>,
    _direct_members_count: Option<Json>,
    _admin_created: Option<Json>,
    _aliases: Option<Json>,
    _non_editable_aliases: Option<Json>,
}

impl GoogleGroup {
    /// Returns the group `name` as the plan holds it: its name and description, and `settings`
    /// when read.
    fn listed(self, name: &str, settings: Option<Json>) -> Listed {
        let mut fields = Fields::from([
            (String::from(NAME), Json::from(self.name)),
            (String::from(DESCRIPTION), Json::from(self.description)),
        ]);
        if let Some(settings) = settings {
            fields.insert(String::from(GROUP_SETTINGS), settings);
        }
        let kind = Kind::Group {
            name: name.to_owned(),
        };
        listed(kind, self.id, fields)
    }
}

/// A member of a group: a customer member has no address, and a member without a role is a
/// `MEMBER`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleMember {
    email: Option<String>,
    role: Option<String>,
    _kind: Option<Json>,
    _etag: Option<Json>,
    _id: Option<Json>,
    _type: Option<Json>,
    _status: Option<Json>,
}

impl GoogleMember {
    /// Returns the member's fields as the plan holds them.
    fn fields(&self) -> Fields<Json> {
        let role = self.role.as_deref().unwrap_or(MEMBER);
        Fields::from([(String::from(ROLE), Json::from(role))])
    }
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
    _signature: Option<Json>,
    _is_default: Option<Json>,
    _smtp_msa: Option<Json>,
    _verification_status: Option<Json>,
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
            .map_err(|_| token("invalid service account key: not JSON".into()))?;
        let client_id = key["client_id"]
            .as_str()
            .ok_or_else(|| token("invalid service account key: missing `client_id`".into()))?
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
            .map_err(|error| refused("failed to read the key", &error))?;
        let issued = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| refused("failed to read the clock", &error))?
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
            .map_err(|error| refused("failed to sign the assertion", &error))?;
        let assertion = format!("{signed}.{}", BASE64URL_NOPAD.encode(&signature));
        let request = self
            .http
            .post(&self.route.token)
            .form(&[("grant_type", GRANT), ("assertion", assertion.as_str())]);
        let (granted, _): (Granted, _) = http::call::<Client, _>(&Method::POST, request)
            .await
            .map_err(|failure| {
                failure.map(|message| {
                    let mut text = format!("failed to get a token for `{subject}`: {message}");
                    if text.contains("unauthorized_client") {
                        text.push_str(&format!(
                            "; add client id {} with the scopes {} to domain-wide delegation \
                             in the admin console",
                            self.client_id,
                            delegated()
                        ));
                    }
                    text
                })
            })?;
        let mut authorization = HeaderValue::try_from(format!("Bearer {}", granted.access_token))
            .map_err(|_| {
            Failure::Refused(String::from("invalid access token: not a header value"))
        })?;
        authorization.set_sensitive(true);
        let lasts = Duration::from_secs(granted.expires_in).saturating_sub(MARGIN);
        Ok(Token {
            authorization,
            until: Instant::now() + lasts,
        })
    }

    /// Returns the request of `method` to `url` with `query` and `body` under `authorization`.
    fn request(
        &self,
        method: &Method,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&Json>,
        authorization: &HeaderValue,
    ) -> RequestBuilder {
        let request = self
            .http
            .request(method.clone(), url)
            .query(query)
            .header(AUTHORIZATION, authorization.clone());
        match body {
            Some(body) => request.json(body),
            None => request,
        }
    }

    /// Sends `method` to `url` with `query` and `body` under `authorization`, again as
    /// [`http::retry`] says, and reads the answer as `T`, with the paths of its members belmont
    /// does not read.
    async fn fetch<T: DeserializeOwned>(
        &self,
        method: &Method,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&Json>,
        authorization: &HeaderValue,
    ) -> Call<(T, Unseen)> {
        let request = self.request(method, url, query, body, authorization);
        http::call::<Client, T>(method, request).await
    }

    /// [`Client::fetch`] of a change, whose answer's unread members the next read reports.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &Method,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&Json>,
        authorization: &HeaderValue,
    ) -> Call<T> {
        let (answer, _) = self.fetch(method, url, query, body, authorization).await?;
        Ok(answer)
    }

    /// [`Client::call`] of a write to a child of an object this pass may have just made, sent
    /// again as [`http::settled`] says while Google does not yet show its parent.
    async fn child<T: DeserializeOwned>(
        &self,
        method: &Method,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&Json>,
        authorization: &HeaderValue,
    ) -> Call<T> {
        let request = self.request(method, url, query, body, authorization);
        let (answer, _) = http::settled::<Client, T>(method, request).await?;
        Ok(answer)
    }

    /// Returns every item of the list at `url` with `query`, page by page, with the paths of the
    /// pages' members belmont does not read.
    async fn list<T: DeserializeOwned>(
        &self,
        url: &str,
        query: &[(&str, &str)],
        authorization: &HeaderValue,
    ) -> Call<(Vec<T>, Unseen)> {
        let mut items = Vec::new();
        let mut unseen = Unseen::new();
        let mut next: Option<String> = None;
        loop {
            let (page, unread): (Page<T>, _) = {
                let mut paged = query.to_vec();
                if let Some(token) = &next {
                    paged.push(("pageToken", token.as_str()));
                }
                self.fetch(&Method::GET, url, &paged, None, authorization)
                    .await?
            };
            unseen.extend(unread);
            items.extend(page.items);
            next = page.next_page_token.filter(|token| !token.is_empty());
            if next.is_none() {
                return Ok((items, unseen));
            }
        }
    }

    /// Sets the settings of the group `name` where `fields` declares them, and returns the
    /// settings Google answers, once Google shows the group.
    async fn settings(
        &self,
        admin: &HeaderValue,
        name: &str,
        fields: &Fields<Json>,
    ) -> Call<Option<Json>> {
        let Some(settings) = fields.get(GROUP_SETTINGS) else {
            return Ok(None);
        };
        let url = format!("{}{}", self.route.settings, self.address(name));
        self.child(
            &Method::PATCH,
            &url,
            &[("alt", "json")],
            Some(settings),
            admin,
        )
        .await
        .map(Some)
    }

    /// Lists the send-as addresses of the user `user` but its primary one, acting as the user.
    async fn send_as(&self, user: &str) -> Call<Listing> {
        let authorization = self.token(&self.address(user), GMAIL_SCOPES).await?;
        let (page, unseen): (Page<GoogleSendAs>, _) = self
            .fetch(&Method::GET, &self.route.send_as, &[], None, &authorization)
            .await?;
        let listed = page
            .items
            .into_iter()
            .filter(|send_as| !send_as.is_primary)
            .map(|send_as| send_as.listed(user))
            .collect();
        Ok(Listing {
            listed,
            unseen,
            ..Listing::default()
        })
    }

    /// Lists the group `name`, held as `group`: its name and description, and with `whole` its
    /// settings and each of its members.
    async fn group(
        &self,
        admin: &HeaderValue,
        name: String,
        group: GoogleGroup,
        whole: bool,
    ) -> Call<Listing> {
        let mut held = Vec::new();
        let mut unseen = Unseen::new();
        let mut settings: Option<Json> = None;
        if whole {
            let url = format!("{}groups/{}/members", self.route.directory, group.id);
            let (members, unread): (Vec<GoogleMember>, _) = self
                .list(&url, &[("maxResults", GROUPS_PAGE)], admin)
                .await?;
            unseen.extend(unread);
            held.extend(members.into_iter().filter_map(|member| {
                let address = member.email.as_deref()?.to_lowercase();
                let kind = Kind::Member {
                    group: name.clone(),
                    address: address.clone(),
                };
                Some(listed(kind, address, member.fields()))
            }));
            let url = format!("{}{}", self.route.settings, group.email);
            settings = Some(
                self.call(&Method::GET, &url, &[("alt", "json")], None, admin)
                    .await?,
            );
        }
        held.push(group.listed(&name, settings));
        Ok(Listing {
            listed: held,
            unseen,
            ..Listing::default()
        })
    }
}

impl http::Api for Client {
    fn message(body: &[u8]) -> Option<String> {
        message(body)
    }

    /// Returns whether Google answered a write whose parent it has made and does not yet show: a
    /// 412, or a 400 of [`UNSETTLED`]. Neither page of Google's reference documents it.
    fn unsettled(status: StatusCode, body: &[u8]) -> bool {
        status == StatusCode::PRECONDITION_FAILED
            || status == StatusCode::BAD_REQUEST && message(body).as_deref() == Some(UNSETTLED)
    }

    /// Returns whether Google answered a rate limit: a 429, or a 403 whose reason is
    /// `rateLimitExceeded`, `userRateLimitExceeded` or `quotaExceeded`, as the Directory and
    /// Gmail APIs document. Any other 403 is a refusal.
    fn limited(status: StatusCode, body: &[u8]) -> bool {
        status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::FORBIDDEN
                && serde_json::from_slice::<Json>(body).is_ok_and(|body| {
                    body["error"]["errors"].as_array().is_some_and(|errors| {
                        errors.iter().any(|error| {
                            matches!(
                                error["reason"].as_str(),
                                Some(
                                    "rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded"
                                )
                            )
                        })
                    })
                })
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

    /// Lists the domain's users and groups; the aliases and the send-as addresses of each user
    /// `scope` names, and the settings and members of each group `scope` names. A user whose
    /// send-as addresses fail to read, as Google refuses to list them for a user with no usable
    /// mailbox, fails each send-as address `scope` declares of it with Google's answer, and is
    /// noted; the rest of the domain is read.
    async fn read(&self, scope: &[&Kind]) -> Call<Listing> {
        let admin = self.admin().await?;
        let domain = self.domain.as_str();
        let named = |kind: &Kind| scope.iter().any(|declared| declared.names(kind));
        let mut held = Listing::default();
        let url = format!("{}users", self.route.directory);
        let query = [
            ("domain", domain),
            ("maxResults", USERS_PAGE),
            ("projection", "basic"),
        ];
        let (users, unseen): (Vec<GoogleUser>, _) = self.list(&url, &query, &admin).await?;
        held.unseen.extend(unseen);
        for user in users {
            let Some(name) = self.local(&user.primary_email) else {
                continue;
            };
            let kind = Kind::User { name: name.clone() };
            if named(&kind) {
                held.listed.extend(user.aliases.iter().map(|alias| {
                    let address = alias.to_lowercase();
                    let kind = Kind::Alias {
                        user: name.clone(),
                        address: address.clone(),
                    };
                    listed(kind, address, Fields::new())
                }));
            }
            let sends: Vec<&Kind> = scope
                .iter()
                .copied()
                .filter(|kind| {
                    matches!(kind, Kind::SendAs { user: owner, .. } if owner.eq_ignore_ascii_case(&name))
                })
                .collect();
            if !sends.is_empty() {
                match self.send_as(&name).await {
                    Ok(listing) => held.extend([listing]),
                    Err(failure) => {
                        held.failed.extend(sends.into_iter().map(|send_as| {
                            (
                                ResourceKind::GoogleWorkspace(send_as.clone()),
                                failure.clone(),
                            )
                        }));
                        held.notes.insert(Note {
                            kind: Some(ResourceKind::GoogleWorkspace(kind.clone())),
                            text: String::from(
                                "its send-as addresses could not be read, so none of them is \
                                 planned",
                            ),
                        });
                    }
                }
            }
            held.listed
                .push(listed(kind, user.id.clone(), user.fields()));
        }
        let url = format!("{}groups", self.route.directory);
        let query = [("domain", domain), ("maxResults", GROUPS_PAGE)];
        let (groups, unseen): (Vec<GoogleGroup>, _) = self.list(&url, &query, &admin).await?;
        held.unseen.extend(unseen);
        for group in groups {
            let Some(name) = self.local(&group.email) else {
                continue;
            };
            let whole = named(&Kind::Group { name: name.clone() });
            held.extend([self.group(&admin, name, group, whole).await?]);
        }
        Ok(held)
    }

    /// Creates `kind` with `fields`, and returns it as Google answers the create. A user takes
    /// a random password it must change at its first sign-in; an alias, a send-as address, a
    /// member and a group's settings, which follow the create of their parent, are sent again
    /// while Google does not yet show it. Settings Google refuses fail the group's create, which
    /// the next plan holds as an update.
    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        match kind {
            Kind::User { name } => {
                let admin = self.admin().await?;
                let mut body = user_body(fields);
                body.insert(String::from("primaryEmail"), Json::from(self.address(name)));
                body.insert(String::from("password"), Json::from(password()?));
                body.insert(String::from("changePasswordAtNextLogin"), Json::from(true));
                let url = format!("{}users", self.route.directory);
                let user: GoogleUser = self
                    .call(&Method::POST, &url, &[], Some(&Json::Object(body)), &admin)
                    .await?;
                Ok(listed(kind.clone(), user.id.clone(), user.fields()))
            }
            Kind::Alias { user, address } => {
                let url = format!(
                    "{}users/{}/aliases",
                    self.route.directory,
                    self.address(user)
                );
                let body = json!({ "alias": address });
                let _: Json = self
                    .child(&Method::POST, &url, &[], Some(&body), &self.admin().await?)
                    .await?;
                Ok(listed(kind.clone(), address.clone(), Fields::new()))
            }
            Kind::SendAs { user, address } => {
                let authorization = self.token(&self.address(user), GMAIL_SCOPES).await?;
                let mut body: Map<String, Json> = fields.clone().into_iter().collect();
                body.insert(String::from("sendAsEmail"), Json::from(address.as_str()));
                let send_as: GoogleSendAs = self
                    .child(
                        &Method::POST,
                        &self.route.send_as,
                        &[],
                        Some(&Json::Object(body)),
                        &authorization,
                    )
                    .await?;
                Ok(send_as.listed(user))
            }
            Kind::Group { name } => {
                let admin = self.admin().await?;
                let address = self.address(name);
                let mut body = pick(fields, &[NAME, DESCRIPTION]);
                body.insert(String::from("email"), Json::from(address.as_str()));
                let url = format!("{}groups", self.route.directory);
                let group: GoogleGroup = self
                    .call(&Method::POST, &url, &[], Some(&Json::Object(body)), &admin)
                    .await?;
                let settings = self
                    .settings(&admin, name, fields)
                    .await
                    .map_err(|failure| {
                        failure.context(&format!("{address} created; failed to set its settings"))
                    })?;
                Ok(group.listed(name, settings))
            }
            Kind::Member { group, address } => {
                let url = format!(
                    "{}groups/{}/members",
                    self.route.directory,
                    self.address(group)
                );
                let mut body = pick(fields, &[ROLE]);
                body.insert(String::from("email"), Json::from(address.as_str()));
                let member: GoogleMember = self
                    .child(
                        &Method::POST,
                        &url,
                        &[],
                        Some(&Json::Object(body)),
                        &self.admin().await?,
                    )
                    .await?;
                Ok(listed(kind.clone(), address.clone(), member.fields()))
            }
        }
    }

    /// Sets `fields` of `kind`, held as `held`, and returns it as Google answers the change, a
    /// field no call sets as held: a user's names, unit and suspension; a send-as address's
    /// fields; a group's name and description, and its declared settings; a member's role. An
    /// alias holds no field.
    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        let id = &held.id;
        let mut updated = held.clone();
        match kind {
            Kind::User { .. } => {
                let body = user_body(fields);
                if !body.is_empty() {
                    let url = format!("{}users/{id}", self.route.directory);
                    let body = Json::Object(body);
                    let user: GoogleUser = self
                        .call(&Method::PATCH, &url, &[], Some(&body), &self.admin().await?)
                        .await?;
                    updated.fields.extend(user.fields());
                }
            }
            Kind::SendAs { user, .. } => {
                let authorization = self.token(&self.address(user), GMAIL_SCOPES).await?;
                let url = format!("{}/{id}", self.route.send_as);
                let body = Json::Object(fields.clone().into_iter().collect());
                let send_as: GoogleSendAs = self
                    .call(&Method::PATCH, &url, &[], Some(&body), &authorization)
                    .await?;
                updated.fields.extend(send_as.listed(user).fields);
            }
            Kind::Group { name } => {
                let admin = self.admin().await?;
                let body = pick(fields, &[NAME, DESCRIPTION]);
                if !body.is_empty() {
                    let url = format!("{}groups/{id}", self.route.directory);
                    let body = Json::Object(body);
                    let group: GoogleGroup = self
                        .call(&Method::PATCH, &url, &[], Some(&body), &admin)
                        .await?;
                    updated.fields.extend(group.listed(name, None).fields);
                }
                if let Some(settings) = self.settings(&admin, name, fields).await? {
                    updated
                        .fields
                        .insert(String::from(GROUP_SETTINGS), settings);
                }
            }
            Kind::Member { group, .. } => {
                let url = format!(
                    "{}groups/{}/members/{id}",
                    self.route.directory,
                    self.address(group)
                );
                let body = Json::Object(pick(fields, &[ROLE]));
                let member: GoogleMember = self
                    .call(&Method::PATCH, &url, &[], Some(&body), &self.admin().await?)
                    .await?;
                updated.fields.extend(member.fields());
            }
            Kind::Alias { .. } => {}
        }
        Ok(updated)
    }

    /// Deletes `kind`, held as `id`: an alias, a send-as address, a group, or a member of a group.
    /// belmont deletes no user, and suspends one where it would delete one.
    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        let directory = &self.route.directory;
        let (authorization, url) = match kind {
            Kind::User { .. } => {
                return Err(Failure::Refused(String::from("cannot delete a user")));
            }
            Kind::Alias { user, .. } => (
                self.admin().await?,
                format!("{directory}users/{}/aliases/{id}", self.address(user)),
            ),
            Kind::SendAs { user, .. } => (
                self.token(&self.address(user), GMAIL_SCOPES).await?,
                format!("{}/{id}", self.route.send_as),
            ),
            Kind::Group { .. } => (self.admin().await?, format!("{directory}groups/{id}")),
            Kind::Member { group, .. } => (
                self.admin().await?,
                format!("{directory}groups/{}/members/{id}", self.address(group)),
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
    use std::time::Duration;

    use google_cloud_auth::signer::{self, Signer, SigningProvider};
    use reqwest::StatusCode;
    use serde_json::{Value as Json, json};
    use wiremock::matchers::{
        body_json, body_partial_json, body_string_contains, method, path, query_param,
    };
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Client, Domain, Kind, Resource, ResourceKind, Route};
    use crate::http::{Api as _, Failure};
    use crate::kind::{Asked, Exists, Kind as _, Removal};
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
        let user: Resource = toml::from_str(
            "[user]\ngivenName = \"Some\"\nsuspended = true\naliases = [\"Hello@012.dev\"]\n\
             [user.send-as.\"Hello@012.dev\"]\ntreatAsAlias = true\n",
        )
        .expect("a user");
        let group: Resource = toml::from_str(
            "[group]\nname = \"Team\"\nmembers = [\"someone@012.dev\"]\n\
             owners = [\"Boss@012.dev\"]\n\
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
                r#"user/someone {"givenName":"Some","suspended":true}"#,
                r#"alias/someone/hello@012.dev {}"#,
                r#"send_as/someone/hello@012.dev {"treatAsAlias":true}"#,
                r#"group/team {"name":"Team","settings":{"whoCanJoin":"INVITED_CAN_JOIN"}}"#,
                r#"member/team/someone@012.dev {"role":"MEMBER"}"#,
                r#"member/team/boss@012.dev {"role":"OWNER"}"#,
            ]
        );
        assert!(toml::from_str::<Resource>("[user]\npassword = \"x\"").is_err());
        assert!(toml::from_str::<Resource>("[project]\nname = \"x\"").is_err());
        assert!(toml::from_str::<Domain>("admin = \"a@012.dev\"\ncustomer = \"x\"").is_err());
    }

    // Names and addresses match in any case; settings agree by those declared.
    #[test]
    fn names_match_in_any_case_and_settings_by_those_declared() {
        let user = |name: &str| Kind::User {
            name: String::from(name),
        };
        let alias = |address: &str| Kind::Alias {
            user: String::from("someone"),
            address: String::from(address),
        };
        assert!(user("Someone").names(&user("someone")));
        assert!(alias("Hello@012.dev").names(&alias("hello@012.dev")));
        assert!(!alias("hi@012.dev").names(&alias("hello@012.dev")));
        let group = Kind::Group {
            name: String::from("team"),
        };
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
        assert!(group.info().asked.contains(&Asked::Any("settings")));
        assert!(user("someone").agrees("givenName", Some(&json!("Some")), &json!("Some")));
    }

    // A user is suspended where it would be removed, keeps its mailbox, is not suspended unless
    // declared, and its suspension is asked.
    #[test]
    fn a_user_is_suspended_not_deleted_and_not_suspended_unless_declared() {
        let user = Kind::User {
            name: String::from("someone"),
        };
        let info = user.info();
        assert_eq!(
            info.exists,
            Exists::OnRequest(Removal::Archive {
                field: "suspended",
                verb: "suspend",
                past: "suspended",
            })
        );
        assert!(info.effects.remove.contains("mailbox"));
        assert!(info.asked.contains(&Asked::Any("suspended")));
        assert!(info.replaced_by.is_empty());
        assert_eq!(user.defaults()["suspended"], json!(false));
    }

    // Group settings Google rewrites or refuses together are refused as declared; every other
    // pair, and each alone, is declared.
    #[test]
    fn settings_google_never_accepts_together_are_refused_at_declaration() {
        let declare = |settings: &str| {
            toml::from_str::<Resource>(&format!("[group.settings]\n{settings}"))
                .map_err(|error| error.to_string())
        };
        for settings in [
            "archiveOnly = \"true\"\nwhoCanPostMessage = \"NONE_CAN_POST\"",
            "archiveOnly = \"false\"\nwhoCanPostMessage = \"ALL_MEMBERS_CAN_POST\"",
            "archiveOnly = \"true\"",
            "whoCanPostMessage = \"NONE_CAN_POST\"",
        ] {
            assert!(declare(settings).is_ok(), "{settings}");
        }
        let rewritten =
            declare("archiveOnly = \"true\"\nwhoCanPostMessage = \"ALL_MEMBERS_CAN_POST\"");
        assert!(rewritten.is_err_and(|error| error.contains(
            "invalid `whoCanPostMessage` `ALL_MEMBERS_CAN_POST`: must be `NONE_CAN_POST` when \
             `archiveOnly` is `true`"
        )));
        let refused = declare("archiveOnly = \"false\"\nwhoCanPostMessage = \"NONE_CAN_POST\"");
        assert!(refused.is_err_and(|error| error.contains("invalid `archiveOnly` `false`: must be `true`")));
    }

    // A 403 is a rate limit by its reason, and a 429 whatever its body says.
    #[test]
    fn a_403_is_a_rate_limit_by_its_reason() {
        let body = |reason: &str| {
            json!({ "error": {
                "code": 403, "message": "m",
                "errors": [{ "domain": "usageLimits", "reason": reason, "message": "m" }],
            } })
            .to_string()
        };
        for reason in [
            "rateLimitExceeded",
            "userRateLimitExceeded",
            "quotaExceeded",
        ] {
            assert!(
                Client::limited(StatusCode::FORBIDDEN, body(reason).as_bytes()),
                "{reason}"
            );
        }
        for reason in [
            "forbidden",
            "insufficientPermissions",
            "domainPolicy",
            "dailyLimitExceeded",
        ] {
            assert!(
                !Client::limited(StatusCode::FORBIDDEN, body(reason).as_bytes()),
                "{reason}"
            );
        }
        assert!(Client::limited(StatusCode::TOO_MANY_REQUESTS, b"{}"));
        assert!(!Client::limited(
            StatusCode::BAD_REQUEST,
            body("rateLimitExceeded").as_bytes()
        ));
    }

    // A 412 and a 400 of `Invalid Input: resource_id` stand for a parent not yet shown; any
    // other refusal stays one.
    #[test]
    fn an_answer_of_a_parent_not_yet_shown_is_unsettled() {
        let body = |message: &str| json!({ "error": { "code": 400, "message": message } });
        for (status, message) in [
            (StatusCode::PRECONDITION_FAILED, "Precondition Failed"),
            (StatusCode::BAD_REQUEST, "Invalid Input: resource_id"),
        ] {
            assert!(Client::unsettled(
                status,
                body(message).to_string().as_bytes()
            ));
        }
        for (status, message) in [
            (StatusCode::BAD_REQUEST, "Invalid Input: primaryEmail"),
            (
                StatusCode::FORBIDDEN,
                "Not Authorized to access this resource/api",
            ),
        ] {
            assert!(!Client::unsettled(
                status,
                body(message).to_string().as_bytes()
            ));
        }
    }

    // The read lists the domain's users and groups as the administrator, a scoped user's aliases,
    // its send-as addresses as that user, and a scoped group's members and settings; a user or
    // group out of scope is listed alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_domain_is_read_with_its_scoped_send_as_members_and_settings() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("GET"))
            .and(path("/admin/directory/v1/users"))
            .and(query_param("domain", "012.dev"))
            .and(query_param("projection", "basic"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "kind": "admin#directory#users", "etag": "e",
                "users": [
                    { "kind": "admin#directory#user", "etag": "e1", "id": "1",
                      "primaryEmail": "someone@012.dev", "isAdmin": false,
                      "name": { "givenName": "Some", "familyName": "One",
                                "fullName": "Some One" },
                      "orgUnitPath": "/", "aliases": ["Hello@012.dev"], "phones": [] },
                    { "id": "2", "primaryEmail": "other@012.dev", "orgUnitPath": "/",
                      "suspended": true, "somethingNew": true },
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
                "kind": "admin#directory#groups", "etag": "e",
                "groups": [
                    { "kind": "admin#directory#group", "id": "g1", "email": "team@012.dev",
                      "name": "Team", "directMembersCount": "2" },
                    { "id": "g2", "email": "else@012.dev", "name": "Else" },
                ],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/admin/directory/v1/groups/g1/members"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "members": [
                    { "kind": "admin#directory#member", "id": "m1", "type": "USER",
                      "email": "Someone@012.dev", "role": "OWNER", "status": "ACTIVE" },
                    { "email": "third@012.dev" },
                    { "id": "C01", "type": "CUSTOMER" },
                ],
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
        let someone = Kind::User {
            name: String::from("Someone"),
        };
        let listing = client(&server)
            .read(&[&someone, &send_as, &team])
            .await
            .expect("a read");
        assert_eq!(
            listing.unseen.iter().collect::<Vec<_>>(),
            ["users[].somethingNew"]
        );
        let listed = listing.listed;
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
        assert_eq!(held.len(), 8);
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
            json!({
                "givenName": "Some", "familyName": "One", "orgUnitPath": "/",
                "suspended": false,
            })
        );
        assert_eq!(
            held[&line(
                Kind::User {
                    name: String::from("other")
                },
                "2"
            )],
            json!({
                "givenName": "", "familyName": "", "orgUnitPath": "/",
                "suspended": true,
            })
        );
        let alias = Kind::Alias {
            user: String::from("someone"),
            address: String::from("hello@012.dev"),
        };
        assert_eq!(held[&line(alias, "hello@012.dev")], json!({}));
        let member = Kind::Member {
            group: String::from("team"),
            address: String::from("someone@012.dev"),
        };
        assert_eq!(
            held[&line(member, "someone@012.dev")],
            json!({ "role": "OWNER" })
        );
        let member = Kind::Member {
            group: String::from("team"),
            address: String::from("third@012.dev"),
        };
        assert_eq!(
            held[&line(member, "third@012.dev")],
            json!({ "role": "MEMBER" })
        );
        assert_eq!(
            held[&line(team, "g1")]["settings"]["whoCanJoin"],
            json!("INVITED_CAN_JOIN")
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

    // A created user takes a random password it changes at its first sign-in; an alias and a
    // member are each created and deleted by their address.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_is_created_with_a_random_password_and_an_alias_and_a_member_alone() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/users"))
            .and(body_partial_json(json!({
                "primaryEmail": "someone@012.dev",
                "name": { "givenName": "Some", "familyName": "One" },
                "changePasswordAtNextLogin": true,
                "suspended": false,
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "1", "primaryEmail": "someone@012.dev",
                "name": { "givenName": "Some", "familyName": "One" }, "orgUnitPath": "/",
            })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/users/someone@012.dev/aliases"))
            .and(body_partial_json(json!({ "alias": "hello@012.dev" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "alias": "x" })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(
                "/admin/directory/v1/groups/team@012.dev/members/a@012.dev",
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        let kind = Kind::User {
            name: String::from("someone"),
        };
        let fields = given(json!({
            "givenName": "Some", "familyName": "One", "suspended": false,
        }));
        for _ in 0..2 {
            let created = client.create(&kind, &fields).await.expect("created");
            assert_eq!(created.id, "1");
            assert_eq!(created.fields["givenName"], json!("Some"));
        }
        let alias = Kind::Alias {
            user: String::from("someone"),
            address: String::from("hello@012.dev"),
        };
        let created = client
            .create(&alias, &Fields::new())
            .await
            .expect("created");
        assert_eq!(created.id, "hello@012.dev");
        let member = Kind::Member {
            group: String::from("team"),
            address: String::from("a@012.dev"),
        };
        assert_eq!(client.delete(&member, "a@012.dev").await, Ok(()));
        let requests = requests(&server).await;
        let passwords: Vec<&str> = requests
            .iter()
            .filter(|(_, path, _)| path == "/admin/directory/v1/users")
            .filter_map(|(_, _, body)| body["password"].as_str())
            .collect();
        assert_eq!(passwords.len(), 2);
        assert!(passwords.iter().all(|password| password.len() == 32));
        assert_ne!(passwords[0], passwords[1]);
    }

    // A group's settings are patched with those declared.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_groups_settings_are_patched() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("PATCH"))
            .and(path("/groups/v1/groups/team@012.dev"))
            .and(body_partial_json(
                json!({ "whoCanJoin": "INVITED_CAN_JOIN" }),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "whoCanJoin": "INVITED_CAN_JOIN", "whoCanView": "x" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let kind = Kind::Group {
            name: String::from("team"),
        };
        let held = Listed {
            kind: crate::Kind::GoogleWorkspace(kind.clone()),
            id: String::from("g1"),
            fields: Fields::new(),
        };
        let fields = given(json!({ "settings": { "whoCanJoin": "INVITED_CAN_JOIN" } }));
        let updated = client(&server)
            .update(&kind, &held, &fields)
            .await
            .expect("updated");
        assert_eq!(
            updated.fields["settings"],
            json!({ "whoCanJoin": "INVITED_CAN_JOIN", "whoCanView": "x" })
        );
        assert_eq!(requests(&server).await.len(), 1);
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
            "failed to get a token for `admin@012.dev`: 401: unauthorized_client: Client is \
             unauthorized to retrieve access tokens using this method.; add client id \
             1234567890 with the scopes \
             https://www.googleapis.com/auth/admin.directory.user,\
             https://www.googleapis.com/auth/admin.directory.group,\
             https://www.googleapis.com/auth/apps.groups.settings,\
             https://www.googleapis.com/auth/gmail.settings.basic,\
             https://www.googleapis.com/auth/gmail.settings.sharing to domain-wide delegation \
             in the admin console"
        );
    }

    /// A Google error answer of `code`, `reason` and `message`.
    fn error(code: u16, reason: &str, message: &str) -> ResponseTemplate {
        ResponseTemplate::new(code).set_body_json(json!({ "error": {
            "code": code, "message": message,
            "errors": [{ "domain": "global", "reason": reason, "message": message }],
        } }))
    }

    fn member(group: &str, address: &str) -> Kind {
        Kind::Member {
            group: String::from(group),
            address: String::from(address),
        }
    }

    // A 403 that names each rate limit is waited out, as the answer asks, and a delete then
    // succeeds.
    #[tokio::test(flavor = "multi_thread")]
    async fn each_403_rate_limit_is_waited_out() {
        let server = MockServer::start().await;
        tokens(&server).await;
        let delete = || {
            Mock::given(method("DELETE")).and(path(
                "/admin/directory/v1/groups/team@012.dev/members/a@012.dev",
            ))
        };
        for reason in [
            "rateLimitExceeded",
            "userRateLimitExceeded",
            "quotaExceeded",
        ] {
            delete()
                .respond_with(
                    error(403, reason, "Rate Limit Exceeded").insert_header("Retry-After", "0"),
                )
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
        }
        delete()
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let deleted = client(&server)
            .delete(&member("team", "a@012.dev"), "a@012.dev")
            .await;
        assert_eq!(deleted, Ok(()));
        assert_eq!(requests(&server).await.len(), 4);
    }

    // A rate limit that outlasts the budget is `Limited`, in a 403 as in a 429; a 403 of an
    // authorisation or delegation error is refused with Google's message, once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rate_limit_is_limited_and_an_authorisation_error_is_refused() {
        let server = MockServer::start().await;
        tokens(&server).await;
        for (address, answer) in [
            ("a", error(403, "quotaExceeded", "Quota exceeded")),
            ("b", error(429, "rateLimitExceeded", "Too many requests")),
        ] {
            Mock::given(method("DELETE"))
                .and(path(format!(
                    "/admin/directory/v1/groups/team@012.dev/members/{address}@012.dev"
                )))
                .respond_with(answer.insert_header("Retry-After", "3600"))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("DELETE"))
            .and(path(
                "/admin/directory/v1/groups/team@012.dev/members/c@012.dev",
            ))
            .respond_with(error(
                403,
                "forbidden",
                "Not Authorized to access this resource/api",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        for address in ["a", "b"] {
            let deleted = client
                .delete(
                    &member("team", &format!("{address}@012.dev")),
                    &format!("{address}@012.dev"),
                )
                .await;
            assert!(
                matches!(deleted, Err(Failure::Limited { after: Some(after), .. }) if after == Duration::from_secs(3600)),
                "{deleted:?}"
            );
        }
        let refused = client
            .delete(&member("team", "c@012.dev"), "c@012.dev")
            .await;
        assert_eq!(
            refused,
            Err(Failure::Refused(String::from(
                "403: Not Authorized to access this resource/api"
            )))
        );
    }

    // A write to a child of an object just made is sent again while Google answers its parent
    // absent: a group's settings after the group (404), an alias after its user (400
    // `Invalid Input: resource_id`), and a member after its group (412), which then holds its role.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_to_a_child_is_sent_again_until_google_shows_its_parent() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/groups"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "g1", "email": "team@012.dev", "name": "Team",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/groups/v1/groups/team@012.dev"))
            .respond_with(error(404, "notFound", "Resource Not Found: groupKey"))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/groups/v1/groups/team@012.dev"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "whoCanJoin": "INVITED_CAN_JOIN" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/users/someone@012.dev/aliases"))
            .respond_with(error(400, "invalid", "Invalid Input: resource_id"))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/users/someone@012.dev/aliases"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "alias": "x" })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/groups/team@012.dev/members"))
            .respond_with(error(412, "conditionNotMet", "Precondition Failed"))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/admin/directory/v1/groups/team@012.dev/members"))
            .and(body_partial_json(
                json!({ "email": "a@012.dev", "role": "MANAGER" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "m1", "email": "a@012.dev", "role": "MANAGER", "type": "USER",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server);
        let group = Kind::Group {
            name: String::from("team"),
        };
        let fields = given(json!({
            "name": "Team", "settings": { "whoCanJoin": "INVITED_CAN_JOIN" },
        }));
        let created = client.create(&group, &fields).await.expect("a group");
        assert_eq!(
            created.fields["settings"],
            json!({ "whoCanJoin": "INVITED_CAN_JOIN" })
        );
        let alias = Kind::Alias {
            user: String::from("someone"),
            address: String::from("hello@012.dev"),
        };
        client
            .create(&alias, &Fields::new())
            .await
            .expect("an alias");
        let created = client
            .create(
                &member("team", "a@012.dev"),
                &given(json!({ "role": "MANAGER" })),
            )
            .await
            .expect("a member");
        assert_eq!(created.fields["role"], json!("MANAGER"));
    }

    // A member's role is changed in place, by the member's address.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_members_role_is_patched() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("PATCH"))
            .and(path(
                "/admin/directory/v1/groups/team@012.dev/members/a@012.dev",
            ))
            .and(body_json(json!({ "role": "OWNER" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "m1", "email": "a@012.dev", "role": "OWNER", "type": "USER",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let kind = member("team", "a@012.dev");
        let held = Listed {
            kind: crate::Kind::GoogleWorkspace(kind.clone()),
            id: String::from("a@012.dev"),
            fields: given(json!({ "role": "MEMBER" })),
        };
        let updated = client(&server)
            .update(&kind, &held, &given(json!({ "role": "OWNER" })))
            .await
            .expect("updated");
        assert_eq!(updated.fields["role"], json!("OWNER"));
    }

    // Where the pass removes a user it sets the field its kind archives with, `suspended`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_is_suspended_by_the_field_the_pass_archives_with() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("PATCH"))
            .and(path("/admin/directory/v1/users/1"))
            .and(body_json(json!({ "suspended": true })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "1", "primaryEmail": "someone@012.dev", "orgUnitPath": "/",
                "suspended": true,
            })))
            .expect(1)
            .mount(&server)
            .await;
        let kind = Kind::User {
            name: String::from("someone"),
        };
        let held = Listed {
            kind: crate::Kind::GoogleWorkspace(kind.clone()),
            id: String::from("1"),
            fields: given(json!({ "suspended": false })),
        };
        assert_eq!(
            crate::Kind::GoogleWorkspace(kind.clone()).archived(),
            Some("suspended")
        );
        let updated = client(&server)
            .update(&kind, &held, &given(json!({ "suspended": true })))
            .await
            .expect("suspended");
        assert_eq!(updated.fields["suspended"], json!(true));
    }

    // The Workspace client refuses to delete a user whatever asks it, and calls nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn workspaces_client_deletes_no_user() {
        let server = MockServer::start().await;
        tokens(&server).await;
        let kind = Kind::User {
            name: String::from("someone"),
        };
        assert_eq!(
            client(&server).delete(&kind, "1").await,
            Err(Failure::Refused(String::from("cannot delete a user")))
        );
        assert!(requests(&server).await.is_empty());
    }

    // A user whose send-as addresses Google refuses to list, as it has no mailbox, fails each
    // send-as address it declares with Google's answer and is noted, and the rest of the domain
    // is still read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_without_a_mailbox_does_not_stop_the_read() {
        let server = MockServer::start().await;
        tokens(&server).await;
        Mock::given(method("GET"))
            .and(path("/admin/directory/v1/users"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "users": [{ "id": "1", "primaryEmail": "someone@012.dev", "orgUnitPath": "/" }],
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/gmail/v1/users/me/settings/sendAs"))
            .respond_with(error(400, "failedPrecondition", "Mail service not enabled"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/admin/directory/v1/groups"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "groups": [{ "id": "g1", "email": "team@012.dev", "name": "Team" }],
            })))
            .expect(1)
            .mount(&server)
            .await;
        let send_as = Kind::SendAs {
            user: String::from("someone"),
            address: String::from("hello@012.dev"),
        };
        let listing = client(&server)
            .read(&[&send_as])
            .await
            .expect("a read of the rest");
        let kinds: Vec<String> = listing
            .listed
            .iter()
            .map(|listed| listed.kind.name().to_owned())
            .collect();
        assert_eq!(kinds, ["user", "group"]);
        assert_eq!(
            listing.failed,
            [(
                ResourceKind::GoogleWorkspace(send_as),
                Failure::Refused(String::from("400: Mail service not enabled"))
            )]
        );
        let notes: Vec<String> = listing
            .notes
            .iter()
            .map(|note| format!("{:?} {}", note.kind, note.text))
            .collect();
        assert_eq!(
            notes,
            [format!(
                "{:?} its send-as addresses could not be read, so none of them is planned",
                Some(ResourceKind::GoogleWorkspace(Kind::User {
                    name: String::from("someone")
                }))
            )]
        );
    }
}
