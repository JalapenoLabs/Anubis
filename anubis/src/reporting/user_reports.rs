//! Feedback and bug reports people write, each filed as an issue of its own.
//!
//! A fault is counted against a fingerprint and filed once however often it
//! happens; a person's report is never deduplicated, because two people
//! writing about one problem have told the team two things. Each report is a
//! row in `user_reports`, filed through the same [`super::Tracker`] faults are,
//! labelled `feedback` or `bug`.
//!
//! # What is kept where
//!
//! | Where | What |
//! |---|---|
//! | `user_reports` | What they wrote, as they wrote it; the page, the build, and the browser; the account that sent it, or the address someone not signed in left for a reply |
//! | The issue | What they wrote, redacted; the page, the build, and the browser; the account's id. **Never an address** |
//! | The staff channels | `user_report.submitted`, redacted the way every message is |
//!
//! A signed-in reporter's reply goes to their account's address, which is
//! why the row keeps the account rather than a copy of it.
//!
//! # Filing at least once, and only once
//!
//! [`submit_user_report`] stores the report, queues [`FileUserReport`], and
//! emits `user_report.submitted`, in one transaction. The job marks the row
//! `create_unconfirmed` before it asks the tracker, so a delivery repeating one
//! whose process died after the issue was created searches for an open issue
//! carrying the report's id and adopts it rather than filing a second. That is
//! the same recovery a fault's filing uses.

use std::fmt::{self, Display, Formatter};

use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::{FACT_LIMIT, clip};
use crate::jobs::{self, Job};
use crate::schema::user_reports;
use crate::staff_channels;

/// Longest report a person may write, in characters.
///
/// A bug report with its steps runs to a few hundred words; five thousand
/// characters is past any of them, and keeps one report from being a page of
/// an issue nobody scrolls.
pub const USER_REPORT_LIMIT: usize = 5_000;

/// The queue filing a person's report runs on.
///
/// Its own rather than the faults', because a worker draws every job on a
/// queue it serves and dead-letters one it has no handler for: an application
/// that registered only the fault filer would otherwise throw every person's
/// report away. On a queue nobody serves, a report waits for the handler.
pub const QUEUE: &str = "user_reports";

/// How much of a report the staff channels show.
///
/// A channel is read at a glance and the issue holds the rest.
const ANNOUNCEMENT_LIMIT: usize = 1_000;

/// Whether a report is feedback or a bug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserReportKind {
    /// What somebody thinks: a request, a compliment, a complaint.
    Feedback,
    /// Something that did not work.
    Bug,
}

impl UserReportKind {
    /// The value stored on the row, and the label its issue carries.
    ///
    /// GitHub creates a label it has not seen rather than refusing the issue,
    /// so both are spelled exactly as a team filters on them.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feedback => "feedback",
            Self::Bug => "bug",
        }
    }

    /// What an issue calls it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Feedback => "Feedback",
            Self::Bug => "Bug report",
        }
    }

    /// Reads a stored value back. Anything but `bug` reads as feedback, which
    /// is filed rather than lost.
    fn parse(value: &str) -> Self {
        match value {
            "bug" => Self::Bug,
            _ => Self::Feedback,
        }
    }
}

impl Display for UserReportKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A report about to be stored, checked as it is built.
///
/// # Examples
/// ```
/// use anubis::reporting::{NewUserReport, UserReportKind};
///
/// let report = NewUserReport::new(UserReportKind::Bug, "  Saving does nothing.  ")
///     .expect("a report says something")
///     .page("/settings")
///     .build("1.4.0");
///
/// assert_eq!(report.message(), "Saving does nothing.");
/// assert!(NewUserReport::new(UserReportKind::Feedback, "   ").is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUserReport {
    kind: UserReportKind,
    message: String,
    page: Option<String>,
    build: Option<String>,
    browser: Option<String>,
    user_id: Option<Uuid>,
    reply_email: Option<String>,
    announce_message: bool,
}

impl NewUserReport {
    /// A report of `kind` saying `message`, trimmed.
    ///
    /// # Errors
    /// [`InvalidUserReport`] when the message is empty, or longer than
    /// [`USER_REPORT_LIMIT`] characters.
    pub fn new(kind: UserReportKind, message: &str) -> Result<Self, InvalidUserReport> {
        let message = storable(message);
        let message = message.trim();
        if message.is_empty() {
            return Err(InvalidUserReport::Empty);
        }
        if message.chars().count() > USER_REPORT_LIMIT {
            return Err(InvalidUserReport::TooLong);
        }

        Ok(Self {
            kind,
            message: message.to_owned(),
            page: None,
            build: None,
            browser: None,
            user_id: None,
            reply_email: None,
            announce_message: true,
        })
    }

    /// The page it was sent from, such as `/settings`.
    #[must_use]
    pub fn page(mut self, page: &str) -> Self {
        self.page = bounded(page);
        self
    }

    /// The build of the frontend it was sent from.
    #[must_use]
    pub fn build(mut self, build: &str) -> Self {
        self.build = bounded(build);
        self
    }

    /// The browser it was sent from, as its user agent says.
    #[must_use]
    pub fn browser(mut self, browser: &str) -> Self {
        self.browser = bounded(browser);
        self
    }

    /// The signed-in account that sent it, whose address a reply goes to.
    #[must_use]
    pub fn account(mut self, user_id: Uuid) -> Self {
        self.user_id = Some(user_id);
        self
    }

    /// The address someone not signed in left for a reply, already validated.
    #[must_use]
    pub fn reply_to(mut self, email: &str) -> Self {
        self.reply_email = Some(email.to_owned());
        self
    }

    /// Announces it to the staff channels without what the person wrote: the
    /// kind, the page, the build, and the account. The issue still quotes it.
    #[must_use]
    pub fn announced_without_message(mut self) -> Self {
        self.announce_message = false;
        self
    }

    /// Whether it is feedback or a bug.
    #[must_use]
    pub fn kind(&self) -> UserReportKind {
        self.kind
    }

    /// What they wrote, trimmed.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// Keeps a short value, trimmed and clipped, or nothing when it is blank.
fn bounded(value: &str) -> Option<String> {
    let value = storable(value);
    let value = value.trim();
    (!value.is_empty()).then(|| clip(value, FACT_LIMIT))
}

/// `value` with every U+0000 made U+FFFD, which Postgres stores and a NUL it
/// refuses: a person who pasted one would otherwise be told to try again, and
/// fail again, forever.
fn storable(value: &str) -> String {
    value.replace('\0', "\u{FFFD}")
}

/// Why a report could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidUserReport {
    /// It says nothing.
    Empty,
    /// It is longer than [`USER_REPORT_LIMIT`].
    TooLong,
}

impl Display for InvalidUserReport {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("Write something in the report."),
            Self::TooLong => write!(
                f,
                "A report is at most {USER_REPORT_LIMIT} characters. Shorten it and send it again."
            ),
        }
    }
}

impl std::error::Error for InvalidUserReport {}

/// Stores `report`, queues its filing, and tells the staff channels, all at once.
///
/// Runs in a transaction on the caller's connection, or a savepoint of the
/// caller's own, so a report joins whatever the caller is doing. Answers the
/// report's id. Applications with a form of their own (a marketing site posting
/// to its own route, say) call this after their own checks; the framework's
/// route is a thin layer over it.
///
/// # Errors
/// Returns the database's error when the report cannot be stored, in which
/// case nothing was queued or announced.
pub async fn submit_user_report(
    connection: &mut AsyncPgConnection,
    report: &NewUserReport,
) -> QueryResult<Uuid> {
    let announcement = json!({
        "kind": report.kind.as_str(),
        "message": report
            .announce_message
            .then(|| clip(&report.message, ANNOUNCEMENT_LIMIT)),
        "page": report.page,
        "build": report.build,
        "account_id": report.user_id,
    });

    connection
        .transaction::<Uuid, diesel::result::Error, _>(async |transaction| {
            let id: Uuid = diesel::insert_into(user_reports::table)
                .values((
                    user_reports::kind.eq(report.kind.as_str()),
                    user_reports::message.eq(&report.message),
                    user_reports::page.eq(&report.page),
                    user_reports::build.eq(&report.build),
                    user_reports::browser.eq(&report.browser),
                    user_reports::user_id.eq(report.user_id),
                    user_reports::reply_email.eq(&report.reply_email),
                ))
                .returning(user_reports::id)
                .get_result(transaction)
                .await?;

            jobs::enqueue_query(transaction, &FileUserReport { id }).await?;
            staff_channels::emit(
                transaction,
                staff_channels::USER_REPORT_SUBMITTED,
                &announcement,
            )
            .await?;
            Ok(id)
        })
        .await
}

/// Files one report as an issue of its own.
///
/// Queued by [`submit_user_report`]; register [`super::Filer::file_user_report`]
/// as its handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileUserReport {
    /// The report. The issue is rendered from its row, so the payload carries
    /// nothing else.
    pub id: Uuid,
}

impl Job for FileUserReport {
    /// Also how [`super::ErrorLayer`] recognizes the job worker's lines about
    /// this job, which it must not report.
    const KIND: &'static str = "anubis_file_user_report";
    const QUEUE: &'static str = QUEUE;
    /// Twenty, which the queue's backoff makes about seven hours of trying.
    ///
    /// A fault is filed again by its next occurrence; a person's report has
    /// none, so the job itself has to outlast a tracker outage of a morning.
    /// A job that runs out moves to `dead_jobs`, and the row stays `queued`
    /// beside it for an operator to see.
    const MAX_ATTEMPTS: i32 = 20;
}

/// Where a report stands with the tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserReportState {
    /// Its filing job is in the queue.
    Queued,
    /// It is an issue.
    Filed,
    /// The tracker refused.
    Failed,
    /// Nothing is configured to file with; the report is still kept.
    Unconfigured,
}

impl UserReportState {
    /// The value stored in `user_reports.state`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Filed => "filed",
            Self::Failed => "failed",
            Self::Unconfigured => "unconfigured",
        }
    }
}

/// One report, as an operator's screen reads it.
///
/// Carries the reply address, so it is for the operator surface alone, never
/// for anything the reporter's peers can read.
#[derive(Debug, Clone, PartialEq, Eq, Queryable, Selectable, Serialize)]
#[diesel(table_name = user_reports, check_for_backend(diesel::pg::Pg))]
pub struct UserReport {
    pub id: Uuid,
    pub kind: String,
    pub message: String,
    pub page: Option<String>,
    pub build: Option<String>,
    pub browser: Option<String>,
    pub user_id: Option<Uuid>,
    pub reply_email: Option<String>,
    pub state: String,
    pub issue_number: Option<i64>,
    pub issue_url: Option<String>,
    pub failure: Option<String>,
    pub created_at: DateTime<Utc>,
    pub filed_at: Option<DateTime<Utc>>,
}

/// The `limit` reports sent most recently, newest first.
///
/// # Errors
/// Returns the database's error when the read fails.
pub async fn recent_user_reports(
    connection: &mut AsyncPgConnection,
    limit: i64,
) -> QueryResult<Vec<UserReport>> {
    user_reports::table
        .order(user_reports::created_at.desc())
        .limit(limit)
        .select(UserReport::as_select())
        .load(connection)
        .await
}

/// The row as its filing job reads it.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = user_reports, check_for_backend(diesel::pg::Pg))]
pub(super) struct FilingRow {
    pub kind: String,
    pub message: String,
    pub page: Option<String>,
    pub build: Option<String>,
    pub browser: Option<String>,
    pub user_id: Option<Uuid>,
    pub state: String,
    pub create_unconfirmed: bool,
}

impl FilingRow {
    pub fn kind(&self) -> UserReportKind {
        UserReportKind::parse(&self.kind)
    }

    pub fn is_queued(&self) -> bool {
        self.state == UserReportState::Queued.as_str()
    }
}

/// Reads the row a filing job is about.
pub(super) async fn load(
    connection: &mut AsyncPgConnection,
    id: Uuid,
) -> QueryResult<Option<FilingRow>> {
    user_reports::table
        .find(id)
        .select(FilingRow::as_select())
        .first(connection)
        .await
        .optional()
}

/// Marks that a create is about to be asked for, before the request goes out.
pub(super) async fn mark_attempted(
    connection: &mut AsyncPgConnection,
    id: Uuid,
) -> QueryResult<()> {
    diesel::update(user_reports::table.find(id))
        .set(user_reports::create_unconfirmed.eq(true))
        .execute(connection)
        .await?;
    Ok(())
}

/// Records the issue a filing produced.
pub(super) async fn record_filed(
    connection: &mut AsyncPgConnection,
    id: Uuid,
    issue_number: i64,
    issue_url: &str,
) -> QueryResult<()> {
    diesel::update(user_reports::table.find(id))
        .set((
            user_reports::state.eq(UserReportState::Filed.as_str()),
            user_reports::issue_number.eq(issue_number),
            user_reports::issue_url.eq(issue_url),
            user_reports::failure.eq(None::<String>),
            user_reports::create_unconfirmed.eq(false),
            user_reports::filed_at.eq(diesel::dsl::now),
        ))
        .execute(connection)
        .await?;
    Ok(())
}

/// Moves a report to a state with no issue, saying why.
pub(super) async fn mark(
    connection: &mut AsyncPgConnection,
    id: Uuid,
    state: UserReportState,
    failure: &str,
) -> QueryResult<()> {
    diesel::update(user_reports::table.find(id))
        .set((
            user_reports::state.eq(state.as_str()),
            user_reports::failure.eq(failure),
        ))
        .execute(connection)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{InvalidUserReport, NewUserReport, USER_REPORT_LIMIT, UserReportKind};
    use crate::reporting::FACT_LIMIT;

    #[test]
    fn a_report_must_say_something_and_not_too_much() {
        assert_eq!(
            NewUserReport::new(UserReportKind::Bug, " \n\t "),
            Err(InvalidUserReport::Empty)
        );
        assert_eq!(
            NewUserReport::new(UserReportKind::Bug, &"x".repeat(USER_REPORT_LIMIT + 1)),
            Err(InvalidUserReport::TooLong)
        );
        NewUserReport::new(UserReportKind::Bug, &"x".repeat(USER_REPORT_LIMIT))
            .expect("the limit itself is allowed");
    }

    #[test]
    fn short_values_are_trimmed_clipped_and_blank_ones_dropped() {
        let report = NewUserReport::new(UserReportKind::Feedback, "hi")
            .expect("a report says something")
            .page("   ")
            .build(" 1.4.0 ")
            .browser(&"b".repeat(FACT_LIMIT * 2));

        assert_eq!(report.page, None);
        assert_eq!(report.build.as_deref(), Some("1.4.0"));
        assert!(
            report
                .browser
                .as_deref()
                .is_some_and(|browser| browser.chars().count() <= FACT_LIMIT + 3)
        );
    }

    #[test]
    fn a_nul_becomes_a_character_postgres_stores() {
        let report = NewUserReport::new(UserReportKind::Bug, "pasted \u{0} bytes")
            .expect("a report says something")
            .page("/x\u{0}");

        assert_eq!(report.message(), "pasted \u{FFFD} bytes");
        assert_eq!(report.page.as_deref(), Some("/x\u{FFFD}"));
    }

    #[test]
    fn a_kind_is_stored_as_the_label_it_is_filed_under() {
        assert_eq!(UserReportKind::Bug.as_str(), "bug");
        assert_eq!(UserReportKind::Feedback.as_str(), "feedback");
        assert_eq!(UserReportKind::parse("bug"), UserReportKind::Bug);
        assert_eq!(UserReportKind::parse("anything"), UserReportKind::Feedback);
    }
}
