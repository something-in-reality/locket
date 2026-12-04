//! [`Project`]: a project's file, `accounts/google-cloud/<project>.toml`.

use std::fmt;
use std::str::FromStr;

use serde::Deserialize;

use super::table::Invalid;

/// A project's file, `accounts/google-cloud/<project>.toml`: the project's number and, when its
/// cost is read, its billing account's cost export. A project declares nothing else of its own:
/// what the locket requires declares its objects.
///
/// # Examples
///
/// ```
/// use accounts::google_cloud::Project;
///
/// let project: Project = toml::from_str(r#"
///     number = 655223258506
///     billing-export = "acme-infra.billing"
/// "#)?;
/// assert_eq!(project.billing_export.map(|export| export.dataset), Some("billing".to_owned()));
/// # Ok::<(), toml::de::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// The project's number, which Google names it by beside its id: the audience of a host's
    /// tokens and the principal a bucket grants its role name it.
    pub number: u64,
    /// `billing-export`: the BigQuery dataset its billing account exports detailed usage cost
    /// to.
    #[serde(default, rename = "billing-export")]
    pub billing_export: Option<Dataset>,
}

/// The BigQuery dataset a billing account exports its cost to, `<project>.<dataset>`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Dataset {
    /// The project that holds the dataset, in which a query of it runs.
    pub project: String,
    /// The dataset's name.
    pub dataset: String,
}

impl FromStr for Dataset {
    type Err = Invalid;

    /// Reads `<project>.<dataset>`: a project's id, which may hold a dot of its domain, and the
    /// dataset's name, which holds none.
    fn from_str(text: &str) -> Result<Dataset, Invalid> {
        match text.rsplit_once('.') {
            Some((project, dataset)) if !project.is_empty() && !dataset.is_empty() => Ok(Dataset {
                project: project.to_owned(),
                dataset: dataset.to_owned(),
            }),
            _ => Err(Invalid {
                what: "billing export",
                expected: "`<project>.<dataset>`",
                value: text.to_owned(),
            }),
        }
    }
}

impl TryFrom<String> for Dataset {
    type Error = Invalid;

    fn try_from(text: String) -> Result<Dataset, Invalid> {
        text.parse()
    }
}

impl fmt::Display for Dataset {
    /// Writes `<project>.<dataset>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.project, self.dataset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A billing export is `<project>.<dataset>`, the project's id holding any dots of its domain.
    #[test]
    fn an_export_reads_as_a_project_and_a_dataset() {
        let export: Dataset = "acme.example:infra.billing".parse().expect("an export");
        assert_eq!(
            (export.project.as_str(), export.dataset.as_str()),
            ("acme.example:infra", "billing")
        );
        assert!("billing".parse::<Dataset>().is_err());
    }
}
