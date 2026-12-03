//! The apps of `apps/`, each one file, `apps/<app>.nix`: a plain attribute set, `{ source =
//! "<flake reference>"; domain = "<domain>"; inputs = [ "<app>/<topic>" ]; }`, `domain` and
//! `inputs` optional. A host runs the apps its `apps` names; the generated flake takes each such
//! app's `source` as its input `app-<app>`, which the lock pins and `locket update` moves.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use identity::Name;
use nix::{FileSystemObject, FlakeRef};
use provision::dns::Domain;
use rnix::ast::{self, HasEntry as _, InterpolPart};
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::tree;

/// The directory of the apps, beside the locket's file.
pub const APPS: &str = "apps";

/// The extension of an app's file.
const NIX: &str = "nix";

/// An app's name, the stem of its file `apps/<app>.nix`: a [`Name`], the label its records and
/// its host's process name it by.
///
/// `Display` writes the name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct AppName(Name);

impl AppName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Returns the name as the label it is.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.0
    }

    /// Returns the app's file, relative to the top of the locket's directory.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        Path::new(APPS).join(format!("{}.{NIX}", self.0))
    }
}

impl TryFrom<String> for AppName {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        match Name::try_from(text) {
            Ok(name) => Ok(AppName(name)),
            Err(identity::Error::Value { found, .. }) => Err(Error::value(
                "an app's name, a file `apps/<app>.nix`: lowercase letters, digits and `-`, \
                 beginning and ending with a letter or digit, at most 63 characters",
                found,
            )),
            Err(error) => Err(error.into()),
        }
    }
}

impl fmt::Display for AppName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.0.as_str())
    }
}

/// An app, as its file states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    source: FlakeRef,
    domain: Option<Domain>,
    inputs: Vec<Input>,
}

/// A topic an app is handed the records of: another app's topic `<app>/<name>`
/// ([`protocol::app::topic`]).
///
/// `Display` writes `<app>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Input {
    app: AppName,
    name: String,
}

impl Input {
    /// Returns the app whose topic it is.
    #[must_use]
    pub fn app(&self) -> &AppName {
        &self.app
    }
}

impl std::str::FromStr for Input {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let refused = || Error::value("an app's topic, `<app>/<name>`", text);
        let (app, name) = text.split_once('/').ok_or_else(refused)?;
        let plain = !name.is_empty() && !name.contains('/');
        let app = AppName::try_from(app.to_owned()).map_err(|_| refused())?;
        if !plain {
            return Err(refused());
        }
        Ok(Input {
            app,
            name: name.to_owned(),
        })
    }
}

impl fmt::Display for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.app, self.name)
    }
}

/// A value of an app's file: a string, or a list of strings.
enum Value {
    String(String),
    List(Vec<String>),
}

/// Returns `expr` as a string literal with no interpolation.
fn literal(expr: Option<ast::Expr>) -> Option<String> {
    let Some(ast::Expr::Str(value)) = expr else {
        return None;
    };
    match value.normalized_parts().as_slice() {
        [InterpolPart::Literal(value)] => Some(value.clone()),
        _ => None,
    }
}

impl App {
    /// Returns the flake reference of the app's repository.
    #[must_use]
    pub fn source(&self) -> &FlakeRef {
        &self.source
    }

    /// Returns the one name the app is served at, when it states one.
    #[must_use]
    pub fn domain(&self) -> Option<&Domain> {
        self.domain.as_ref()
    }

    /// Returns the topics the app is handed the records of; none when its file states none.
    #[must_use]
    pub fn inputs(&self) -> &[Input] {
        &self.inputs
    }

    /// Reads `text`, the file of `name`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the text is not a plain attribute set of a string `source`, at
    /// most a string `domain` and a list of strings `inputs`, naming the file, and
    /// [`Error::Value`] for a domain that is no domain or an input that is no app's topic.
    fn parse(name: &AppName, text: &str) -> Result<App> {
        let path = name.path();
        let shape = || {
            Error::declared_with_help(
                format!("invalid app `{}`", path.display()),
                "write `{ source = \"<flake reference>\"; domain = \"<domain>\"; inputs = [ \
                 \"<app>/<topic>\" ]; }`, `domain` and `inputs` optional",
            )
        };
        let root = rnix::Root::parse(text).ok().map_err(|_| shape())?;
        let Some(ast::Expr::AttrSet(set)) = root.expr() else {
            return Err(shape());
        };
        if set.rec_token().is_some() || set.inherits().next().is_some() {
            return Err(shape());
        }
        let mut values = BTreeMap::new();
        for entry in set.attrpath_values() {
            let mut attrs = entry.attrpath().ok_or_else(shape)?.attrs();
            let (Some(ast::Attr::Ident(key)), None) = (attrs.next(), attrs.next()) else {
                return Err(shape());
            };
            let key = key.ident_token().ok_or_else(shape)?.text().to_owned();
            let value = match entry.value() {
                Some(ast::Expr::List(list)) => {
                    let items = list.items().map(|item| literal(Some(item)));
                    Value::List(items.collect::<Option<_>>().ok_or_else(shape)?)
                }
                value => Value::String(literal(value).ok_or_else(shape)?),
            };
            if values.insert(key, value).is_some() {
                return Err(shape());
            }
        }
        let string = |value: Option<Value>| match value {
            Some(Value::String(value)) => Ok(Some(value)),
            Some(Value::List(_)) => Err(shape()),
            None => Ok(None),
        };
        let source = string(values.remove("source"))?.ok_or_else(shape)?;
        let domain = string(values.remove("domain"))?;
        let inputs = match values.remove("inputs") {
            Some(Value::List(inputs)) => inputs,
            Some(Value::String(_)) => return Err(shape()),
            None => Vec::new(),
        };
        if !values.is_empty() {
            return Err(shape());
        }
        let domain = domain
            .map(|domain| domain.parse::<Domain>())
            .transpose()
            .map_err(|found| Error::value("a domain", found))?;
        let inputs = inputs
            .iter()
            .map(|input| input.parse())
            .collect::<Result<Vec<Input>>>()?;
        Ok(App {
            source: FlakeRef::from(source),
            domain,
            inputs,
        })
    }
}

/// Reads the apps of `apps/` in `directory`, the locket's directory: each regular file
/// `<app>.nix`, by name. A directory without `apps/` has none.
///
/// # Errors
///
/// [`Error::Declared`] for an entry of `apps/` other than an app's file, naming it, and what
/// [`App::parse`] returns.
pub(crate) fn apps(directory: &FileSystemObject) -> Result<BTreeMap<AppName, App>> {
    let Some(FileSystemObject::Directory(entries)) = tree::within(directory, Path::new(APPS))
    else {
        return Ok(BTreeMap::new());
    };
    let mut apps = BTreeMap::new();
    for (file, object) in entries {
        let path = Path::new(APPS).join(file);
        let stem = path
            .extension()
            .filter(|extension| *extension == NIX)
            .and_then(|_| path.file_stem()?.to_str());
        let (Some(stem), FileSystemObject::Regular { contents, .. }) = (stem, object) else {
            return Err(Error::declared_with_help(
                format!("invalid entry `{}`", path.display()),
                "`apps/` holds one file per app, `apps/<app>.nix`",
            ));
        };
        let name = AppName::try_from(stem.to_owned())?;
        let text = std::str::from_utf8(contents)
            .map_err(|_| Error::declared(format!("invalid app `{}`: not UTF-8", path.display())))?;
        let app = App::parse(&name, text)?;
        apps.insert(name, app);
    }
    Ok(apps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<App> {
        App::parse(
            &AppName::try_from(String::from("site")).expect("a name"),
            text,
        )
    }

    // An app's file is a plain attribute set: the string `source`, the string `domain` where the
    // app is served at one, and the list `inputs` of the topics it is handed; any other shape is
    // refused naming the file, and an input that is no app's topic naming the input.
    #[test]
    fn an_app_is_a_plain_set_of_source_and_domain() {
        let app = parse(
            "# The site.\n{\n  source = \"github:o/site\";\n  domain = \"example.org\";\n}\n",
        )
        .expect("an app");
        assert_eq!(app.source().to_string(), "github:o/site");
        assert_eq!(app.domain().map(Domain::as_str), Some("example.org"));
        let app = parse("{ source = \"github:o/site\"; }").expect("an app without a domain");
        assert_eq!(app.domain(), None);
        assert_eq!(app.inputs(), []);
        let app =
            parse("{ source = \"github:o/site\"; inputs = [ \"feed/items\" \"mail/sent\" ]; }")
                .expect("an app with inputs");
        let inputs: Vec<String> = app.inputs().iter().map(ToString::to_string).collect();
        assert_eq!(inputs, ["feed/items", "mail/sent"]);
        assert_eq!(app.inputs()[0].app().as_str(), "feed");
        for refused in [
            "{ }",
            "{ domain = \"example.org\"; }",
            "{ source = \"github:o/site\"; port = \"80\"; }",
            "rec { source = \"github:o/site\"; }",
            "{ source = \"github:o/${x}\"; }",
            "{ source.url = \"github:o/site\"; }",
            "{ source = \"a\"; source = \"b\"; }",
            "{ inputs, ... }: { source = \"github:o/site\"; }",
            "let s = \"github:o/site\"; in { source = s; }",
            "{ source = ",
            "{ source = [ \"github:o/site\" ]; }",
            "{ source = \"github:o/site\"; inputs = \"feed/items\"; }",
            "{ source = \"github:o/site\"; inputs = [ feed ]; }",
        ] {
            let error = parse(refused).expect_err(refused);
            assert!(matches!(error, Error::Declared { .. }), "{refused}");
            assert!(error.help().is_some(), "{refused}");
        }
        let error = parse("{ source = \"github:o/site\"; domain = \"not a domain\"; }")
            .expect_err("no domain");
        assert!(
            matches!(
                &error,
                Error::Value {
                    expected: "a domain",
                    ..
                }
            ),
            "{error:?}"
        );
        for input in ["items", "feed/", "Feed/items", "feed/a/b", "/items"] {
            let text = format!("{{ source = \"github:o/site\"; inputs = [ \"{input}\" ]; }}");
            let error = parse(&text).expect_err(input);
            assert!(
                matches!(
                    &error,
                    Error::Value {
                        expected: "an app's topic, `<app>/<name>`",
                        found,
                    } if found == input
                ),
                "{error:?}"
            );
        }
    }
}
