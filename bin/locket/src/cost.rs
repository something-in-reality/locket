//! `locket cost`: what each Google Cloud project a locket uses is charged, from its billing
//! account's cost export ([`provision::google_cloud::cost`]). It reads the locket's file, `accounts/` and the
//! provider's token alone, and prints under each project's heading, `google-cloud · <project>`,
//! one line per invoice month, or that the project names no export; with several projects read,
//! a `total` heading with each month's total across them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

use anstream::print;
use anyhow::{Context as _, Result, anyhow};
use declaration::google_cloud::Project;
use declaration::{GOOGLE_CLOUD, Machine};
use identity::{Name, Root, Seed};
use provision::engine::Provider as _;
use provision::google_cloud::{Cost, GoogleCloud};
use provision::{Failure, engine};

use crate::settings::{self, Settings};
use deploy::render::Heading;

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
    let costs = costs(&infrastructure, &root, file)
        .await
        .with_context(|| format!("failed to read the cost in `{}`", infrastructure.display()))?;
    let (text, failures) = report(&costs);
    print!("{text}");
    for failure in &failures {
        deploy::render::failed("", failure);
    }
    Ok(match failures.is_empty() {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    })
}

/// Returns the cost of each Google Cloud project `accounts/` declares in `infrastructure` that
/// a host of the locket's file `file` runs in or whose file names its billing export, read with
/// the provider's token opened under `root` ([`provision::google_cloud::cost`]).
///
/// # Errors
///
/// `accounts/`, a project's file or the locket's file failing to read, a host running in an
/// undeclared project, and no project to read.
async fn costs(
    infrastructure: &Path,
    root: &Seed<Root>,
    file: Option<&Path>,
) -> Result<BTreeMap<String, Option<Result<Cost, Failure>>>> {
    let accounts = declaration::accounts(infrastructure)?;
    let projects: BTreeMap<String, Project> = (accounts.files().iter())
        .filter(|((provider, _), _)| provider == GoogleCloud::NAME)
        .map(|((_, project), table)| {
            Ok((
                project.clone(),
                engine::read::<GoogleCloud>(project, table)?,
            ))
        })
        .collect::<Result<_, engine::Error>>()?;
    let hosts = match file {
        Some(file) => declaration::hosts(file)?,
        None => BTreeMap::new(),
    };
    let mut used = BTreeSet::new();
    for (name, host) in &hosts {
        if let Machine::Cloud(cloud) = host.machine() {
            let project = cloud.project();
            if !projects.contains_key(project) {
                return Err(declaration::unknown_project(project, name).into());
            }
            used.insert(project.to_owned());
        }
    }
    let token = || (accounts.token(root, GoogleCloud::NAME)).map_err(|error| format!("{error:#}"));
    let costs = provision::google_cloud::cost(&projects, &used, token).await;
    if costs.is_empty() {
        return Err(deploy::render::Help::new(
            "no Google Cloud project to read",
            format!(
                "run a host in one, or name a project's billing export as \
                 `billing-export = \"<project>.<dataset>\"` in `{}`",
                declaration::account(GOOGLE_CLOUD, "<project>").display()
            ),
        )
        .into());
    }
    Ok(costs)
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
            Heading(format!("{} · {project}", GoogleCloud::NAME))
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
                let file = declaration::account(GOOGLE_CLOUD, project);
                let help = anstyle::Style::new().bold();
                text += &heading;
                text += &format!(
                    "  no billing export\n  {help}help:{help:#} name it as \
                     `billing-export = \"<project>.<dataset>\"` in `{}`\n",
                    file.display()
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
        let failures: Vec<String> = failures.iter().map(deploy::render::rendered).collect();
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

    // `cost` reads each Google Cloud project a host of the locket runs in and each whose file
    // names its billing export: one that names its export with the provider's token, which a
    // missing token fails, and one that names none not at all. A host in an undeclared project,
    // or no project to read, is refused with what to write.
    #[tokio::test(flavor = "multi_thread")]
    async fn cost_reads_the_lockets_projects_and_those_naming_an_export() {
        let dir = tempfile::tempdir().expect("a directory");
        let infrastructure = dir.path();
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(infrastructure.join("root.seed"), hex).expect("the known-answer seed");
        let root = Seed::read(infrastructure.join("root.seed")).expect("the seed");
        let file = infrastructure.join("chain/dev.toml");
        let locket = |hosts: &str| {
            let manifest = format!(
                "[locket]\nnixpkgs = \"github:NixOS/nixpkgs/nixos-unstable\"\n\
                 state-version = {{ nixos = \"26.11\" }}\n[roles]\nstore = [\"home\"]\n\
                 [hosts.home]\nsystem = \"x86_64-linux\"\n{hosts}"
            );
            fs_err::create_dir_all(infrastructure.join("chain")).expect("chain/");
            fs_err::write(&file, manifest).expect("the locket's file");
        };
        let refusal = async |file: &Path| {
            let refused = costs(infrastructure, &root, Some(file)).await;
            deploy::render::rendered(&refused.expect_err("a refusal"))
        };
        locket("");
        let mut refusals = vec![refusal(&file).await];
        locket(
            "[hosts.web]\nsystem = { project = \"plain\", zone = \"us-central1-a\", \
             machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n",
        );
        refusals.push(refusal(&file).await);
        expect![[r#"
            no Google Cloud project to read
            help: run a host in one, or name a project's billing export as `billing-export = "<project>.<dataset>"` in `accounts/google-cloud/<project>.toml`
            unknown project `plain` of host `web`
            help: declare it as `accounts/google-cloud/plain.toml`"#]].assert_eq(&refusals.join("\n"));
        let projects = infrastructure.join("accounts/google-cloud");
        fs_err::create_dir_all(&projects).expect("the provider's directory");
        fs_err::write(projects.join("plain.toml"), "number = 2\n").expect("a project");
        fs_err::write(projects.join("unused.toml"), "number = 3\n").expect("a project");
        fs_err::write(
            projects.join("billed.toml"),
            "number = 1\nbilling-export = \"billed.billing\"\n",
        )
        .expect("a project");
        let costs = costs(infrastructure, &root, Some(&file))
            .await
            .expect("the projects");
        let read: Vec<(&str, Option<&str>)> = (costs.iter())
            .map(|(project, cost)| {
                let why = cost
                    .as_ref()
                    .and_then(|cost| cost.as_ref().err().map(Failure::message));
                (project.as_str(), why)
            })
            .collect();
        expect![[r#"
            [
                (
                    "billed",
                    Some(
                        "secret `accounts/google-cloud/token.secret` not found; seal it with `locket seal accounts/google-cloud/token.secret`",
                    ),
                ),
                (
                    "plain",
                    None,
                ),
            ]
        "#]].assert_debug_eq(&read);
    }
}
