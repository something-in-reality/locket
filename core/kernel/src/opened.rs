//! The secrets that the components of a host have opened, which none of them writes to the log.

use std::collections::BTreeMap;

use memchr::memmem;
use parking_lot::Mutex;
use schema::Name;
use zeroize::Zeroizing;

/// The fewest bytes of a secret that is looked for. A shorter one may be a word, which others write too.
const LEAST: usize = 16;

/// The fewest bytes of one line of a secret, by which a key is known in a text that writes the ends of lines
/// otherwise, as JSON does.
const LINE: usize = 32;

/// The secrets of a component, by the name that each has there.
type Secrets = BTreeMap<String, Zeroizing<Vec<u8>>>;

/// The secrets of each component that opened one.
#[derive(Default)]
pub(crate) struct Opened(Mutex<BTreeMap<Name, Secrets>>);

impl Opened {
    pub(crate) fn keep(&self, component: &Name, name: String, secret: Zeroizing<Vec<u8>>) {
        let mut opened = self.0.lock();
        let secrets = opened.entry(component.clone()).or_default();
        secrets.insert(name, secret);
    }

    /// Returns the name of a secret of `component` that `bytes` hold, JSON among them, in which a text may hold JSON
    /// again: what is escaped there is known without its backslashes.
    pub(crate) fn within(&self, component: &Name, bytes: &[u8]) -> Option<String> {
        let opened = self.0.lock();
        let mut secrets = opened.get(component)?.iter();
        let bytes = plain(bytes);
        let held = |secret| parts(secret).any(|part| memmem::find(&bytes, &plain(part)).is_some());
        let (name, _) = secrets.find(|(_, secret)| held(secret))?;
        Some(name.clone())
    }
}

fn plain(bytes: &[u8]) -> Zeroizing<Vec<u8>> {
    let plain = bytes.iter().copied().filter(|byte| *byte != b'\\');
    Zeroizing::new(plain.collect())
}

/// Returns what of `secret` is looked for: the whole of it, and each long line but the marks around a key.
fn parts(secret: &[u8]) -> impl Iterator<Item = &[u8]> {
    let whole = secret.trim_ascii();
    let lines = whole.split(|byte| *byte == b'\n').map(<[u8]>::trim_ascii);
    let lines = lines.filter(|line| line.len() >= LINE && !line.starts_with(b"-----"));
    lines.chain((whole.len() >= LEAST).then_some(whole))
}

#[cfg(test)]
mod tests {
    use schema::test::{SITE, VM};

    use super::*;

    #[test]
    fn a_secret_is_known_by_its_text_and_by_each_long_line() {
        let opened = Opened::default();
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIHV0c2lkZSBhbGwgdGhhdCBpcw==\nshort\n";
        for (name, secret) in [
            ("token", "a-token-of-16-by\n"),
            ("pin", "123456789012345"),
            ("key", key),
            ("password", r#"a "word" with \ in it"#),
        ] {
            let secret = Zeroizing::new(secret.as_bytes().to_vec());
            opened.keep(&SITE, name.to_owned(), secret);
        }
        for (text, holds) in [
            (r#"{"why":"a-token-of-16-by is refused"}"#, Some("token")),
            (
                r#"{"found":"{\"is\":\"a \\\"word\\\" with \\\\ in it\"}"}"#,
                Some("password"),
            ),
            ("a-token-of-16-b", None),
            ("123456789012345", None),
            (
                r"\nMC4CAQAwBQYDK2VwBCIEIHV0c2lkZSBhbGwgdGhhdCBpcw==\n",
                Some("key"),
            ),
            (
                "-----BEGIN OPENSSH PRIVATE KEY----- is expected, and short",
                None,
            ),
        ] {
            let holds = holds.map(str::to_owned);
            assert_eq!(opened.within(&SITE, text.as_bytes()), holds, "{text}");
            assert_eq!(opened.within(&VM, text.as_bytes()), None, "{text}");
        }
    }
}
