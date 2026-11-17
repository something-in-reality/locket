//! The status app: folds the system topics and serves one HTML page, a table of each host the
//! newest declaration names: the system declared for it or its build's error, the system it runs
//! or its switch's error, when each was recorded, and whether they agree.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::http_into_wasi_response;

wit_bindgen::generate!({
    path: "../../crates/apps/wit",
    world: "belmont:app/imports",
    generate_all,
});

use belmont::cluster::cluster::{
    self, DeclarationRecord, Deploy, DeployRecord, Status, StatusRecord,
};

struct App;

wasip3::http::service::export!(App);

impl wasip3::exports::http::handler::Guest for App {
    async fn handle(_request: Request) -> Result<Response, ErrorCode> {
        let declarations = cluster::declarations(0).collect().await;
        let deploys = cluster::deploys(0).collect().await;
        let statuses = cluster::statuses(0).collect().await;
        let page = page(&Cluster::new(declarations, deploys, statuses));
        let mut response = http::Response::new(page);
        response.headers_mut().insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("text/html; charset=utf-8"),
        );
        http_into_wasi_response(response)
    }
}

/// The system topics folded: the newest declaration, and by host id the newest `Deploy` and the
/// newest `Status`.
struct Cluster {
    declaration: Option<DeclarationRecord>,
    deploys: BTreeMap<String, DeployRecord>,
    statuses: BTreeMap<String, StatusRecord>,
}

impl Cluster {
    /// Folds the topics' records. A host's `Deploy`s order by their declaration's offset, then by
    /// their own; its `Status`es, by their author, order by offset.
    fn new(
        declarations: Vec<DeclarationRecord>,
        deploys: Vec<DeployRecord>,
        statuses: Vec<StatusRecord>,
    ) -> Cluster {
        let declaration = declarations.into_iter().max_by_key(|record| record.offset);
        let mut newest_deploys = BTreeMap::<String, DeployRecord>::new();
        for record in deploys {
            let order = (record.payload.declaration, record.offset);
            let held = newest_deploys.get(&record.payload.host);
            if held.is_none_or(|held| (held.payload.declaration, held.offset) < order) {
                newest_deploys.insert(record.payload.host.clone(), record);
            }
        }
        let mut newest_statuses = BTreeMap::<String, StatusRecord>::new();
        for record in statuses {
            let held = newest_statuses.get(&record.author);
            if held.is_none_or(|held| held.offset < record.offset) {
                newest_statuses.insert(record.author.clone(), record);
            }
        }
        Cluster {
            declaration,
            deploys: newest_deploys,
            statuses: newest_statuses,
        }
    }
}

/// Returns the page of `cluster`: plain HTML, one table row per host.
fn page(cluster: &Cluster) -> String {
    let mut page = String::from(
        "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>status</title>\n</head>\n<body>\n<h1>status</h1>\n",
    );
    let Some(declaration) = &cluster.declaration else {
        page.push_str("<p>The log holds no declaration.</p>\n</body>\n</html>\n");
        return page;
    };
    _ = writeln!(
        page,
        "<p>Declaration {} of {}: {}</p>",
        declaration.offset,
        escape(&declaration.time),
        escape(&declaration.payload.source),
    );
    page.push_str("<table>\n<tr><th>host</th><th>declared</th><th>declared at</th><th>running</th><th>running at</th><th>agrees</th></tr>\n");
    for (name, id) in &declaration.payload.topology.hosts {
        let deploy = cluster.deploys.get(id);
        let status = cluster.statuses.get(id);
        let agrees = deploy
            .zip(status)
            .is_some_and(|(deploy, status)| agree(&deploy.payload, &status.payload));
        _ = writeln!(
            page,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(name),
            deploy.map_or_else(|| "none".to_owned(), |deploy| declared(&deploy.payload)),
            deploy.map_or("", |deploy| &deploy.time),
            status.map_or_else(|| "none".to_owned(), |status| running(&status.payload)),
            status.map_or("", |status| &status.time),
            if agrees { "yes" } else { "no" },
        );
    }
    page.push_str("</table>\n</body>\n</html>\n");
    page
}

/// Returns whether a host runs the system declared for it.
fn agree(deploy: &Deploy, status: &Status) -> bool {
    matches!((&deploy.result, &status.result), (Ok((system, _)), Ok(())) if *system == status.system)
}

/// Returns the declared cell: the system, or the build's error.
fn declared(deploy: &Deploy) -> String {
    match &deploy.result {
        Ok((system, _)) => escape(system),
        Err(error) => format!("build failed: {}", escape(error)),
    }
}

/// Returns the running cell: the system, or the switch's error.
fn running(status: &Status) -> String {
    match &status.result {
        Ok(()) => escape(&status.system),
        Err(error) => format!(
            "switch to {} failed: {}",
            escape(&status.system),
            escape(error)
        ),
    }
}

/// Returns `text` with HTML's special characters as entities.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            _ => escaped.push(character),
        }
    }
    escaped
}
