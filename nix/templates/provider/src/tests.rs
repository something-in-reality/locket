use std::cell::RefCell;
use std::rc::Rc;

use bytes::Bytes;
use controller::test::settle;
use http::{Request, Response};
use locket::schema::resource::Stage;

use super::*;

const MARK: &str = "locket mark";

/// A desk in the account: the text of each sheet, and its owner.
type Sheets = Rc<RefCell<BTreeMap<String, (String, String)>>>;

/// Returns a desk with `sheets`, and the place that it is to the provider: a client that Paper's part is
/// played to by a function.
fn desk(sheets: &[(&str, &str, &str)]) -> (Sheets, Place) {
    let sheets = sheets.iter().map(|(name, text, owner)| {
        let sheet = ((*text).to_owned(), (*owner).to_owned());
        ((*name).to_owned(), sheet)
    });
    let desk = Sheets::new(RefCell::new(sheets.collect()));
    let has = Rc::clone(&desk);
    let answer = move |request: Request<Bytes>| {
        let mut sheets = has.borrow_mut();
        let name = request.uri().path().rsplit('/').next().unwrap_or_default();
        let name = name.replace("%20", " ");
        match *request.method() {
            Method::PUT => {
                let sheet: Sheet = serde_json::from_slice(request.body()).expect("a sheet");
                drop(sheets.insert(name, (sheet.text, sheet.owner)));
            }
            Method::DELETE => drop(sheets.remove(&name)),
            _ => {}
        }
        let sheets = sheets.iter().map(|(name, (text, owner))| {
            let sheet = json!({ "text": text, "owner": owner });
            (name.clone(), sheet)
        });
        Response::new(Value::Object(sheets.collect()).to_string().into())
    };
    let place = Place {
        client: Client::new("token".to_owned(), reason).answered_by(answer),
        desk: "desk".to_owned(),
        mark: MARK.to_owned(),
    };
    (desk, place)
}

fn wanted(sheets: &[(&str, &str)]) -> Desk {
    let sheets = sheets.iter();
    let sheets = sheets.map(|(name, text)| (format!("sheet {name}"), (*text).to_owned()));
    sheets.collect()
}

fn texts(desk: &Sheets) -> Vec<String> {
    let texts = desk.borrow().clone().into_values();
    texts.map(|(text, _)| text).collect()
}

#[test]
fn a_sheet_is_written_and_one_of_somebody_else_is_left() {
    let (desk, place) = desk(&[("one", "old", MARK), ("theirs", "by hand", "somebody")]);
    let left = settle(&Paper, &place, &wanted(&[("one", "a"), ("two", "b")]), &[]);
    assert_eq!(left.controller, Stage::Settled);
    assert_eq!(texts(&desk), ["a", "by hand", "b"]);

    let left = settle(
        &Paper,
        &place,
        &wanted(&[("one", "a"), ("two", "b"), ("theirs", "c")]),
        &[],
    );
    assert!(matches!(
        left.resources["sheet theirs"],
        Stage::Refused { .. }
    ));
    assert_eq!(texts(&desk), ["a", "by hand", "b"]);
}

#[test]
fn a_sheet_has_any_name() {
    let (desk, place) = desk(&[]);
    let left = settle(&Paper, &place, &wanted(&[("sheet one", "a")]), &[]);
    assert_eq!(left.controller, Stage::Settled);
    assert!(desk.borrow().contains_key("sheet one"));
}

#[test]
fn a_sheet_is_burnt_once_a_deploy_names_it() {
    let (desk, place) = desk(&[("one", "a", MARK)]);
    let left = settle(&Paper, &place, &Desk::new(), &[]);
    assert!(matches!(left.resources["sheet one"], Stage::Refused { .. }));
    assert_eq!(texts(&desk), ["a"]);
    let left = settle(&Paper, &place, &Desk::new(), &["sheet one"]);
    assert_eq!(left.controller, Stage::Settled);
    assert!(texts(&desk).is_empty());
}
