//! `locket cost`: what each Google Cloud project a locket uses is charged, from its billing
//! account's cost export ([`declaration::cost`]). It reads the locket's file, `accounts/` and the
//! provider's token alone, and prints under each project's heading, `google-cloud · <project>`,
//! one line per invoice month, or that the project names no export; with several projects read,
//! a `total` heading with each month's total across them.

use std::collections::BTreeMap;
use std::process::ExitCode;

use anstream::print;
use anyhow::{Context as _, Result, anyhow};
use identity::Name;
use provision::google_cloud::Cost;
use provision::{ACCOUNTS, Failure, Provider};

use crate::layout::Heading;
use crate::settings::{self, Settings};

/// Prints the cost of each Google Cloud project locket `locket`, or the only one, uses, and of
/// each whose file names its billing export, in the directory `settings` finds; a project whose
/// read fails is reported after the rest prints. Returns a failure when one does.
///
/// # Errors
///
/// The directory, the locket's file, the key or `accounts/` failing to read, a host running in
/// an undeclared project, and no project to read.
pub(crate) async fn run(settings: &Settings, locket: Option<&Name>) -> Result<ExitCode> {
    let infrastructure = settings.top()?;
    let declared = settings.declared(&infrastructure, locket)?;
    let root = settings::root()?;
    let file = declared.as_ref().map(|(_, file)| file.as_path());
    let costs = declaration::cost(&infrastructure, &root, file)
        .await
        .with_context(|| format!("failed to read the cost in `{}`", infrastructure.display()))?;
    let (text, failures) = report(&costs);
    print!("{text}");
    for failure in &failures {
        crate::failed("", failure);
    }
    Ok(match failures.is_empty() {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    })
}

/// Returns what `cost` prints of `costs`, by project, and the failure of each read that failed:
/// each project's heading, then its months, or that it names no billing export with the help
/// that names it; then, with several projects read, each month's total across them.
fn report(costs: &BTreeMap<String, Option<Result<Cost, Failure>>>) -> (String, Vec<anyhow::Error>) {
    let mut text = String::new();
    let mut failures = Vec::new();
    let mut read = Vec::new();
    let indented =
        |lines: String| -> String { lines.lines().map(|line| format!("  {line}\n")).collect() };
    for (project, cost) in costs {
        let heading = format!(
            "{}\n",
            Heading(format!("{} · {project}", Provider::GoogleCloud))
        );
        match cost {
            Some(Ok(cost)) => {
                text += &heading;
                text += &indented(cost.to_string());
                read.push(cost);
            }
            Some(Err(failure)) => failures.push(
                anyhow!(failure.clone())
                    .context(format!("failed to read the cost of project `{project}`")),
            ),
            None => {
                let file = format!("{ACCOUNTS}/{}/{project}.toml", Provider::GoogleCloud);
                let help = anstyle::Style::new().bold();
                text += &heading;
                text += &format!(
                    "  no billing export\n  {help}help:{help:#} name it as \
                     `billing-export = \"<project>.<dataset>\"` in `{file}`\n"
                );
            }
        }
    }
    if read.len() > 1 {
        text += &format!("{}\n", Heading("total"));
        text += &indented(read.into_iter().sum::<Cost>().to_string());
    }
    (text, failures)
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // A project that names no export is a line with the help that names it; a read that failed
    // is its failure, after the rest.
    #[test]
    fn a_project_without_an_export_says_so_and_a_failed_read_fails() {
        let costs = BTreeMap::from([
            (String::from("plain"), None),
            (
                String::from("billed"),
                Some(Err(Failure::Refused(String::from("403: Access Denied")))),
            ),
        ]);
        let (text, failures) = report(&costs);
        let failures: Vec<String> = failures.iter().map(crate::rendered).collect();
        expect![[r#"
            google-cloud · plain
              no billing export
              help: name it as `billing-export = "<project>.<dataset>"` in `accounts/google-cloud/plain.toml`
            ---
            failed to read the cost of project `billed`

            Caused by:
                refused: 403: Access Denied"#]]
        .assert_eq(&format!(
            "{}---\n{}",
            anstream::adapter::strip_str(&text),
            failures.join("\n")
        ));
    }
}
