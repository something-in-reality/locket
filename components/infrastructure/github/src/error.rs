//! Why a request to the provider failed.

use locket::schema::Transient;

/// Why a request to the provider failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A request to GitHub failed.
    #[error("request to GitHub failed")]
    Http(#[from] infrastructure::http::Error),
    /// A route of GitHub's API is not a valid URL.
    #[error("invalid route `{route}`")]
    Route {
        /// The route.
        route: String,
        /// Why it is not a URL.
        #[source]
        source: url::ParseError,
    },
    /// GitHub answered with no body where a value was expected.
    #[error("empty response body from {host}")]
    Empty {
        /// The host that answered.
        host: String,
    },
    /// An owner's settings do not parse.
    #[error(transparent)]
    Settings(#[from] infrastructure::InvalidSettings),
    /// A thing's state is not JSON.
    #[error(transparent)]
    State(#[from] infrastructure::account::InvalidState),
    /// GitHub has no owner with the login.
    #[error("no GitHub owner `{0}`")]
    NoOwner(String),
    /// The owner is a user other than the token's user, whose repositories the token cannot
    /// list.
    #[error("token of `{token}` has no access to repositories of user `{owner}`")]
    Foreign {
        /// The token's user.
        token: String,
        /// The owner.
        owner: String,
    },
    /// The settings configure an organization's tables for a user.
    #[error("`{0}` is a user, not an organization")]
    User(String),
    /// The settings every repository shares configure `archived`.
    #[error(
        "invalid settings for owner `{0}`: `archived` is configured in a repository's own \
         settings, `repositories.<name>`"
    )]
    SharedArchived(String),
    /// A change creates or deletes an organization, which exists as long as its owner does.
    #[error("cannot {change} organization `{login}`: it exists as long as its owner")]
    Lasting {
        /// `create` or `delete`.
        change: &'static str,
        /// The owner's login.
        login: String,
    },
}

impl Transient for Error {
    /// Returns whether GitHub may answer the same request later: a failed request that is
    /// transient, such as a rate limit.
    fn is_transient(&self) -> bool {
        match self {
            Error::Http(error) => error.is_transient(),
            Error::Settings(_)
            | Error::State(_)
            | Error::Route { .. }
            | Error::Empty { .. }
            | Error::NoOwner(_)
            | Error::Foreign { .. }
            | Error::User(_)
            | Error::SharedArchived(_)
            | Error::Lasting { .. } => false,
        }
    }
}

/// The provider's result.
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;
