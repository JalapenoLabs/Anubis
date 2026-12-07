//! Announcing a release: `release.live`, once per version, from the boot that first runs it.

use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde_json::json;

use super::emit;
use super::events::RELEASE_LIVE;
use crate::schema::releases;

/// Records `version` as live and posts `release.live`, the first time any process runs it.
///
/// Call it once at boot, after the migrations, with the version the process
/// was built with: the crate's own (`env!("CARGO_PKG_VERSION")`) or the
/// contents of a version file the release writes, compiled in with
/// `include_str!`. The `releases` table keeps every version once, and only
/// the boot that inserts a version announces it, so instances booting
/// together announce it once between them, and an old instance restarting
/// in the middle of a rollout announces nothing. Answers whether this boot
/// was the one that announced it.
///
/// # Errors
/// Returns the database's error when the version cannot be recorded.
pub async fn announce_release(
    connection: &mut AsyncPgConnection,
    version: &str,
) -> QueryResult<bool> {
    let version = version.trim();
    if version.is_empty() {
        tracing::warn!("announce_release was given an empty version; nothing was recorded");
        return Ok(false);
    }

    connection
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            let previous: Option<String> = releases::table
                .order(releases::went_live_at.desc())
                .select(releases::version)
                .first(transaction)
                .await
                .optional()?;
            let inserted = diesel::insert_into(releases::table)
                .values(releases::version.eq(version))
                .on_conflict_do_nothing()
                .execute(transaction)
                .await?;
            if inserted == 0 {
                return Ok(false);
            }

            tracing::info!(
                release.version = version,
                "release {{release.version}} is live for the first time",
            );
            let payload = json!({ "version": version, "previous_version": previous });
            emit(transaction, RELEASE_LIVE, &payload).await?;
            Ok(true)
        })
        .await
}
