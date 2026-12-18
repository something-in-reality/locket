//! The parts of Cloudflare's API v4 used for zones, zone settings and DNS records.

use infrastructure::http::{Answer, Reason};
use serde::{Deserialize, Serialize};

/// A response: its result, and the paging information of a list.
#[derive(Debug, Deserialize)]
pub(crate) struct Envelope<T> {
    pub(crate) result: T,
    #[serde(default)]
    pub(crate) result_info: Option<ResultInfo>,
}

/// The paging information of a list.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ResultInfo {
    pub(crate) total_pages: Option<u32>,
}

/// The errors in an error response.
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

/// Returns the reason in the body of the error response `answer`, as `<code>: <message>` for each
/// error. Only the response status determines whether the error is transient.
pub(crate) fn reason(answer: &Answer) -> Option<Reason> {
    let errors: Errors = serde_json::from_slice(&answer.body).ok()?;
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

/// A zone setting, as Cloudflare stores it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Setting {
    pub(crate) id: String,
    /// The value, absent from the response if the setting has no value.
    #[serde(default)]
    pub(crate) value: Option<serde_json::Value>,
}

/// A DNS record, as Cloudflare stores it.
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

/// The fields of an SRV, CAA or TLSA record, with Cloudflare's field names.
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

/// A DNS record as sent by a create or a change. Its TTL is automatic, and Cloudflare does not
/// proxy it.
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
