//! `resend`: sends mail through a Resend account.
//!
//! It is granted `http` to `api.resend.com`, and reads its setting `token`, a Resend API key
//! that may send, through `wasi:config`. A message the account refuses is rejected; one it does
//! not answer may be sent again.

use locket::Principal;
use locket::mail::Message;

mod wire;

locket::component! {
    "locket:mail/handler" => send,
}

/// The setting that holds the account's API key.
const TOKEN: &str = "token";

/// Sends `message` through the account.
async fn send(_principal: Principal, message: Message) -> locket::Result<()> {
    let token = provider::setting(TOKEN)?;
    let answer = provider::http::send(wire::request(&token, &message)?).await?;
    answer.success(wire::message)?;
    Ok(())
}
