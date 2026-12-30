//! What the providers of a locket share.
//!
//! A provider makes the resources of a vendor the declared ones. It is a function of what is
//! declared and of the answers of the vendor so far, and [`run`] returns its next request. Each
//! answer runs it again from the beginning, so it has no state and is written without one.
//!
//! The target of a request is the name of an account and a path, such as `api/zones?page=2`.

use std::{collections::BTreeMap, str::FromStr as _};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

pub use wit::locket::provider::{declared::Declared, provided::Provided};

/// The types and functions of `wit/provider.wit`.
#[expect(clippy::same_length_and_capacity, missing_docs, reason = "wit-bindgen generates the code")]
pub mod wit {
    wit_bindgen::generate!({
        path: ["../../wit/log.wit", "../../wit/events.wit", "../../wit/provider.wit"],
        inline: "
            package locket:provider-imports;
            world imports {
                import locket:log/blob@0.7.0;
                import locket:provider/answer@1.0.0;
                import locket:provider/declared@1.0.0;
                import locket:provider/provided@1.0.0;
                import locket:events/request@1.0.0;
            }
        ",
        generate_all,
        generate_unused_types: true,
        additional_derives: [Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize],
    });
}

#[cfg(not(target_family = "wasm"))]
impl locket_core::Record for Declared {
    const TYPE: &'static str = "declared@1";
}

#[cfg(not(target_family = "wasm"))]
impl locket_core::Record for Provided {
    const TYPE: &'static str = "provided@1";
}

/// A request of a provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The place of the request in the order of all, which is its id.
    pub number: usize,
    /// The method, such as `POST`.
    pub method: &'static str,
    /// The name of the account and the path.
    pub target: String,
    /// The body, or null.
    pub body: Value,
}

/// Why a provider does not continue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A request has no answer yet.
    Running,
    /// Something that the log contains is not known.
    Waiting,
    /// The resources can't be made the declared ones, for this reason.
    Failed(String),
}

/// A resource that exists.
#[derive(Clone, Debug, Default)]
pub struct Resource {
    /// Where it is changed and deleted.
    pub target: String,
    /// Its fields, of which a provider knows some.
    pub fields: Value,
}

/// The resources of a kind that exist, by their names.
#[derive(Clone, Debug)]
pub struct Kind {
    /// The name of the kind, such as `repository`.
    pub name: &'static str,
    /// The resources.
    pub present: BTreeMap<String, Resource>,
}

/// A vendor, whose present resources the answers contain.
#[derive(Debug)]
pub struct Vendor {
    /// Returns the target of a `POST` that waits for the end of a change, if it has not ended.
    pub unfinished: fn(&Value) -> Option<String>,
    declared: Declared,
    answers: BTreeMap<usize, (u16, Value)>,
    asked: usize,
    request: Option<Request>,
    lines: Vec<String>,
}

/// Runs a provider with the status and the body of each answer, by the number of its request.
/// Returns its progress and its next request.
#[must_use]
pub fn run<D: DeserializeOwned>(
    provide: fn(&D, &mut Vendor) -> Result<(), Stop>,
    declared: Declared,
    answers: BTreeMap<usize, (u16, Value)>,
) -> (Provided, Option<Request>) {
    // r[provider.schema]
    let resources = Value::from_str(&declared.resources)
        .map_err(|error| error.to_string())
        .and_then(|it| serde_path_to_error::deserialize(it).map_err(|error| error.to_string()));
    let (unfinished, asked, request, lines) = ((|_: &_| None) as _, 0, None, Vec::new());
    let mut vendor = Vendor { unfinished, declared, answers, asked, request, lines };
    let result = resources.map_err(Stop::Failed);
    let result = result.and_then(|resources| provide(&resources, &mut vendor));
    let has_ended = result != Err(Stop::Running);
    let error = if let Err(Stop::Failed(reason)) = result { Some(reason) } else { None };
    (Provided { lines: vendor.lines, has_ended, error }, vendor.request)
}

impl Vendor {
    /// Returns the hosts that have ever been connected.
    ///
    /// # Errors
    ///
    /// Returns [`Stop::Waiting`] while they are not known.
    pub fn hosts(&self) -> Result<&[String], Stop> {
        self.declared.hosts.as_deref().ok_or(Stop::Waiting)
    }

    /// Returns the DNS records of the apps and modules.
    ///
    /// # Errors
    ///
    /// Returns [`Stop::Waiting`] while they are not known.
    pub fn records(&self) -> Result<Vec<Value>, Stop> {
        let records = self.declared.records.as_ref().ok_or(Stop::Waiting)?;
        serde_json::from_str(records).map_err(|error| Stop::Failed(error.to_string()))
    }

    /// Returns whether the resource `id` may be deleted.
    #[must_use]
    pub fn may_delete(&self, id: &str) -> bool {
        self.declared.deletes.iter().any(|it| it == id)
    }

    /// Returns the body of the answer to a request, or notes the request if it has none. That of a
    /// resource that does not exist is null, and that of one that has moved is the redirect.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no answer, or if the vendor returns one.
    pub fn send(&mut self, method: &'static str, target: &str, body: Value) -> Result<Value, Stop> {
        let (number, target) = (self.asked, target.to_owned());
        self.asked += 1;
        match self.answers.remove(&number) {
            None => {
                self.request = Some(Request { number, method, target, body });
                Err(Stop::Running)
            }
            Some((404, _)) if matches!(method, "GET" | "DELETE") => Ok(Value::Null),
            Some((301, body)) if method == "GET" => Ok(body),
            Some((200..=299, body)) if body["error"].is_null() => match (self.unfinished)(&body) {
                Some(target) => self.send("POST", &target, Value::Null),
                None => Ok(body),
            },
            Some((status, body)) => {
                Err(Stop::Failed(format!("{method} {target}: status {status}: {body}")))
            }
        }
    }

    /// Returns the resource at `target`, or null if there is none.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`send`](Self::send).
    pub fn get(&mut self, target: &str) -> Result<Value, Stop> {
        self.send("GET", target, Value::Null)
    }

    /// Returns the items of all pages of a list, which are at the JSON pointer `at` of a page, or
    /// there by zone and kind.
    ///
    /// The next page has the `nextPageToken`, or the next number if this one has as many items as
    /// the end of `target` asks for with `per_page`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`send`](Self::send), and one if the answer is not a complete list.
    // r[provider.complete]
    pub fn list(&mut self, target: &str, at: &str) -> Result<Vec<Value>, Stop> {
        let (mut items, mut page) = (Vec::new(), target.to_owned());
        for number in 2.. {
            let mut body = self.get(&page)?;
            let before = items.len();
            let mut is_complete = has_all(&body);
            match body.pointer_mut(at).map(Value::take) {
                Some(Value::Array(all)) => items.extend(all),
                Some(Value::Object(places)) => {
                    is_complete &= places.values().all(|it| it.is_object() && has_all(it));
                    let lists = places.values().filter_map(Value::as_object).flatten();
                    items.extend(lists.filter_map(|(_, it)| it.as_array()).flatten().cloned());
                }
                // Google leaves out a list without items.
                None => {
                    let kind = body["kind"].as_str().unwrap_or_default();
                    is_complete &= kind.ends_with("List") || kind.ends_with("#buckets");
                }
                Some(_) => is_complete = false,
            }
            if !is_complete {
                return Err(Stop::Failed(format!("GET {page}: the list is not complete: {body}")));
            }
            page = if let Some(token) = body["nextPageToken"].as_str() {
                format!("{target}&pageToken={}", token.replace('+', "%2B"))
            } else if target.ends_with(&format!("per_page={}", items.len() - before)) {
                format!("{target}&page={number}")
            } else {
                break;
            };
        }
        Ok(items)
    }

    // r[provider.diff]
    /// Notes a line, and sends a request that changes something.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`send`](Self::send).
    pub fn change(
        &mut self,
        line: String,
        (method, target, body): (&'static str, &str, Value),
    ) -> Result<Value, Stop> {
        self.note(line);
        self.send(method, target, body)
    }

    // r[provider.repeat]
    /// Notes the fields of the resource `id` that differ from the declared ones, and returns them.
    pub fn compare(&mut self, id: &str, present: &Value, declared: &Value) -> Map<String, Value> {
        let fields = declared.as_object().into_iter().flatten();
        let changed = fields.filter(|(name, it)| !contains(&present[name], it));
        let changed: Map<_, _> = changed.map(|(name, it)| (name.clone(), it.clone())).collect();
        let values = changed.iter().map(|(name, it)| format!("{name} {} -> {it}", present[name]));
        let values = values.collect::<Vec<_>>().join(", ");
        if !values.is_empty() {
            self.note(format!("~ {id}  {values}"));
        }
        changed
    }

    /// Notes a line, which says what changes or what remains.
    pub fn note(&mut self, line: String) {
        self.lines.push(line);
    }

    /// Changes the fields of the resource `id` that differ from the declared ones. `request` returns
    /// the request for these fields.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`send`](Self::send).
    pub fn update(
        &mut self,
        id: &str,
        present: &Value,
        declared: &Value,
        request: impl FnOnce(Value) -> (&'static str, String, Value),
    ) -> Result<(), Stop> {
        let changed = self.compare(id, present, declared);
        if changed.is_empty() {
            return Ok(());
        }
        let (method, target, body) = request(changed.into());
        self.send(method, &target, body).map(drop)
    }

    /// Makes a resource the declared one. If it does not exist, `method` makes it at `target`.
    ///
    /// `PUT` also changes it, with all fields.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`send`](Self::send).
    pub fn make(
        &mut self,
        kind: &Kind,
        name: &str,
        declared: &Value,
        (method, target): (&'static str, &str),
    ) -> Result<(), Stop> {
        let id = format!("{}/{name}", kind.name);
        let Some(present) = kind.present.get(name) else {
            return self.change(added(&id, declared), (method, target, declared.clone())).map(drop);
        };
        self.update(&id, &present.fields, declared, |changed| match method {
            "PUT" => (method, target.to_owned(), declared.clone()),
            _ => ("PATCH", present.target.clone(), changed),
        })
    }

    // r[provider.deleted]
    /// Deletes the resources that are not declared.
    ///
    /// Those that are kept remain unless their names are in the deletes.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`send`](Self::send).
    pub fn delete_others(
        &mut self,
        kind: &Kind,
        is_kept: impl Fn(&str) -> bool,
        is_declared: impl Fn(&str) -> bool,
    ) -> Result<(), Stop> {
        for (name, resource) in kind.present.iter().filter(|(name, _)| !is_declared(name)) {
            let id = format!("{}/{name}", kind.name);
            if is_kept(name) && !self.may_delete(&id) {
                self.note(format!("! {id}  is not declared"));
            } else {
                self.change(format!("- {id}"), ("DELETE", &resource.target, Value::Null))?;
            }
        }
        Ok(())
    }
}

/// The fields that the id of a resource contains.
pub const IDENTITY: [&str; 4] = ["name", "type", "content", "data"];

// r[provider.diff]
/// Returns the line for a new resource with these fields, without those that an id contains.
#[must_use]
pub fn added(id: &str, fields: &Value) -> String {
    let fields =
        fields.as_object().into_iter().flatten().filter(|(name, _)| !IDENTITY.contains(&&***name));
    let fields = fields.map(|(name, it)| format!("{name} {it}")).collect::<Vec<_>>().join(", ");
    format!("+ {id}  {fields}").trim_end().to_owned()
}

/// Returns whether an answer, or the part of it for one place, contains all that exists. Google also
/// warns that a place has no results.
fn has_all(answer: &Value) -> bool {
    let is_empty = |name| answer[name].as_array().is_none_or(Vec::is_empty);
    let code = &answer["warning"]["code"];
    is_empty("unreachables") && (code.is_null() || code == "NO_RESULTS_ON_PAGE")
}

/// Returns whether `present` has the fields of `declared`. The order of a list does not matter, and
/// an empty text can be absent.
#[must_use]
pub fn contains(present: &Value, declared: &Value) -> bool {
    match (present, declared) {
        (_, Value::Object(all)) => all.iter().all(|(name, it)| contains(&present[name], it)),
        (Value::Array(now), Value::Array(all)) => {
            now.len() == all.len() && all.iter().all(|it| now.iter().any(|now| contains(now, it)))
        }
        (Value::Null, Value::String(text)) => text.is_empty(),
        _ => present == declared,
    }
}

/// Runs the provider `name` with all answers, and sends its next request to the account with the
/// name that `send` receives.
#[cfg(target_family = "wasm")]
pub async fn step<D: DeserializeOwned>(
    name: &str,
    provide: fn(&D, &mut Vendor) -> Result<(), Stop>,
    send: impl FnOnce(&str, &str, &wit::locket::events::request::Request),
) {
    use wit::locket::{events::request, log::blob, provider};

    let Some(declared) = provider::declared::read(name) else { return };
    let mut answers = BTreeMap::new();
    for (id, answer) in provider::answer::list(name) {
        let number = id.rsplit('/').next().and_then(|it| it.parse().ok());
        let text = blob::load(&answer.body, 0).collect().await;
        let body =
            serde_json::from_slice(&text).unwrap_or_else(|_| String::from_utf8_lossy(&text).into());
        answers.extend(number.map(|it| (it, (answer.status, body))));
    }
    let (provided, request) = run(provide, declared, answers);
    provider::provided::publish(name, Some(&provided));
    let Some(Request { number, method, target, body }) = request else { return };
    let (mut writer, contents) = wit::wit_stream::new();
    let text = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
    wit_bindgen::spawn_local(async move { drop(writer.write_all(text).await) });
    let body = blob::store(contents).await;
    let (account, path) = target.split_at(target.find('/').unwrap_or(target.len()));
    let headers = [("content-type", "application/json"), ("user-agent", "locket")];
    let headers = headers.map(|(name, it)| (name.to_owned(), it.to_owned())).into();
    let request = request::Request { method: method.into(), path: path.into(), headers, body };
    send(account, &number.to_string(), &request);
}

/// Exports the function of a provider as the component of the world in `wit/`, which has these
/// accounts.
#[macro_export]
macro_rules! component {
    ($provide:path, $($account:ident),+) => {
        #[cfg(target_family = "wasm")]
        #[expect(unsafe_code, reason = "wit-bindgen exports the functions of the component")]
        mod component {
            wit_bindgen::generate!({
                with: {
                    "locket:events/answer@1.0.0": locket_provider::wit::locket::events::answer,
                    "locket:events/request@1.0.0": locket_provider::wit::locket::events::request,
                    "locket:log/blob@0.7.0": locket_provider::wit::locket::log::blob,
                    "locket:provider/answer@1.0.0": locket_provider::wit::locket::provider::answer,
                    "locket:provider/declared@1.0.0": locket_provider::wit::locket::provider::declared,
                    "locket:provider/provided@1.0.0": locket_provider::wit::locket::provider::provided,
                },
                generate_all,
            });

            use exports::locket::{events::on_answer, provider::on_declared};

            struct Component;

            export!(Component);

            impl on_declared::Guest for Component {
                async fn handle(event: on_declared::Meta, _: Option<on_declared::Declared>) {
                    step(&event.id).await;
                }
            }

            impl on_answer::Guest for Component {
                async fn handle(event: on_answer::Meta, _: Option<on_answer::Answer>) {
                    step(event.id.split('/').next().unwrap_or_default()).await;
                }
            }

            async fn step(name: &str) {
                $crate::step(name, $provide, |account, id, request| match account {
                    $(stringify!($account) => $account::send(id, request),)+
                    _ => panic!("there is no account `{account}`"),
                }).await;
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Lists `target` at a vendor whose pages are `pages`, by their targets. Returns the items or
    /// the error.
    fn list(target: &'static str, pages: &[(&str, Value)]) -> Result<Vec<Value>, String> {
        let provide = |target: &String, vendor: &mut Vendor| {
            let items = vendor.list(target, "/items")?;
            Err(Stop::Failed(Value::from(items).to_string()))
        };
        let resources = json!(target).to_string();
        let declared = Declared { resources, deletes: Vec::new(), hosts: None, records: None };
        let mut answers = BTreeMap::new();
        loop {
            let (provided, request) = run(provide, declared.clone(), answers.clone());
            let Some(Request { number, target, .. }) = request else {
                let result = provided.error.unwrap();
                return serde_json::from_str(&result).map_err(|_| result);
            };
            let page = pages.iter().find(|(page, _)| *page == target);
            answers.insert(number, page.map_or((404, Value::Null), |page| (200, page.1.clone())));
        }
    }

    #[test]
    fn a_list_has_the_items_of_all_pages() {
        // https://docs.github.com/en/rest/using-the-rest-api/using-pagination-in-the-rest-api
        let numbered = [
            ("api/a?per_page=2", json!({ "items": [1, 2] })),
            ("api/a?per_page=2&page=2", json!({ "items": [3, 4] })),
            ("api/a?per_page=2&page=3", json!({ "items": [] })),
        ];
        assert_eq!(list("api/a?per_page=2", &numbered).unwrap(), [1, 2, 3, 4]);
        // https://docs.cloud.google.com/compute/docs/reference/rest/v1/disks/aggregatedList
        let zones =
            json!({ "a": { "disks": [1] }, "b": { "warning": { "code": "NO_RESULTS_ON_PAGE" } } });
        let by_token = [
            ("api/a?x=1", json!({ "items": zones, "nextPageToken": "a+b" })),
            ("api/a?x=1&pageToken=a%2Bb", json!({ "items": { "b": { "disks": [2] } } })),
        ];
        assert_eq!(list("api/a?x=1", &by_token).unwrap(), [1, 2]);
    }

    // r[provider.complete]
    #[test]
    fn a_list_that_is_not_complete_is_an_error() {
        let empty = json!({ "kind": "compute#firewallList" });
        assert_eq!(list("api/a", &[("api/a", empty)]).unwrap(), [0; 0]);
        let unreachable = json!({ "warning": { "code": "UNREACHABLE" } });
        for page in [
            json!({ "message": "Moved Permanently", "url": "https://example.org" }),
            json!({ "items": null }),
            json!({ "items": { "message": "Moved Permanently" } }),
            json!({ "items": { "a": unreachable } }),
            json!({ "items": [1], "warning": { "code": "PARTIAL_SUCCESS" } }),
            json!({ "items": {}, "unreachables": ["regions/a"] }),
        ] {
            let error = list("api/a", &[("api/a", page)]).unwrap_err();
            assert!(error.starts_with("GET api/a: the list is not complete"), "{error}");
        }
        assert!(list("api/a", &[]).unwrap_err().contains("not complete"));
    }

    #[test]
    fn a_resource_can_have_more_fields_and_another_order() {
        let present = json!({ "a": [{ "b": 1, "c": 2 }, { "b": 3 }], "d": null });
        assert!(contains(&present, &json!({ "a": [{ "b": 3 }, { "b": 1 }], "d": "" })));
        assert!(!contains(&present, &json!({ "a": [{ "b": 3 }] })));
        assert!(!contains(&Value::Null, &json!({ "a": 1 })));
    }
}
