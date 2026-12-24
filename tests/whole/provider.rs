//! What a provider is: its folder, and nothing elsewhere. `tests/guests/paper` is one
//! that is made up.

use std::time::Duration;

use serde_json::{Value, json};
use simulation::providers::Provider as _;

use crate::days::live;
use crate::files::{Files, LAPTOP};
use crate::life::Life;
use crate::stories::{deploys, must};

const GUARANTEE: &str = "a_provider_is_its_folder";

/// The time in which a controller looks for what drifted.
const LOOKS: Duration = Duration::from_secs(16 * 60);

/// Gives the files the resources `sheets` on `desk`.
async fn lay(life: &Life, desk: &str, sheets: Value) {
    let account = json!({ desk: sheets });
    let edit = |files: &mut Files| drop(files.accounts.insert("paper".to_owned(), account));
    life.world.edit(edit).await;
}

/// Returns the text of each sheet on the provider's desk.
fn sheets(life: &Life) -> Value {
    let provider = life.world.stand_ins().paper.lock();
    let sheets = provider.desks["desk"].iter();
    let sheets = sheets.map(|(name, sheet)| (name.clone(), sheet["text"].clone()));
    Value::Object(sheets.collect())
}

fn write(life: &Life, name: &str, sheet: Value) {
    let mut provider = life.world.stand_ins().paper.lock();
    let desk = provider.desks.get_mut("desk").expect("the provider's desk");
    desk.insert(name.to_owned(), sheet);
}

#[test]
fn a_provider_is_its_folder() {
    live(Files::default(), async |life| {
        life.world.deploy_first();
        deploys(life, 0).await?;
        let command = &life.world.command;
        write(
            life,
            "theirs",
            json!({ "text": "by hand", "owner": "somebody" }),
        );

        lay(life, "desk", json!({ "sheet one": "a", "sheet two": "b" })).await;
        let diff = command.diff(LAPTOP).await;
        let shown = diff.out.contains("paper desk") && diff.out.contains("comes with a deploy");
        must(diff.code == 0 && shown, GUARANTEE, diff)?;
        deploys(life, 0).await?;
        let both = json!({ "one": "a", "theirs": "by hand", "two": "b" });
        must(sheets(life) == both, GUARANTEE, sheets(life))?;

        let mark = {
            let provider = life.world.stand_ins().paper.lock();
            provider.desks["desk"]["one"]["owner"].clone()
        };
        write(
            life,
            "one",
            json!({ "text": "scribbled over", "owner": mark }),
        );
        life.pass(LOOKS).await;
        must(
            sheets(life) == both,
            "what_drifts_is_made_again",
            sheets(life),
        )?;

        lay(life, "table", json!({})).await;
        let diff = command.diff(LAPTOP).await;
        let shown = diff.out.contains("there is no desk `table`");
        must(diff.code == 1 && shown, GUARANTEE, diff)?;

        lay(life, "desk", json!({ "sheet one": "a" })).await;
        let ran = command.deploy_losing(LAPTOP, &[]).await;
        let shown = ran.err.contains("--losing") && ran.err.contains("sheet two");
        must(ran.code == 1 && shown, GUARANTEE, ran)?;
        deploys(life, 0).await?;
        let one = json!({ "one": "a", "theirs": "by hand" });
        must(sheets(life) == one, GUARANTEE, sheets(life))?;

        let out = |files: &mut Files| drop(files.accounts.remove("paper"));
        life.world.edit(out).await;
        let diff = command.diff(LAPTOP).await;
        let shown = diff.out.contains("sheet one, which gathers dust");
        must(diff.code == 0 && shown, GUARANTEE, diff)?;
        deploys(life, 0).await?;
        let asked = life.world.stand_ins().paper.lock().requests().len();
        life.pass(LOOKS).await;
        let more = life.world.stand_ins().paper.lock().requests().len() - asked;
        must(
            more == 0,
            "a_provider_without_an_account_is_asked_nothing",
            more,
        )?;
        must(sheets(life) == one, GUARANTEE, sheets(life))
    });
}
