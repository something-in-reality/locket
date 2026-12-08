//! `echo`: answers each request of `acme:echo@1` with what it asks for.
//!
//! It answers a text with the text and the principal the kernel named, a setting's name with the
//! setting, and a wait once the wait has passed. On [`Request::Trap`] its instance traps.

use locket::{Principal, Result, Schema, config};
use serde::{Deserialize, Serialize};

locket::component! {
    "acme:echo/handler" => answer,
}

/// A request of `acme:echo@1`. Gets [`Response`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// Answers the text, and who sent it. Gets [`Response::Echo`].
    Echo(String),
    /// Answers the component's setting of this name. Gets [`Response::Setting`].
    Setting(String),
    /// Answers once this many nanoseconds have passed. Gets [`Response::Waited`].
    Wait(u64),
    /// Traps the instance, which answers no request it holds.
    Trap,
}

impl locket::Request for Request {
    const PACKAGE: &'static str = "acme:echo@1";
    type Response = Response;
}

/// A response of `acme:echo@1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Response {
    /// The text, and the principal the kernel named for its request.
    Echo {
        /// The text.
        text: String,
        /// Who sent it.
        principal: Principal,
    },
    /// The setting's value, or `None` where the component has no setting of the name.
    Setting(Option<String>),
    /// The wait has passed.
    Waited,
}

/// Answers `request` from `principal`.
async fn answer(principal: Principal, request: Request) -> Result<Response> {
    match request {
        Request::Echo(text) => Ok(echo(principal, text)),
        Request::Setting(name) => Ok(Response::Setting(config::get(&name)?)),
        Request::Wait(nanoseconds) => {
            wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
            Ok(Response::Waited)
        }
        Request::Trap => std::process::abort(),
    }
}

/// Returns the answer to `text` from `principal`.
pub fn echo(principal: Principal, text: String) -> Response {
    Response::Echo { text, principal }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echoes_the_text_and_its_sender() {
        assert_eq!(
            echo(Principal::Operator, "hi".into()),
            Response::Echo {
                text: "hi".into(),
                principal: Principal::Operator,
            }
        );
    }
}
