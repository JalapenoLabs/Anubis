//! Long-running tool calls a client polls: the Tasks extension.
//!
//! A tool whose work outlasts a request answers a task instead of a result,
//! when the client declared the `io.modelcontextprotocol/tasks` extension on
//! the request ([`ToolCall::supports_tasks`]). The client then polls
//! `tasks/get` until the task finishes, from any instance and after any
//! reconnect, because the task is a row in Postgres rather than anything held
//! in memory.
//!
//! ```ignore
//! if call.supports_tasks() {
//!     let task = call.start_task(&mut connection).await?;
//!     jobs::enqueue(&mut connection, &RateEntry { entry, task: task.id() }).await?;
//!     return Ok(task.into());
//! }
//! // The fallback every tool keeps: a status the agent can ask for again.
//! Ok(json!({ "status": "queued", "check_with": "entry_status" }).into())
//!
//! // Later, in the job:
//! anubis::mcp::tasks::complete(&mut connection, task, Ok(json!({ "score": 82 }))).await?;
//! ```
//!
//! # What the framework keeps, and what the application does
//!
//! The framework keeps the task: it creates the row, answers `tasks/get`,
//! `tasks/cancel`, and `tasks/update`, and expires it. The work is the
//! application's, on its own job queue, which reports back through
//! [`report`], [`complete`], and [`fail`], and asks [`is_cancelled`] between
//! steps, because cancellation is cooperative.
//!
//! # Who may read a task
//!
//! A task is bound to the grant whose token started it, as the extension
//! requires of the authorization context: `tasks/get` and `tasks/cancel` from
//! any other connection, the same person's other clients included, read it as
//! a task that does not exist. Revoking the connection ends access with it.

use chrono::{DateTime, Duration, Utc};
use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use rmcp::model::{CreateTaskResult, DetailedTask, Task, TaskPayload, TaskStatus};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::mcp::{Answer, ToolError};
use crate::schema::mcp_tasks;

/// How long a task is kept after it starts, finished or not.
///
/// A day: long enough for the slowest job an agent should wait on and for a
/// client that went away overnight to come back for the answer, short enough
/// that a table of finished answers does not grow without bound. Expired tasks
/// are swept as new ones start.
const TASK_TTL: Duration = Duration::days(1);

/// How often the framework suggests a client poll.
///
/// Five seconds, the interval the device grant's polling uses: a task is work
/// measured in seconds at least, so polling faster buys nothing but load.
const POLL_INTERVAL_MS: u64 = 5_000;

/// The longest status message [`report`] keeps.
///
/// A sentence for the person watching, not a log: it is sent on every poll.
const MAX_STATUS_MESSAGE_CHARS: usize = 280;

/// The statuses a task row holds, as the table's check constraint spells them.
const WORKING: &str = "working";
const COMPLETED: &str = "completed";
const FAILED: &str = "failed";
const CANCELLED: &str = "cancelled";

/// A task a tool started, to hand back as its answer and to its job.
///
/// The id is what the job reports against; the rest is what the client is
/// told when the task is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedTask {
    id: Uuid,
    created_at: DateTime<Utc>,
}

impl StartedTask {
    /// The task's id, which [`complete`], [`report`], [`fail`], and
    /// [`is_cancelled`] take.
    #[must_use]
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// The protocol's answer creating this task.
    pub(crate) fn into_result(self) -> CreateTaskResult {
        let created = self.created_at.to_rfc3339();
        CreateTaskResult::new(
            Task::new(
                self.id.to_string(),
                TaskStatus::Working,
                created.clone(),
                created,
            )
            .with_ttl_ms(ttl_ms())
            .with_poll_interval_ms(POLL_INTERVAL_MS),
        )
    }
}

/// [`TASK_TTL`] in the milliseconds the protocol counts in.
fn ttl_ms() -> u64 {
    u64::try_from(TASK_TTL.num_milliseconds())
        .expect("the task lifetime is a positive constant that fits in milliseconds")
}

/// Starts a task for `tool`, bound to `grant`.
///
/// Sweeps the tasks that expired first, the way the authorization server
/// sweeps its expired requests as new ones arrive.
pub(crate) async fn start(
    connection: &mut AsyncPgConnection,
    grant: Uuid,
    tool: &str,
) -> QueryResult<StartedTask> {
    let now = Utc::now();
    diesel::delete(mcp_tasks::table.filter(mcp_tasks::expires_at.le(now)))
        .execute(connection)
        .await?;

    let (id, created_at) = diesel::insert_into(mcp_tasks::table)
        .values((
            mcp_tasks::grant_id.eq(grant),
            mcp_tasks::tool.eq(tool),
            mcp_tasks::expires_at.eq(now + TASK_TTL),
        ))
        .returning((mcp_tasks::id, mcp_tasks::created_at))
        .get_result(connection)
        .await?;
    Ok(StartedTask { id, created_at })
}

/// Says how the work is going, in a sentence the person watching reads.
///
/// Ignored once the task finished or was cancelled, so a job that reports
/// late changes nothing. Cut to 280 characters.
///
/// # Errors
/// Returns the database's error.
pub async fn report(
    connection: &mut AsyncPgConnection,
    task: Uuid,
    message: &str,
) -> QueryResult<()> {
    let message: String = message.chars().take(MAX_STATUS_MESSAGE_CHARS).collect();
    diesel::update(
        mcp_tasks::table
            .filter(mcp_tasks::id.eq(task))
            .filter(mcp_tasks::status.eq(WORKING)),
    )
    .set((
        mcp_tasks::status_message.eq(Some(message)),
        mcp_tasks::updated_at.eq(Utc::now()),
    ))
    .execute(connection)
    .await?;
    Ok(())
}

/// Finishes a task with what the tool would have answered had it not been
/// one: an answer, or a [`ToolError`] the person's agent reads.
///
/// Answers whether this call finished it: a task already finished, failed,
/// or cancelled keeps the outcome it has, so a job that runs twice cannot
/// replace an answer a client may already have read.
///
/// # Errors
/// Returns the database's error.
///
/// # Panics
/// Never in practice: a tool result is JSON values and strings, which always
/// serialize, and the expectation names that invariant.
pub async fn complete(
    connection: &mut AsyncPgConnection,
    task: Uuid,
    outcome: Result<impl Into<Answer>, ToolError>,
) -> QueryResult<bool> {
    let result = match outcome {
        Ok(answer) => answer.into().into_result(),
        Err(error) => error.into_result(),
    };
    let rendered = serde_json::to_value(&result)
        .expect("a tool result is JSON values and strings, which always serialize");
    finish(connection, task, COMPLETED, Some(rendered)).await
}

/// Ends a task in failure of this server's own, with a generic message.
///
/// For the work that could not be done because something here broke, logged
/// where it broke; a refusal the agent should read is a [`ToolError`] passed
/// to [`complete`] instead. Answers whether this call ended it.
///
/// # Errors
/// Returns the database's error.
pub async fn fail(connection: &mut AsyncPgConnection, task: Uuid) -> QueryResult<bool> {
    finish(connection, task, FAILED, None).await
}

/// Whether the client asked to cancel the task.
///
/// Cancellation is cooperative: the framework records it and answers every
/// later poll as cancelled, and a job that asks between steps can stop doing
/// work nobody is waiting for. A task that no longer exists reads as
/// cancelled, since nobody can read its answer either.
///
/// # Errors
/// Returns the database's error.
pub async fn is_cancelled(connection: &mut AsyncPgConnection, task: Uuid) -> QueryResult<bool> {
    let status: Option<String> = mcp_tasks::table
        .find(task)
        .select(mcp_tasks::status)
        .first(connection)
        .await
        .optional()?;
    Ok(status.is_none_or(|status| status == CANCELLED))
}

/// Moves a working task to a terminal `status`, answering whether it moved.
async fn finish(
    connection: &mut AsyncPgConnection,
    task: Uuid,
    status: &str,
    result: Option<Value>,
) -> QueryResult<bool> {
    let moved = diesel::update(
        mcp_tasks::table
            .filter(mcp_tasks::id.eq(task))
            .filter(mcp_tasks::status.eq(WORKING)),
    )
    .set((
        mcp_tasks::status.eq(status),
        mcp_tasks::result.eq(result),
        mcp_tasks::updated_at.eq(Utc::now()),
    ))
    .execute(connection)
    .await?;
    Ok(moved > 0)
}

/// One task as `tasks/get` reads it.
#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = mcp_tasks)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub(crate) struct StoredTask {
    id: Uuid,
    pub(crate) tool: String,
    status: String,
    status_message: Option<String>,
    pub(crate) result: Option<Value>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

/// The live task `id` names, when it belongs to `grant`.
///
/// Another grant's task, an expired one, and one never started read the same.
pub(crate) async fn find(
    connection: &mut AsyncPgConnection,
    grant: Uuid,
    id: Uuid,
) -> QueryResult<Option<StoredTask>> {
    mcp_tasks::table
        .filter(mcp_tasks::id.eq(id))
        .filter(mcp_tasks::grant_id.eq(grant))
        .filter(mcp_tasks::expires_at.gt(Utc::now()))
        .select(StoredTask::as_select())
        .first(connection)
        .await
        .optional()
}

/// Records a client's request to cancel task `id` of `grant`, if it is still
/// working, answering whether the task exists for that grant at all.
pub(crate) async fn cancel(
    connection: &mut AsyncPgConnection,
    grant: Uuid,
    id: Uuid,
) -> QueryResult<bool> {
    let Some(_task) = find(connection, grant, id).await? else {
        return Ok(false);
    };
    finish(connection, id, CANCELLED, None).await?;
    Ok(true)
}

impl StoredTask {
    /// The protocol's view of this task, with its result when it has one.
    pub(crate) fn into_detailed(self, result: Option<Map<String, Value>>) -> DetailedTask {
        let payload = match self.status.as_str() {
            COMPLETED => TaskPayload::Completed {
                result: result.unwrap_or_default(),
            },
            FAILED => TaskPayload::Failed {
                error: internal_error(),
            },
            CANCELLED => TaskPayload::Cancelled,
            _ => TaskPayload::Working,
        };
        let mut task = Task::new(
            self.id.to_string(),
            payload.status(),
            self.created_at.to_rfc3339(),
            self.updated_at.to_rfc3339(),
        )
        .with_ttl_ms(ttl_ms())
        .with_poll_interval_ms(POLL_INTERVAL_MS);
        if let Some(message) = self.status_message {
            task = task.with_status_message(message);
        }
        DetailedTask::new(task, payload)
    }
}

/// The JSON-RPC error a failed task carries: generic, because the failure is
/// this server's own and was logged where it happened. `-32603` is JSON-RPC's
/// internal error.
fn internal_error() -> Map<String, Value> {
    Map::from_iter([
        ("code".to_owned(), json!(-32603)),
        ("message".to_owned(), json!(ToolError::internal().message())),
    ])
}
