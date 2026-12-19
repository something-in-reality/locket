//! The DNS records of a zone: the canonical form of a record, the form in which Cloudflare stores
//! and writes it, and how a plan displays it.
//!
//! Records are compared in canonical form. The name and any host name in the data are in
//! Punycode, lower case, without a trailing dot. An address is in its standard notation. A TXT
//! record is its text, regardless of quoting, and is displayed as one quoted string if its text
//! would otherwise read as quoted strings. CAA data has its value quoted. TLSA data is in lower
//! case hexadecimal.

use std::borrow::Cow;
use std::fmt::{self, Write as _};
use std::net::{AddrParseError, Ipv4Addr, Ipv6Addr};

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::dns::{KIND, Kind, Record};

use crate::error::Error;
use crate::wire::{Data, DnsRecord, WriteRecord};

/// The data of a record, with one variant per record type.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    /// The host name of a CNAME or NS record.
    Host(String),
    Txt(String),
    Mx {
        preference: u16,
        exchange: String,
    },
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Caa {
        flags: u8,
        tag: String,
        value: String,
    },
    Tlsa {
        usage: u8,
        selector: u8,
        matching_type: u8,
        certificate: String,
    },
}

impl fmt::Display for Value {
    /// Writes the data in the presentation format of its type.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::A(address) => write!(f, "{address}"),
            Value::Aaaa(address) => write!(f, "{address}"),
            Value::Host(host) => f.write_str(host),
            Value::Txt(text) if unquoted(text).is_some() => quoted(f, text),
            Value::Txt(text) => f.write_str(text),
            Value::Mx {
                preference,
                exchange,
            } => write!(f, "{preference} {exchange}"),
            Value::Srv {
                priority,
                weight,
                port,
                target,
            } => {
                write!(f, "{priority} {weight} {port} {target}")
            }
            Value::Caa { flags, tag, value } => {
                write!(f, "{flags} {tag} ")?;
                quoted(f, value)
            }
            Value::Tlsa {
                usage,
                selector,
                matching_type,
                certificate,
            } => {
                write!(f, "{usage} {selector} {matching_type} {certificate}")
            }
        }
    }
}

impl Value {
    /// Parses `data`, the data of a record of type `kind` in presentation format.
    ///
    /// # Errors
    ///
    /// [`Error::Data`] if `data` does not match the type.
    fn parse(kind: Kind, data: &str) -> Result<Value, Error> {
        let invalid = |source: Option<Box<dyn std::error::Error + Send + Sync>>| Error::Data {
            kind,
            data: data.to_owned(),
            source,
        };
        let words: Vec<&str> = data.split_whitespace().collect();
        let address = |error: AddrParseError| invalid(Some(error.into()));
        let number = |word: &str| {
            word.parse::<u16>()
                .map_err(|error| invalid(Some(error.into())))
        };
        let octet = |word: &str| {
            word.parse::<u8>()
                .map_err(|error| invalid(Some(error.into())))
        };
        Ok(match (kind, words.as_slice()) {
            (Kind::A, _) => Value::A(data.trim().parse().map_err(address)?),
            (Kind::Aaaa, _) => Value::Aaaa(data.trim().parse().map_err(address)?),
            (Kind::Cname | Kind::Ns, [host]) => Value::Host(normal(host)),
            (Kind::Txt, _) => Value::Txt(text(data)),
            (Kind::Mx, [preference, exchange]) => Value::Mx {
                preference: number(preference)?,
                exchange: normal(exchange),
            },
            (Kind::Srv, [priority, weight, port, target]) => Value::Srv {
                priority: number(priority)?,
                weight: number(weight)?,
                port: number(port)?,
                target: normal(target),
            },
            (Kind::Caa, [flags, tag, ..]) => {
                let value = after(data, 2);
                Value::Caa {
                    flags: octet(flags)?,
                    tag: tag.to_ascii_lowercase(),
                    value: unquoted(value).unwrap_or_else(|| value.to_owned()),
                }
            }
            (Kind::Tlsa, [usage, selector, matching_type, certificate @ ..])
                if !certificate.is_empty() =>
            {
                let certificate = certificate.concat().to_ascii_lowercase();
                let hex = certificate.bytes().all(|byte| byte.is_ascii_hexdigit());
                if !hex || !certificate.len().is_multiple_of(2) {
                    return Err(invalid(None));
                }
                Value::Tlsa {
                    usage: octet(usage)?,
                    selector: octet(selector)?,
                    matching_type: octet(matching_type)?,
                    certificate,
                }
            }
            _ => return Err(invalid(None)),
        })
    }

    /// Reads the data of `stored`, a record of type `kind` as Cloudflare stores it.
    fn read(kind: Kind, stored: &DnsRecord) -> Option<Value> {
        let data = stored.data.as_ref();
        Some(match kind {
            Kind::Mx => Value::Mx {
                preference: stored.priority.unwrap_or_default(),
                exchange: normal(&stored.content),
            },
            Kind::Srv => match data {
                Some(Data {
                    priority,
                    weight: Some(weight),
                    port: Some(port),
                    target: Some(target),
                    ..
                }) => Value::Srv {
                    priority: priority.or(stored.priority).unwrap_or_default(),
                    weight: *weight,
                    port: *port,
                    target: normal(target),
                },
                _ => {
                    Value::parse(kind, &format!("{} {}", stored.priority?, stored.content)).ok()?
                }
            },
            Kind::Caa => match data {
                Some(Data {
                    flags: Some(flags),
                    tag: Some(tag),
                    value: Some(value),
                    ..
                }) => Value::Caa {
                    flags: *flags,
                    tag: tag.to_ascii_lowercase(),
                    value: value.clone(),
                },
                _ => Value::parse(kind, &stored.content).ok()?,
            },
            Kind::Tlsa => match data {
                Some(Data {
                    usage: Some(usage),
                    selector: Some(selector),
                    matching_type: Some(matching_type),
                    certificate: Some(certificate),
                    ..
                }) => Value::Tlsa {
                    usage: *usage,
                    selector: *selector,
                    matching_type: *matching_type,
                    certificate: certificate.to_ascii_lowercase(),
                },
                _ => Value::parse(kind, &stored.content).ok()?,
            },
            Kind::A | Kind::Aaaa | Kind::Cname | Kind::Ns | Kind::Txt => {
                Value::parse(kind, &stored.content).ok()?
            }
        })
    }

    /// Returns the content, priority and data fields that Cloudflare expects for this data.
    fn fields(&self) -> (Option<String>, Option<u16>, Option<Data>) {
        match self {
            Value::Mx {
                preference,
                exchange,
            } => (Some(exchange.clone()), Some(*preference), None),
            Value::Srv {
                priority,
                weight,
                port,
                target,
            } => {
                let data = Data {
                    priority: Some(*priority),
                    weight: Some(*weight),
                    port: Some(*port),
                    target: Some(target.clone()),
                    ..Data::default()
                };
                (None, None, Some(data))
            }
            Value::Caa { flags, tag, value } => {
                let data = Data {
                    flags: Some(*flags),
                    tag: Some(tag.clone()),
                    value: Some(value.clone()),
                    ..Data::default()
                };
                (None, None, Some(data))
            }
            Value::Tlsa {
                usage,
                selector,
                matching_type,
                certificate,
            } => {
                let data = Data {
                    usage: Some(*usage),
                    selector: Some(*selector),
                    matching_type: Some(*matching_type),
                    certificate: Some(certificate.clone()),
                    ..Data::default()
                };
                (None, None, Some(data))
            }
            Value::A(_) | Value::Aaaa(_) | Value::Host(_) | Value::Txt(_) => {
                (Some(self.to_string()), None, None)
            }
        }
    }
}

/// Returns a DNS name in the form used to compare records: Punycode, lower case, without a
/// trailing dot. The root is returned as `.`. A name that is not a valid domain name, or whose
/// Punycode would contain a character that a URL's host forbids, is returned in lower case.
fn normal(name: &str) -> String {
    let ascii = idna::domain_to_ascii_cow(name.as_bytes(), idna::AsciiDenyList::URL)
        .map_or_else(|_| name.to_ascii_lowercase(), Cow::into_owned);
    match ascii.trim_end_matches('.') {
        "" => ".".to_owned(),
        name => name.to_owned(),
    }
}

/// Returns `data` after its first `words` words, without surrounding whitespace.
fn after(data: &str, words: usize) -> &str {
    let mut rest = data.trim();
    for _ in 0..words {
        rest = rest
            .split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest.trim_start());
    }
    rest
}

/// Writes `text` as one quoted character string, with each `"` and `\` escaped by a `\`.
fn quoted(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            f.write_char('\\')?;
        }
        f.write_char(c)?;
    }
    f.write_char('"')
}

/// Returns the text of quoted character strings, `"a" "b"` as `ab`, or `None` if `content` is
/// not a sequence of quoted strings.
fn unquoted(content: &str) -> Option<String> {
    let mut chars = content.trim().chars().peekable();
    if chars.peek() != Some(&'"') {
        return None;
    }
    let mut text = String::new();
    while chars.peek().is_some() {
        if chars.next() != Some('"') {
            return None;
        }
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => text.push(chars.next()?),
                other => text.push(other),
            }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
    }
    Some(text)
}

/// Returns the text of a TXT record: its quoted strings joined, or its content if unquoted.
fn text(content: &str) -> String {
    unquoted(content).unwrap_or_else(|| content.to_owned())
}

/// Returns `record` in canonical form.
///
/// # Errors
///
/// [`Error::Data`] if the record's data does not match its type.
pub(crate) fn canonical(record: &Record) -> Result<Record, Error> {
    let value = Value::parse(record.kind, &record.value)?;
    Ok(Record {
        name: normal(&record.name),
        kind: record.kind,
        value: value.to_string(),
    })
}

/// Returns `stored` as a record, or `None` if its type is not one that locket can declare.
pub(crate) fn read(stored: &DnsRecord) -> Option<Record> {
    let kind = stored.kind.parse().ok()?;
    let value = Value::read(kind, stored)?;
    Some(Record {
        name: normal(&stored.name),
        kind,
        value: value.to_string(),
    })
}

/// Returns whether the locket `locket` created `stored`, that is, whether its comment is the
/// locket's owner text.
pub(crate) fn owned(stored: &DnsRecord, locket: &Id<Locket>) -> bool {
    (stored.comment.as_deref()).is_some_and(|comment| infrastructure::is_owner(comment, locket))
}

/// Returns whether `stored` is owned by the locket `locket` and equals `record` in canonical form.
pub(crate) fn is(stored: &DnsRecord, record: &Record, locket: &Id<Locket>) -> bool {
    owned(stored, locket) && read(stored).as_ref() == Some(record)
}

/// Returns `record` in canonical form, as written by a create or a change, with `mark` as its
/// owner comment.
///
/// # Errors
///
/// [`Error::Data`] if the record's data does not match its type.
pub(crate) fn write(record: &Record, mark: &str) -> Result<WriteRecord, Error> {
    let value = Value::parse(record.kind, &record.value)?;
    let (content, priority, data) = value.fields();
    Ok(WriteRecord {
        kind: record.kind.as_str(),
        name: record.name.clone(),
        ttl: 1,
        content,
        priority,
        data,
        comment: mark.to_owned(),
    })
}

/// Checks that each of `records` is in the zone `zone`: that its name equals the zone's name or
/// ends with it after a dot.
///
/// # Errors
///
/// [`Error::Outside`] for the first record that is not in the zone.
pub(crate) fn within(zone: &str, records: &[Record]) -> Result<(), Error> {
    let zone = normal(zone);
    let outside = records.iter().find(|record| {
        record.name != zone
            && !(record.name.strip_suffix(&zone)).is_some_and(|label| label.ends_with('.'))
    });
    match outside {
        Some(record) => Err(Error::Outside {
            zone,
            name: record.name.clone(),
        }),
        None => Ok(()),
    }
}

/// Returns `record` as a plan displays it: the kind `record`, the record's name and type, and
/// its data.
pub(crate) fn resource(record: &Record) -> Resource {
    Resource {
        kind: KIND.to_owned(),
        name: format!("{} {}", record.name, record.kind),
        state: record.value.clone(),
    }
}

/// Record data as the fuzz target `record-data` parses it. Only cargo-fuzz sets `cfg(fuzzing)`.
#[cfg(fuzzing)]
pub mod fuzz {
    use std::fmt;

    use locket::schema::provider::dns::Kind;

    /// The data of a record of one type, in canonical form.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RecordData(super::Value);

    impl RecordData {
        /// Parses `data`, the data of a record of type `kind` in presentation format, or returns
        /// `None` if it does not match the type.
        pub fn parse(kind: Kind, data: &str) -> Option<RecordData> {
            super::Value::parse(kind, data).ok().map(RecordData)
        }
    }

    impl fmt::Display for RecordData {
        /// Writes the data in the presentation format of its type.
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(&self.0, f)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::net::{Ipv4Addr, Ipv6Addr};

    use locket::schema::provider::dns::{Kind, Record};
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::{Value, canonical, within, write};
    use crate::error::Error;
    use crate::wire::DnsRecord;

    /// Returns the record named `name` of type `kind` with the data `value`.
    fn record(name: &str, kind: Kind, value: &str) -> Record {
        Record {
            name: name.to_owned(),
            kind,
            value: value.to_owned(),
        }
    }

    /// Returns a host name in canonical form: the root, or labels of lower case letters, digits,
    /// underscores and inner hyphens, some in Punycode.
    fn any_host() -> impl Strategy<Value = String> {
        let label = prop_oneof![
            4 => "[a-z0-9_]{1,10}(-[a-z0-9]{1,10})?",
            1 => Just("xn--bcher-kva".to_owned()),
        ];
        prop_oneof![
            1 => Just(".".to_owned()),
            9 => vec(label, 1..4).prop_map(|labels| labels.join(".")),
        ]
    }

    /// Returns data of any type in canonical form, with its type.
    fn any_data() -> impl Strategy<Value = (Kind, Value)> {
        let hex = vec(any::<u8>(), 1..48).prop_map(|bytes| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        });
        prop_oneof![
            any::<Ipv4Addr>().prop_map(|address| (Kind::A, Value::A(address))),
            any::<Ipv6Addr>().prop_map(|address| (Kind::Aaaa, Value::Aaaa(address))),
            (prop_oneof![Just(Kind::Cname), Just(Kind::Ns)], any_host())
                .prop_map(|(kind, host)| (kind, Value::Host(host))),
            any::<String>().prop_map(|text| (Kind::Txt, Value::Txt(text))),
            (any::<u16>(), any_host()).prop_map(|(preference, exchange)| {
                let mx = Value::Mx {
                    preference,
                    exchange,
                };
                (Kind::Mx, mx)
            }),
            (any::<[u16; 3]>(), any_host()).prop_map(|([priority, weight, port], target)| {
                let srv = Value::Srv {
                    priority,
                    weight,
                    port,
                    target,
                };
                (Kind::Srv, srv)
            }),
            (any::<u8>(), "[a-z0-9]{1,15}", any::<String>())
                .prop_map(|(flags, tag, value)| (Kind::Caa, Value::Caa { flags, tag, value })),
            (any::<[u8; 3]>(), hex).prop_map(|([usage, selector, matching_type], certificate)| {
                let tlsa = Value::Tlsa {
                    usage,
                    selector,
                    matching_type,
                    certificate,
                };
                (Kind::Tlsa, tlsa)
            }),
        ]
    }

    proptest! {
        #[test]
        fn record_data_parses_from_its_display_as_itself((kind, value) in any_data()) {
            prop_assert_eq!(Value::parse(kind, &value.to_string()).ok(), Some(value));
        }

        #[test]
        fn record_data_written_as_cloudflare_fields_reads_back_as_itself(
            (kind, value) in any_data(),
        ) {
            let record = record("example.org", kind, &value.to_string());
            let written = write(&record, "locket").expect("data in canonical form is written");
            let stored = DnsRecord {
                id: "023e105f4ecef8ad9ca31a8372d0c353".to_owned(),
                kind: written.kind.to_owned(),
                name: written.name,
                content: written.content.unwrap_or_default(),
                priority: written.priority,
                data: written.data,
                comment: Some(written.comment),
            };
            prop_assert_eq!(Value::read(kind, &stored), Some(value));
        }
    }

    #[test]
    fn record_data_that_does_not_match_its_type_is_refused() {
        let refused = [
            (Kind::A, "192.0.2"),
            (Kind::Aaaa, "192.0.2.1"),
            (Kind::Cname, "a.example.org b.example.org"),
            (Kind::Mx, "mail.example.org"),
            (Kind::Srv, "0 5 65536 sip.example.org"),
            (Kind::Caa, "issue letsencrypt.org"),
            (Kind::Tlsa, "3 1 1 d2abde2"),
            (Kind::Tlsa, "3 1 1 certificate"),
        ];
        for (kind, data) in refused {
            let canonical = canonical(&record("example.org", kind, data));
            assert_matches!(canonical, Err(Error::Data { kind: found, .. }) if found == kind);
        }
    }

    #[test]
    fn a_record_whose_name_does_not_end_with_the_zone_after_a_dot_is_refused() {
        let records = [
            record("example.org", Kind::A, "192.0.2.1"),
            record("www.example.org", Kind::A, "192.0.2.1"),
            record("badexample.org", Kind::A, "192.0.2.1"),
        ];
        assert_matches!(
            within("Example.org.", &records),
            Err(Error::Outside { zone, name }) if zone == "example.org" && name == "badexample.org"
        );
    }

    #[test]
    fn a_txt_record_is_its_text_regardless_of_quoting() {
        let quoted = canonical(&record("example.org", Kind::Txt, r#""v=spf1 " "-all""#));
        let plain = canonical(&record("example.org", Kind::Txt, "v=spf1 -all"));
        assert_eq!(quoted.ok(), plain.ok());
    }

    #[test]
    fn caa_data_is_its_flags_tag_and_value_whatever_the_whitespace_between() {
        let caa = Value::Caa {
            flags: 0,
            tag: "issue".to_owned(),
            value: "letsencrypt.org".to_owned(),
        };
        let parsed = Value::parse(Kind::Caa, " 0 \t ISSUE  \"letsencrypt.org\" ");
        assert_eq!(parsed.ok(), Some(caa));
    }

    #[test]
    fn a_name_has_no_trailing_dot_however_the_dot_is_written() {
        let names = ["Example.org.", "example.org\u{3002}", "example.org"];
        assert_eq!(names.map(super::normal), ["example.org"; 3]);
    }
}
