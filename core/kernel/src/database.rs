//! The database as a component of this kernel reaches it, through `locket:database/read` and
//! `locket:database/write`.

use std::fmt;
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use schema::database::{Append, Next, Page, Position, Put, Read, Start};
use schema::{Name, Request, Result, TopicName};

use crate::inner::{Imported, Inner};

/// The waits between attempts of a call that may be answered later, such as one to the database:
/// without end.
pub const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The database as a component of a kernel reaches it: the component writes what is appended.
#[derive(Clone)]
pub struct Database {
    kernel: Weak<Inner>,
    component: Name,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database")
            .field("component", &self.component)
            .finish_non_exhaustive()
    }
}

impl Database {
    pub(crate) fn new(kernel: &Arc<Inner>, component: &Name) -> Database {
        Database {
            kernel: Arc::downgrade(kernel),
            component: component.clone(),
        }
    }

    async fn call<R: Request>(&self, request: R) -> Result<R::Response> {
        let request = schema::encode(&request);
        let target = Imported::new(self.kernel.clone(), self.component.clone(), R::INTERFACE);
        let response = target.call(R::FUNCTION, request.into()).await?;
        Ok(schema::decode(&response.value)?)
    }

    fn runs(&self) -> bool {
        let kernel = self.kernel.upgrade();
        kernel.is_some_and(|kernel| !kernel.is_stopped())
    }
}

impl Read for Database {
    async fn next(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Page> {
        let read = || {
            self.call(Next {
                topic: topic.to_string(),
                key: key.map(str::to_owned),
                start,
            })
        };
        let read = (read.retry(WAITS))
            .when(|error| error.is_transient() && self.runs())
            .notify(|error, _| tracing::debug!("failed to read `{topic}`: {error}"));
        read.await
    }
}

impl schema::database::Database for Database {
    async fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put>,
        cause: Option<Position>,
    ) -> Result<Position> {
        let topic = topic.to_string();
        self.call(Append { topic, puts, cause }).await
    }
}
