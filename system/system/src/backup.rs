//! The newest backup of the host, as the event of `locket.backup.v2`.

use locket::Topic;
use locket::schema::backup::Backup;

use host::Result;

/// Publishes the backup that the last line of `written`, what the host's [`JOB`] wrote, tells of. A job that
/// runs, or that failed, has written something else last.
///
/// [`JOB`]: locket::schema::backup::JOB
pub(crate) async fn publish(written: &str) -> Result<()> {
    let last = written.lines().last().unwrap_or_default();
    let Ok(backup) = serde_json::from_str::<Backup>(last) else {
        return Ok(());
    };
    let topic = Topic::<Backup>::new();
    let published = topic.get(&backup.host).await?;
    if published.and_then(|published| published.value).as_ref() != Some(&backup) {
        topic.set(&backup).await?;
    }
    Ok(())
}
