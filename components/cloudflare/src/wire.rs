//! Cloudflare's API v4, as far as zones, their settings and DNS records.

use provider::http::Reason;
use serde::{Deserialize, Serialize};

/// An answer: its result, and a list's paging.
#[derive(Debug, Deserialize)]
pub(crate) struct Envelope<T> {
    pub(crate) result: T,
    #[serde(default)]
    pub(crate) result_info: Option<ResultInfo>,
}

/// A list's paging.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ResultInfo {
    pub(crate) total_pages: Option<u32>,
}

/// An error answer's errors.
#[derive(Debug, Deserialize)]
struct Errors {
    errors: Vec<Message>,
}

/// One error.
#[derive(Debug, Deserialize)]
struct Message {
    code: i64,
    message: String,
}

/// Returns the reason of an error answer's `body`: each error's `<code>: <message>`. Its status
/// alone tells whether it is transient.
pub(crate) fn reason(body: &[u8]) -> Option<Reason> {
    let errors: Errors = serde_json::from_slice(body).ok()?;
    let errors: Vec<String> = errors
        .errors
        .iter()
        .map(|error| format!("{}: {}", error.code, error.message))
        .collect();
    (!errors.is_empty()).then(|| Reason {
        message: errors.join("; "),
        transient: false,
    })
}

/// A zone.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Zone {
    pub(crate) id: String,
    pub(crate) name: String,
}

/// A zone's setting, as Cloudflare holds it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Setting {
    pub(crate) id: String,
    /// Its value; a setting that holds none is answered without one.
    #[serde(default)]
    pub(crate) value: Option<serde_json::Value>,
}

/// A DNS record, as Cloudflare holds it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct DnsRecord {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) content: String,
    pub(crate) priority: Option<u16>,
    pub(crate) data: Option<Data>,
    pub(crate) comment: Option<String>,
}

/// The components of an SRV, CAA or TLSA record, by Cloudflare's names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Data {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) priority: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) weight: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) flags: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) usage: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) selector: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) matching_type: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) certificate: Option<String>,
}

/// A DNS record as a creation or a change writes it. Its TTL is automatic, and Cloudflare does
/// not proxy it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WriteRecord {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) name: String,
    pub(crate) ttl: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) priority: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) data: Option<Data>,
    pub(crate) comment: String,
}
