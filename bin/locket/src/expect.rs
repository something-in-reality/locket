//! [`Expectations`], what a person expects a diff to show, one line each in the file of
//! `diff --expect`.

use std::fmt;
use std::str::FromStr;

use http::{StatusCode, Uri};
use schema::ParseError;

/// The line that expects no other change.
const NOTHING_ELSE: &str = "and nothing else";

/// The marks a line of a diff that changes something starts with.
const CHANGES: [char; 4] = ['+', '-', '~', '±'];

/// What a person expects of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Expectation {
    /// `<text>`: a line of the diff contains the text.
    Shows(String),
    /// `never <text>`: no line of the diff contains the text.
    Never(String),
    /// `and nothing else`: each line of the diff that changes something contains the text of one of
    /// the file's other lines.
    NothingElse,
    /// `get <url> is <status>`: the locket answers a request for the URL with the status once the
    /// change is deployed.
    Answers(Uri, StatusCode),
}

impl FromStr for Expectation {
    type Err = ParseError;

    fn from_str(line: &str) -> Result<Expectation, ParseError> {
        if line == NOTHING_ELSE {
            return Ok(Expectation::NothingElse);
        }
        if let Some(text) = line.strip_prefix("never ") {
            return Ok(Expectation::Never(text.trim().to_owned()));
        }
        let Some(get) = line.strip_prefix("get ") else {
            return Ok(Expectation::Shows(line.to_owned()));
        };
        let answers = || {
            let (url, status) = get.split_once(" is ")?;
            let url: Uri = url.trim().parse().ok()?;
            let secure = url.scheme_str() == Some("https") && url.host().is_some();
            Some((secure.then_some(url)?, status.trim().parse().ok()?))
        };
        let (url, status) = answers()
            .ok_or_else(|| ParseError::new("expectation: `get https://… is <status>`", line))?;
        Ok(Expectation::Answers(url, status))
    }
}

impl fmt::Display for Expectation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expectation::Shows(text) => f.write_str(text),
            Expectation::Never(text) => write!(f, "never {text}"),
            Expectation::NothingElse => f.write_str(NOTHING_ELSE),
            Expectation::Answers(url, status) => write!(f, "get {url} is {}", status.as_u16()),
        }
    }
}

/// The expectations of a file: one on each line that is not empty and does not start with `#`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Expectations(Vec<Expectation>);

impl FromStr for Expectations {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Expectations, ParseError> {
        let lines = text.lines().map(str::trim);
        let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
        Ok(Expectations(
            lines.map(str::parse).collect::<Result<_, _>>()?,
        ))
    }
}

impl Expectations {
    /// Returns each URL that a request is expected to be answered at.
    pub(crate) fn asked(&self) -> impl Iterator<Item = &Uri> {
        self.0.iter().filter_map(|expectation| match expectation {
            Expectation::Answers(url, _) => Some(url),
            _ => None,
        })
    }

    /// Returns each expectation that a diff of the lines `shown`, without colour, does not meet,
    /// where `answered` returns the status of the locket's answer at a URL, if it answered.
    pub(crate) fn unmet(
        &self,
        shown: &[String],
        answered: impl Fn(&Uri) -> Option<StatusCode>,
    ) -> Vec<&Expectation> {
        let shows = |text: &str| shown.iter().any(|line| line.contains(text));
        let expected = |line: &String| {
            let named = |expectation: &Expectation| match expectation {
                Expectation::Shows(text) => line.contains(text.as_str()),
                _ => false,
            };
            self.0.iter().any(named)
        };
        let met = |expectation: &Expectation| match expectation {
            Expectation::Shows(text) => shows(text),
            Expectation::Never(text) => !shows(text),
            Expectation::NothingElse => {
                let mut changing = shown.iter().filter(|line| changes(line));
                changing.all(expected)
            }
            Expectation::Answers(url, status) => answered(url) == Some(*status),
        };
        let unmet = self.0.iter().filter(|expectation| !met(expectation));
        unmet.collect()
    }
}

/// Returns whether `line`, a line of a diff without colour, changes something.
pub(crate) fn changes(line: &str) -> bool {
    line.starts_with(CHANGES)
}

#[cfg(test)]
mod tests {
    use http::{StatusCode, Uri};

    use super::Expectations;

    /// Returns the expectations of `text` that a diff which shows `shown` does not meet, where the
    /// locket answers each URL with `answer`.
    fn unmet(text: &str, shown: &[&str], answer: Option<StatusCode>) -> Vec<String> {
        let expectations: Expectations = text.parse().expect("the expectations parse");
        let shown: Vec<String> = shown.iter().map(|line| (*line).to_owned()).collect();
        let unmet = expectations.unmet(&shown, |_: &Uri| answer);
        unmet.iter().map(ToString::to_string).collect()
    }

    const SHOWN: [&str; 3] = [
        "+ host cloud: aarch64-linux",
        "~ laptop switches to /nix/store/a",
        "= 3 topics unchanged",
    ];

    #[test]
    fn a_line_is_expected_to_appear_and_a_never_not_to() {
        let text = "# the host\n+ host cloud\n\nhost guest\nnever laptop\nnever guest\n";
        assert_eq!(unmet(text, &SHOWN, None), ["host guest", "never laptop"]);
    }

    #[test]
    fn nothing_else_is_unmet_by_a_change_no_line_names_but_not_by_an_unchanged_part() {
        let some = "host cloud\nand nothing else\n";
        assert_eq!(unmet(some, &SHOWN, None), ["and nothing else"]);
        let every = "host cloud\nlaptop switches\nand nothing else\n";
        assert_eq!(unmet(every, &SHOWN, None), Vec::<String>::new());
    }

    #[test]
    fn an_expected_answer_is_met_by_its_status_alone() {
        let text = "get https://example.org/ is 200";
        let met = unmet(text, &[], Some(StatusCode::OK));
        assert_eq!(met, Vec::<String>::new());
        assert_eq!(unmet(text, &[], Some(StatusCode::NOT_FOUND)), [text]);
        assert_eq!(unmet(text, &[], None), [text]);
    }

    #[test]
    fn a_request_is_an_https_url_and_a_status() {
        for line in [
            "get https://example.org",
            "get http://example.org is 200",
            "get https://example.org is up",
        ] {
            assert!(line.parse::<Expectations>().is_err(), "{line}");
        }
    }
}
