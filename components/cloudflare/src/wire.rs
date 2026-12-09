//! Cloudflare's API v4, as far as zones, their settings and DNS records.

use locket::http::Reason;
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

#[cfg(test)]
mod tests {
    use super::*;

    // Recorded from Cloudflare's reference of `GET zones/{zone_id}/dns_records`.
    const RECORDS: &str = r#"{
        "errors": [], "messages": [], "success": true,
        "result": [
            {"id": "023e105f4ecef8ad9ca31a8372d0c353", "name": "example.org", "type": "MX",
             "content": "mail.example.org", "priority": 10, "proxiable": false, "proxied": false,
             "ttl": 1, "comment": "locket home", "tags": [], "meta": {},
             "created_on": "2014-01-01T05:20:00.12345Z", "modified_on": "2014-01-01T05:20:00.12345Z"},
            {"id": "1", "name": "_sip._tcp.example.org", "type": "SRV",
             "content": "1 5060 sip.example.org", "priority": 10, "ttl": 1, "comment": null,
             "data": {"priority": 10, "weight": 1, "port": 5060, "target": "sip.example.org"}}
        ],
        "result_info": {"count": 2, "page": 1, "per_page": 100, "total_count": 2, "total_pages": 1}
    }"#;

    #[test]
    fn records_read_from_a_list() {
        let page: Envelope<Vec<DnsRecord>> = serde_json::from_str(RECORDS).expect("a page");
        assert_eq!(page.result_info.and_then(|info| info.total_pages), Some(1));
        assert_eq!(
            page.result[0],
            DnsRecord {
                id: "023e105f4ecef8ad9ca31a8372d0c353".into(),
                kind: "MX".into(),
                name: "example.org".into(),
                content: "mail.example.org".into(),
                priority: Some(10),
                data: None,
                comment: Some("locket home".into()),
            }
        );
        let data = page.result[1].data.clone().expect("data");
        assert_eq!(
            (data.priority, data.weight, data.port),
            (Some(10), Some(1), Some(5060))
        );
        assert_eq!(data.target.as_deref(), Some("sip.example.org"));
    }

    #[test]
    fn an_error_reads_as_its_codes_and_messages() {
        let body =
            br#"{"success": false, "errors": [{"code": 9109, "message": "Invalid access token"}],
            "messages": [], "result": null}"#;
        let reason = reason(body).expect("a reason");
        assert_eq!(reason.message, "9109: Invalid access token");
        assert!(!reason.transient);
        assert_eq!(super::reason(b"{}"), None);
    }

    #[test]
    fn a_write_is_cloudflares_json() {
        let write = WriteRecord {
            kind: "MX",
            name: "example.org".into(),
            ttl: 1,
            content: Some("mail.example.org".into()),
            priority: Some(10),
            data: None,
            comment: "locket home".into(),
        };
        assert_eq!(
            serde_json::to_value(&write).expect("JSON"),
            serde_json::json!({"type": "MX", "name": "example.org", "ttl": 1,
                "content": "mail.example.org", "priority": 10, "comment": "locket home"})
        );
    }
}
