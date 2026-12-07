//! Posting to a channel: one run at a time, paced to the service, a burst folded.
//!
//! [`super::emit`] writes a `pending` row per channel and queues a
//! [`DeliverStaffChannel`] nudge. A run then works through the channel's
//! waiting rows one message at a time, and three rules decide what that
//! message is and when it goes:
//!
//! - **One run per channel, and only a run posts.** The channel's row names
//!   the run under way (`run_id`, due at `run_due_at`), taken under the row's
//!   lock. A nudge never posts: finding a run due or posting now, it leaves
//!   the new rows to it; otherwise it queues a run for when something is due,
//!   ahead of one queued for later, so an event never waits on another kind's
//!   minute. A run's job carries the run's id, so the queue's retry of a run
//!   that failed part way resumes it; a run whose id is no longer the
//!   channel's stops. A run whose job is gone is taken over by the next nudge
//!   once it is [`RUN_STALE_AFTER`] overdue. So two workers never post
//!   to one channel at once, and the channel's pacing holds whatever the
//!   worker count.
//! - **Paced to the service.** Nothing is posted before the channel's
//!   `next_send_at`, set after every post to the service's spacing, a
//!   Discord bucket that ran out, a `429`'s `Retry-After`, or a failure's
//!   backoff. A run that has to wait queues the next run for that moment and
//!   ends, rather than holding a worker.
//! - **A burst folds.** Each kind of event goes alone at first. Another of the
//!   same kind within [`FOLD_WINDOW`] of the last one posted waits for the
//!   window to close, and everything of that kind that waited goes as one
//!   summary, or alone when it was the only one.
//!
//! The decision and its bookkeeping are made under the channel's lock; the
//! post itself is made outside every transaction, and its outcome is written
//! back under the lock again.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use diesel::dsl::max;
use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use super::SUBJECT;
use super::channel::{ChannelRow, Kind, credential_name};
use super::channels::StaffChannels;
use super::events::{Events, TEST_EVENT};
use crate::audit;
use crate::chat::ChatMessage;
use crate::credentials::{Secret, Verdict};
use crate::jobs::{self, BoxError, Job};
use crate::notifications::{self, NewNotification};
use crate::reporting::redact;
use crate::roles::Action;
use crate::schema::{staff_channel_deliveries, staff_channels};
use crate::webhooks::{sending_failure, validate_destination};

/// The queue staff channel deliveries run on.
///
/// Its own, because a post waits on Slack or Discord for up to ten seconds and
/// nothing an application does should queue behind one that is slow.
pub const QUEUE: &str = "staff_channels";

/// How long after one event of a kind is posted the next of that kind waits to be folded.
///
/// A minute is what "12 more sign-ups in the last minute" promises: short
/// enough that news is never more than a minute late, long enough that a
/// burst reads as one line rather than a wall of them.
const FOLD_WINDOW: TimeDelta = TimeDelta::seconds(60);

/// How many posts a delivery gets before it is given up and its channel paused.
///
/// Five, on the job queue's own curve (10s, 40s, 90s, 160s), is about five
/// minutes of a service failing every post: long enough to ride out a blip,
/// short enough that a channel that is down is noticed the same hour.
const MAX_ATTEMPTS: i32 = 5;

/// How long a run may be overdue before a nudge takes it over.
///
/// Far past the job lease (five minutes) and the post timeout, so a run that
/// is only slow is never doubled; only one whose job is gone is replaced.
const RUN_STALE_AFTER: TimeDelta = TimeDelta::minutes(15);

/// How long one post may take before it counts as a failure.
///
/// Both services answer a webhook in well under a second; the same bound as
/// an outgoing webhook delivery.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What a `429` without a usable `Retry-After` waits.
const DEFAULT_RETRY_AFTER: TimeDelta = TimeDelta::seconds(30);

/// The longest a `429`'s `Retry-After` is obeyed for.
///
/// A service asking for more than an hour is answered an hour later, so a
/// mistaken header can never silence a channel for a day.
const MAX_RETRY_AFTER: TimeDelta = TimeDelta::hours(1);

/// How many events a summary names, one line each, before "and N more".
const SUMMARY_LINES: usize = 10;

/// The most of a service's answer kept on a delivery row, in characters.
const MAX_ERROR_LENGTH: usize = 500;

/// Sends what one staff channel has waiting: the handler side of [`super::emit`].
///
/// Register it on a worker, with the handle the routes use:
///
/// ```ignore
/// .register(move |job: anubis::staff_channels::DeliverStaffChannel| {
///     let staff_channels = staff_channels.clone();
///     async move { staff_channels.deliver(job).await }
/// })
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliverStaffChannel {
    /// The channel whose waiting deliveries to post.
    pub staff_channel_id: Uuid,
    /// The run this job is, or `None` for a nudge: something arrived, so a
    /// run must be queued for when it is due.
    #[serde(default)]
    pub run: Option<Uuid>,
}

impl DeliverStaffChannel {
    /// A nudge: `channel_id` has something new waiting.
    pub(super) fn nudge(channel_id: Uuid) -> Self {
        Self {
            staff_channel_id: channel_id,
            run: None,
        }
    }
}

impl Job for DeliverStaffChannel {
    /// Namespaced, because a `KIND` is data shared with every row already
    /// enqueued and an application's own job must never collide with it.
    const KIND: &'static str = "anubis.staff_channels.deliver";
    const QUEUE: &'static str = QUEUE;
    // A post that fails is written on its rows and retried by a later run;
    // the job itself fails only when the database or the store does, and its
    // retries then resume the run, since a run's job carries the run's id.
    const MAX_ATTEMPTS: i32 = 5;
}

/// Where one delivery stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryStatus {
    /// Waiting its turn.
    Pending,
    /// Its last post failed and another is coming.
    Failed,
    /// Posted on its own.
    Sent,
    /// Posted inside a summary of a burst of its kind.
    Folded,
    /// Will not be posted again: refused, or out of attempts.
    Dead,
    /// Dropped because its channel was paused before it went.
    Skipped,
}

impl DeliveryStatus {
    /// The value stored in the `status` column and served over the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Failed => "failed",
            Self::Sent => "sent",
            Self::Folded => "folded",
            Self::Dead => "dead",
            Self::Skipped => "skipped",
        }
    }
}

/// One delivery, as its row holds it.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = staff_channel_deliveries)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub(super) struct DeliveryRow {
    pub(super) id: Uuid,
    pub(super) event_type: String,
    pub(super) payload: JsonValue,
    pub(super) status: String,
    pub(super) attempts: i32,
    pub(super) response_status: Option<i32>,
    pub(super) last_error: Option<String>,
    pub(super) sent_at: Option<DateTime<Utc>>,
    pub(super) created_at: DateTime<Utc>,
}

/// What a run decided to post, and the run that is posting it.
struct Post {
    run: Uuid,
    channel: ChannelRow,
    /// One row, or every row a summary folds, oldest first.
    rows: Vec<DeliveryRow>,
}

/// How one post went.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// A `2xx`; `wait` is how long the service asked for before the next post.
    Accepted { status: i32, wait: TimeDelta },
    /// A `429`: nothing is wrong, the post waits `retry_after`.
    RateLimited { retry_after: TimeDelta },
    /// The service refused the address itself: deleted, revoked, or archived.
    Refused { status: i32, words: String },
    /// This message cannot go: the service refused it, which the same body
    /// would repeat, or the event's renderer could not render it.
    Rejected { status: Option<i32>, words: String },
    /// Anything else: a `5xx`, a timeout, a connection that failed.
    Failed { status: Option<i32>, words: String },
    /// The address could not be used at all: gone from the store, or no longer
    /// a destination this deployment may post to.
    Unusable { words: String },
}

impl StaffChannels {
    /// Posts what one channel has waiting, one message, and queues the next run.
    ///
    /// # Errors
    /// Returns the database's error, so the queue retries the run. A post that
    /// fails is not an error: it is written on its deliveries and retried by a
    /// later run on the channel's backoff.
    pub async fn deliver(&self, job: DeliverStaffChannel) -> Result<(), BoxError> {
        let mut connection = self.inner.pool.get().await?;
        let events = &self.inner.events;
        let planned = connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                plan(transaction, events, &job, Utc::now()).await
            })
            .await?;
        // The post is made outside every transaction, and holds no connection.
        drop(connection);
        let Some(post) = planned else {
            return Ok(());
        };

        let address = self.address(post.channel.id).await?;
        let outcome = match &address {
            Some(address) => self.post(&post, address).await,
            None => Outcome::Unusable {
                words: "Its address is no longer stored. Replace it to resume.".to_owned(),
            },
        };

        let mut connection = self.inner.pool.get().await?;
        connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                self.settle(transaction, &post, &outcome, Utc::now()).await
            })
            .await?;
        drop(connection);

        if let Some(address) = &address {
            self.record_verdict(post.channel.id, address, &outcome)
                .await;
        }
        Ok(())
    }

    /// The channel's address, from this process's credentials.
    ///
    /// A channel added a moment ago on another process may not have reached
    /// this one yet, so a miss reads the store again before it counts.
    async fn address(&self, channel_id: Uuid) -> Result<Option<Secret>, BoxError> {
        let name = credential_name(channel_id);
        if let Some(address) = self.inner.credentials.get(&name) {
            return Ok(Some(address));
        }
        self.inner.credentials.refresh().await?;
        Ok(self.inner.credentials.get(&name))
    }

    /// Posts the message `post` carries to `address`, and says how it went.
    async fn post(&self, post: &Post, address: &Secret) -> Outcome {
        let kind = post.channel.kind;
        // Checked again at every post, as an outgoing webhook's address is: the
        // rule depends on the environment, and a channel added in development
        // must not be posted to over plain http once the database is promoted.
        let destination = match validate_destination(
            address.expose(),
            kind.format(),
            self.inner.allow_insecure,
        ) {
            Ok(destination) => destination,
            Err(reason) => {
                return Outcome::Unusable {
                    words: reason.to_owned(),
                };
            }
        };

        // A renderer is the application's code, fed from payloads; one that
        // panics loses its message, never the channel behind it.
        let composed = catch_unwind(AssertUnwindSafe(|| compose(&self.inner.events, &post.rows)));
        let Ok(message) = composed else {
            tracing::warn!(
                staff_channel.id = %post.channel.id,
                "a staff channel event's renderer panicked; the message is given up",
            );
            return Outcome::Rejected {
                status: None,
                words: "Its message could not be rendered: the event's renderer panicked."
                    .to_owned(),
            };
        };
        let message = message.map_text(redact);
        let body = match kind {
            Kind::Slack => message.to_slack(),
            Kind::Discord => message.to_discord(),
        };

        let sent = self
            .inner
            .http
            .post(destination)
            .timeout(REQUEST_TIMEOUT)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await;
        match sent {
            Ok(response) => {
                let status = response.status();
                let headers = response.headers().clone();
                // The words a refusal carries are the service's own, and short;
                // a body that will not read is no reason to lose the status.
                let words = response.text().await.unwrap_or_default();
                classify(status, &headers, &words)
            }
            Err(error) => Outcome::Failed {
                status: None,
                words: clip(&sending_failure(error)),
            },
        }
    }

    /// Writes how the post went onto its deliveries and its channel, and queues what is next.
    async fn settle(
        &self,
        connection: &mut AsyncPgConnection,
        post: &Post,
        outcome: &Outcome,
        now: DateTime<Utc>,
    ) -> QueryResult<()> {
        let Some(channel) = lock(connection, post.channel.id).await? else {
            tracing::debug!(
                staff_channel.id = %post.channel.id,
                "a staff channel was removed while it was being posted to",
            );
            return Ok(());
        };
        let ids: Vec<Uuid> = post.rows.iter().map(|row| row.id).collect();
        // This message's attempt: the most any row it carries has had, plus
        // this one. It decides the backoff and when the message is given up;
        // each row still counts its own attempts.
        let attempts = post
            .rows
            .iter()
            .map(|row| row.attempts)
            .max()
            .unwrap_or_default()
            + 1;
        let spacing = channel.kind.spacing();

        let next_send_at = match outcome {
            Outcome::Accepted { status, wait } => {
                let sent_as = if post.rows.len() > 1 {
                    DeliveryStatus::Folded
                } else {
                    DeliveryStatus::Sent
                };
                mark_sent(connection, &ids, sent_as, *status, now).await?;
                now + spacing.max(*wait)
            }
            Outcome::RateLimited { retry_after } => {
                // An attempt the service times. A channel paced to its
                // `Retry-After` never meets five in a row, so five mean the
                // service keeps refusing it, and it pauses as any channel that
                // keeps failing does rather than waiting unseen forever.
                if attempts >= MAX_ATTEMPTS {
                    let words = "Rate limited on every attempt.";
                    give_up(connection, &ids, Some(429), words).await?;
                    let reason = format!(
                        "{} rate limited it {MAX_ATTEMPTS} times in a row.",
                        service(channel.kind)
                    );
                    self.pause(connection, &channel, &reason).await?;
                    now + spacing
                } else {
                    let words = format!(
                        "Rate limited; retrying in {} seconds.",
                        retry_after.num_seconds()
                    );
                    retry_later(connection, &ids, Some(429), &words).await?;
                    now + *retry_after
                }
            }
            Outcome::Rejected { status, words } => {
                give_up(connection, &ids, *status, words).await?;
                now + spacing
            }
            Outcome::Refused { status, words } => {
                give_up(connection, &ids, Some(*status), words).await?;
                let reason = format!("{} refused its address: {words}", service(channel.kind));
                self.pause(connection, &channel, &reason).await?;
                now + spacing
            }
            Outcome::Unusable { words } => {
                give_up(connection, &ids, None, words).await?;
                self.pause(connection, &channel, words).await?;
                now + spacing
            }
            Outcome::Failed { status, words } => {
                if attempts >= MAX_ATTEMPTS {
                    give_up(connection, &ids, *status, words).await?;
                    let reason = format!(
                        "It failed {MAX_ATTEMPTS} times in a row; the last answer was: {words}"
                    );
                    self.pause(connection, &channel, &reason).await?;
                    now + spacing
                } else {
                    retry_later(connection, &ids, *status, words).await?;
                    now + jobs::backoff(attempts)
                }
            }
        };

        diesel::update(staff_channels::table.find(channel.id))
            .set(staff_channels::next_send_at.eq(Some(next_send_at)))
            .execute(connection)
            .await?;

        // A run taken over while this one posted leaves what is next to the
        // run that took over.
        if channel.run_id != Some(post.run) {
            return Ok(());
        }
        if has_waiting(connection, channel.id).await? {
            schedule(connection, channel.id, next_send_at.max(now), now).await
        } else {
            idle(connection, channel.id).await
        }
    }

    /// Pauses `channel` for `reason`, and tells its operators once.
    ///
    /// Recorded in the audit log as the system's act, and announced as one
    /// notice naming the channel and linking to the staff channels screen. A
    /// channel already paused is left as it is, so its operators hear once.
    async fn pause(
        &self,
        connection: &mut AsyncPgConnection,
        channel: &ChannelRow,
        reason: &str,
    ) -> QueryResult<()> {
        if !channel.active {
            return Ok(());
        }
        let reason = clip(reason);
        tracing::warn!(
            staff_channel.id = %channel.id,
            staff_channel.reason = %reason,
            "paused a staff channel: {{staff_channel.reason}}",
        );

        diesel::update(staff_channels::table.find(channel.id))
            .set((
                staff_channels::active.eq(false),
                staff_channels::pause_reason.eq(Some(&reason)),
            ))
            .execute(connection)
            .await?;
        audit::record(
            connection,
            &audit::Context::system(),
            &audit::Event::new(audit::STAFF_CHANNEL_PAUSED, SUBJECT)
                .subject(channel.id)
                .label(&channel.name)
                .changes(audit::Changes::new().field("active", true, false)),
        )
        .await?;

        let title = format!("The staff channel {} was paused", channel.name);
        let operators =
            notifications::platform_operators(connection, &self.inner.roles, Action::Read, SUBJECT)
                .await?;
        for user_id in operators {
            notifications::notify(
                connection,
                NewNotification {
                    user_id,
                    team_id: None,
                    kind: notifications::STAFF_CHANNEL_PAUSED,
                    title: &title,
                    body: Some(&reason),
                    href: Some(&self.inner.notification_href),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Records how the service answered against the channel's address, as GitHub's are.
    ///
    /// Bookkeeping that must not fail the delivery it describes: a write that
    /// cannot be made is logged. Only an answer about the address is a
    /// verdict; a rate limit, an outage, or a refused message says nothing
    /// about it.
    async fn record_verdict(&self, channel_id: Uuid, address: &Secret, outcome: &Outcome) {
        let verdict = match outcome {
            Outcome::Accepted { .. } => Verdict::Working { expires_at: None },
            Outcome::Refused { status, words } => {
                Verdict::Refused(format!("answered {status}: {words}"))
            }
            Outcome::RateLimited { .. }
            | Outcome::Rejected { .. }
            | Outcome::Failed { .. }
            | Outcome::Unusable { .. } => return,
        };
        let name = credential_name(channel_id);
        if let Err(error) = self
            .inner
            .credentials
            .record(&name, address.expose(), &verdict)
            .await
        {
            tracing::warn!(
                staff_channel.id = %channel_id,
                error.message = %error,
                "how a staff channel's service answered could not be recorded: {{error.message}}",
            );
        }
    }
}

/// Decides what this run posts, under the channel's lock, or queues the run that will.
async fn plan(
    connection: &mut AsyncPgConnection,
    events: &Events,
    job: &DeliverStaffChannel,
    now: DateTime<Utc>,
) -> QueryResult<Option<Post>> {
    let Some(channel) = lock(connection, job.staff_channel_id).await? else {
        tracing::debug!(
            staff_channel.id = %job.staff_channel_id,
            "a delivery run found its staff channel removed; nothing to post",
        );
        return Ok(None);
    };

    // Only a run posts. A nudge (an event, or a test) makes sure a run is
    // queued for when something is due, and ends: a run's job carries its own
    // id, so the queue's retry of a run that failed part way resumes it,
    // where a retried nudge would find its run under way and do nothing.
    let run = match (job.run, channel.run_id) {
        (Some(run), Some(current)) if run == current => Some(run),
        (Some(_superseded), _) => {
            tracing::debug!(
                staff_channel.id = %channel.id,
                "a delivery run was superseded by a newer one; leaving it to that run",
            );
            return Ok(None);
        }
        // A run due or posting now reaches whatever this nudge announced: the
        // rows committed before the nudge could run.
        (None, Some(_current))
            if channel
                .run_due_at
                .is_some_and(|due| due <= now && due > now - RUN_STALE_AFTER) =>
        {
            return Ok(None);
        }
        (None, _) => None,
    };

    let mut waiting = waiting(connection, channel.id).await?;
    if !channel.active {
        // A paused channel receives nothing new; what was waiting is dropped,
        // and only a test an operator asked for still goes.
        let dropped: Vec<Uuid> = waiting
            .iter()
            .filter(|row| row.event_type != TEST_EVENT)
            .map(|row| row.id)
            .collect();
        if !dropped.is_empty() {
            diesel::update(
                staff_channel_deliveries::table
                    .filter(staff_channel_deliveries::id.eq_any(&dropped)),
            )
            .set((
                staff_channel_deliveries::status.eq(DeliveryStatus::Skipped.as_str()),
                staff_channel_deliveries::last_error.eq(Some("Not sent: the channel was paused.")),
            ))
            .execute(connection)
            .await?;
        }
        waiting.retain(|row| row.event_type == TEST_EVENT);
    }

    let last_sent = last_sent(connection, channel.id, &waiting).await?;
    let Some(choice) = choose(&waiting, &last_sent, now) else {
        // Nothing waits. A run ends the channel's chain; a nudge leaves any
        // run queued for later to find the same.
        if run.is_some() {
            idle(connection, channel.id).await?;
        }
        return Ok(None);
    };
    // The channel's pacing holds whatever is chosen until it allows a post.
    let due = channel
        .next_send_at
        .map_or(choice.due, |ready_at| ready_at.max(choice.due));

    let Some(run) = run.filter(|_run| due <= now) else {
        // A run a nudge found queued for no later than this posts it then, so
        // a burst's nudges queue one run between them rather than one each;
        // one queued for later (a burst's minute, a backoff) gives way, since
        // what just arrived may be due sooner.
        let queued = channel
            .run_id
            .and(channel.run_due_at)
            .filter(|queued| job.run.is_none() && *queued > now);
        if queued.is_none_or(|queued| queued > due) {
            schedule(connection, channel.id, due.max(now), now).await?;
        }
        return Ok(None);
    };

    // Under way from here: a nudge arriving while this posts leaves its rows
    // to this run, which looks for more once the post is settled.
    diesel::update(staff_channels::table.find(channel.id))
        .set(staff_channels::run_due_at.eq(Some(now)))
        .execute(connection)
        .await?;

    let chosen: Vec<DeliveryRow> = choice.rows.into_iter().cloned().collect();
    // Events of a kind not declared any more still go, under their own name;
    // only the label a summary shows depends on the declaration.
    if chosen.len() > 1 {
        tracing::debug!(
            staff_channel.id = %channel.id,
            staff_channel.event = %events.label(&chosen[0].event_type),
            staff_channel.folded = chosen.len(),
            "folding {{staff_channel.folded}} events into one summary",
        );
    }
    Ok(Some(Post {
        run,
        channel,
        rows: chosen,
    }))
}

/// What a run posts next: the rows, and when they are due.
#[derive(Debug)]
struct Choice<'a> {
    due: DateTime<Utc>,
    rows: Vec<&'a DeliveryRow>,
}

/// Picks the next message from `waiting` (oldest first), given when each kind last went.
///
/// Each kind of event is a queue of its own. When its oldest waiting row
/// arrived within [`FOLD_WINDOW`] of the last one of its kind posted, the kind
/// is held: it is due when that window closes, and everything of it waiting
/// then goes together, folded into one summary when there is more than one.
/// It stays held however late its run comes, so a burst is summarized even
/// when the run that posts it is overdue. Otherwise the kind is due now and
/// its oldest row goes alone, which is what opens the next window. A test is
/// never held. The kind due soonest wins, and of kinds due together the one
/// whose oldest row arrived first.
fn choose<'a>(
    waiting: &'a [DeliveryRow],
    last_sent: &HashMap<String, DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<Choice<'a>> {
    let mut kinds: Vec<(&str, Vec<&'a DeliveryRow>)> = Vec::new();
    for row in waiting {
        match kinds
            .iter_mut()
            .find(|(kind, _rows)| *kind == row.event_type)
        {
            Some((_kind, rows)) => rows.push(row),
            None => kinds.push((&row.event_type, vec![row])),
        }
    }

    kinds
        .into_iter()
        .map(|(kind, rows)| {
            let oldest = rows.as_slice().first().map(|row| row.created_at);
            let held_until = last_sent
                .get(kind)
                .map(|last| *last + FOLD_WINDOW)
                .filter(|closes| {
                    kind != TEST_EVENT && oldest.is_some_and(|oldest| oldest < *closes)
                });
            match held_until {
                Some(closes) => Choice { due: closes, rows },
                None => Choice {
                    due: now,
                    rows: rows.into_iter().take(1).collect(),
                },
            }
        })
        .min_by_key(|choice| {
            let oldest = choice.rows.as_slice().first().map(|row| row.created_at);
            (choice.due, oldest)
        })
}

/// The message for `rows`: one event's own, or a summary of a burst of one kind.
///
/// Not yet redacted; the caller passes it through [`redact`] whole.
fn compose(events: &Events, rows: &[DeliveryRow]) -> ChatMessage {
    let [first, ..] = rows else {
        return ChatMessage::new("Nothing to report");
    };
    if rows.len() == 1 {
        return events.render(&first.event_type, &first.payload);
    }

    let label = events.label(&first.event_type);
    let mut lines: Vec<String> = rows
        .iter()
        .take(SUMMARY_LINES)
        .map(|row| {
            events
                .render(&row.event_type, &row.payload)
                .title()
                .to_owned()
        })
        .collect();
    let unnamed = rows.len().saturating_sub(SUMMARY_LINES);
    if unnamed > 0 {
        lines.push(format!("and {unnamed} more"));
    }
    ChatMessage::new(format!("{label}: {} more in the last minute", rows.len()))
        .body(lines.join("\n"))
}

/// Reads a service's answer as an [`Outcome`].
///
/// Slack answers `400` for a malformed message and `403`, `404`, or `410` for
/// an address it no longer takes (`invalid_token`, `action_prohibited`,
/// `no_service`, `channel_not_found`, `channel_is_archived`); Discord answers
/// `401` and `404` for a webhook whose token is wrong or which was deleted.
/// Both answer `429` with `Retry-After` when a channel is posted to too fast,
/// and Discord reports how much of its bucket is left in `X-RateLimit-*`.
fn classify(status: StatusCode, headers: &HeaderMap, words: &str) -> Outcome {
    let code = i32::from(status.as_u16());
    let words = clip(words.trim());
    if status.is_success() {
        return Outcome::Accepted {
            status: code,
            wait: bucket_wait(headers),
        };
    }
    match status {
        StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited {
            retry_after: retry_after(headers).unwrap_or(DEFAULT_RETRY_AFTER),
        },
        StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND
        | StatusCode::GONE => Outcome::Refused {
            status: code,
            words: with_status(code, words),
        },
        StatusCode::BAD_REQUEST
        | StatusCode::PAYLOAD_TOO_LARGE
        | StatusCode::UNPROCESSABLE_ENTITY => Outcome::Rejected {
            status: Some(code),
            words: with_status(code, words),
        },
        _ => Outcome::Failed {
            status: Some(code),
            words: with_status(code, words),
        },
    }
}

/// `words` from an answer of `status`, or the status alone when it said nothing.
fn with_status(status: i32, words: String) -> String {
    if words.is_empty() {
        return format!("The service answered {status}.");
    }
    words
}

/// How long a `429` asks for, from `Retry-After` in seconds (Discord sends a fraction).
fn retry_after(headers: &HeaderMap) -> Option<TimeDelta> {
    let seconds = headers.get(RETRY_AFTER)?.to_str().ok()?;
    seconds_as_wait(seconds)
}

/// A count of seconds as a service writes it (`2`, or Discord's `1.5`), held to the longest wait.
///
/// `None` for anything that is not a finite, non-negative number of seconds.
fn seconds_as_wait(seconds: &str) -> Option<TimeDelta> {
    let seconds: f64 = seconds.trim().parse().ok()?;
    let wait = Duration::try_from_secs_f64(seconds).ok()?;
    Some(TimeDelta::from_std(wait).map_or(MAX_RETRY_AFTER, |wait| wait.min(MAX_RETRY_AFTER)))
}

/// How long Discord's bucket asks for once a post spent its last request.
///
/// Discord answers every post with `X-RateLimit-Remaining` and
/// `X-RateLimit-Reset-After`; at none remaining, the next post waits for the
/// reset. Slack sends neither, and waits nothing here.
fn bucket_wait(headers: &HeaderMap) -> TimeDelta {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let spent = header("x-ratelimit-remaining").is_some_and(|remaining| remaining.trim() == "0");
    if !spent {
        return TimeDelta::zero();
    }
    header("x-ratelimit-reset-after")
        .and_then(seconds_as_wait)
        .unwrap_or_default()
}

/// What a service's answer or a failure says, cut to fit a row and redacted.
fn clip(words: &str) -> String {
    redact(words).chars().take(MAX_ERROR_LENGTH).collect()
}

/// What each service is called in a channel's pause reason.
const fn service(kind: Kind) -> &'static str {
    match kind {
        Kind::Slack => "Slack",
        Kind::Discord => "Discord",
    }
}

/// The channel's row, locked until the transaction ends.
///
/// `FOR NO KEY UPDATE` rather than `FOR UPDATE`: an event's delivery row
/// references the channel, and inserting it takes a key-share lock on the
/// channel's row, which `FOR UPDATE` would make wait. Nothing here changes the
/// key, so a delivery run never holds up the sign-up or the filing whose
/// transaction is emitting an event.
pub(super) async fn lock(
    connection: &mut AsyncPgConnection,
    channel_id: Uuid,
) -> QueryResult<Option<ChannelRow>> {
    staff_channels::table
        .find(channel_id)
        .select(ChannelRow::as_select())
        .for_no_key_update()
        .first(connection)
        .await
        .optional()
}

/// The channel's deliveries still to post, oldest first.
async fn waiting(
    connection: &mut AsyncPgConnection,
    channel_id: Uuid,
) -> QueryResult<Vec<DeliveryRow>> {
    staff_channel_deliveries::table
        .filter(staff_channel_deliveries::staff_channel_id.eq(channel_id))
        .filter(staff_channel_deliveries::status.eq_any([
            DeliveryStatus::Pending.as_str(),
            DeliveryStatus::Failed.as_str(),
        ]))
        .order((
            staff_channel_deliveries::created_at.asc(),
            staff_channel_deliveries::id.asc(),
        ))
        .select(DeliveryRow::as_select())
        .load(connection)
        .await
}

/// Whether the channel has anything still to post.
async fn has_waiting(connection: &mut AsyncPgConnection, channel_id: Uuid) -> QueryResult<bool> {
    diesel::select(diesel::dsl::exists(
        staff_channel_deliveries::table
            .filter(staff_channel_deliveries::staff_channel_id.eq(channel_id))
            .filter(staff_channel_deliveries::status.eq_any([
                DeliveryStatus::Pending.as_str(),
                DeliveryStatus::Failed.as_str(),
            ])),
    ))
    .get_result(connection)
    .await
}

/// When each kind of event in `waiting` last reached the channel.
///
/// Only sends from a window before the oldest waiting row on are read: an
/// earlier one cannot hold any waiting row back.
async fn last_sent(
    connection: &mut AsyncPgConnection,
    channel_id: Uuid,
    waiting: &[DeliveryRow],
) -> QueryResult<HashMap<String, DateTime<Utc>>> {
    let Some(oldest) = waiting.first().map(|row| row.created_at) else {
        return Ok(HashMap::new());
    };
    let kinds: Vec<&str> = waiting.iter().map(|row| row.event_type.as_str()).collect();
    let sent: Vec<(String, Option<DateTime<Utc>>)> = staff_channel_deliveries::table
        .filter(staff_channel_deliveries::staff_channel_id.eq(channel_id))
        .filter(staff_channel_deliveries::event_type.eq_any(&kinds))
        .filter(staff_channel_deliveries::sent_at.gt(oldest - FOLD_WINDOW))
        .group_by(staff_channel_deliveries::event_type)
        .select((
            staff_channel_deliveries::event_type,
            max(staff_channel_deliveries::sent_at),
        ))
        .load(connection)
        .await?;
    Ok(sent
        .into_iter()
        .filter_map(|(kind, last)| last.map(|last| (kind, last)))
        .collect())
}

/// Queues the channel's next run for `due`, superseding any run already queued.
async fn schedule(
    connection: &mut AsyncPgConnection,
    channel_id: Uuid,
    due: DateTime<Utc>,
    now: DateTime<Utc>,
) -> QueryResult<()> {
    let run = Uuid::new_v4();
    diesel::update(staff_channels::table.find(channel_id))
        .set((
            staff_channels::run_id.eq(Some(run)),
            staff_channels::run_due_at.eq(Some(due)),
        ))
        .execute(connection)
        .await?;
    let delay = (due - now).to_std().unwrap_or_default();
    let job = DeliverStaffChannel {
        staff_channel_id: channel_id,
        run: Some(run),
    };
    jobs::enqueue_in(connection, &job, delay)
        .await
        .map_err(|error| diesel::result::Error::QueryBuilderError(Box::new(error)))?;
    Ok(())
}

/// Marks the channel as having no run under way: the next nudge starts one.
async fn idle(connection: &mut AsyncPgConnection, channel_id: Uuid) -> QueryResult<()> {
    diesel::update(staff_channels::table.find(channel_id))
        .set((
            staff_channels::run_id.eq(None::<Uuid>),
            staff_channels::run_due_at.eq(None::<DateTime<Utc>>),
        ))
        .execute(connection)
        .await?;
    Ok(())
}

/// Marks `ids` accepted at `now`, `sent_as` sent alone or folded into a summary.
async fn mark_sent(
    connection: &mut AsyncPgConnection,
    ids: &[Uuid],
    sent_as: DeliveryStatus,
    status: i32,
    now: DateTime<Utc>,
) -> QueryResult<()> {
    diesel::update(
        staff_channel_deliveries::table.filter(staff_channel_deliveries::id.eq_any(ids)),
    )
    .set((
        staff_channel_deliveries::status.eq(sent_as.as_str()),
        staff_channel_deliveries::attempts.eq(staff_channel_deliveries::attempts + 1),
        staff_channel_deliveries::response_status.eq(Some(status)),
        staff_channel_deliveries::last_error.eq(None::<String>),
        staff_channel_deliveries::sent_at.eq(Some(now)),
    ))
    .execute(connection)
    .await?;
    Ok(())
}

/// Marks `ids` failed with another post coming, each spending one attempt.
async fn retry_later(
    connection: &mut AsyncPgConnection,
    ids: &[Uuid],
    status: Option<i32>,
    words: &str,
) -> QueryResult<()> {
    diesel::update(
        staff_channel_deliveries::table.filter(staff_channel_deliveries::id.eq_any(ids)),
    )
    .set((
        staff_channel_deliveries::status.eq(DeliveryStatus::Failed.as_str()),
        staff_channel_deliveries::attempts.eq(staff_channel_deliveries::attempts + 1),
        staff_channel_deliveries::response_status.eq(status),
        staff_channel_deliveries::last_error.eq(Some(words)),
    ))
    .execute(connection)
    .await?;
    Ok(())
}

/// Marks `ids` dead: they will not be posted again.
async fn give_up(
    connection: &mut AsyncPgConnection,
    ids: &[Uuid],
    status: Option<i32>,
    words: &str,
) -> QueryResult<()> {
    diesel::update(
        staff_channel_deliveries::table.filter(staff_channel_deliveries::id.eq_any(ids)),
    )
    .set((
        staff_channel_deliveries::status.eq(DeliveryStatus::Dead.as_str()),
        staff_channel_deliveries::attempts.eq(staff_channel_deliveries::attempts + 1),
        staff_channel_deliveries::response_status.eq(status),
        staff_channel_deliveries::last_error.eq(Some(words)),
    ))
    .execute(connection)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::{DateTime, TimeDelta, TimeZone, Utc};
    use reqwest::StatusCode;
    use reqwest::header::{HeaderMap, HeaderValue};
    use serde_json::json;
    use uuid::Uuid;

    use super::{
        DeliverStaffChannel, DeliveryRow, FOLD_WINDOW, MAX_RETRY_AFTER, Outcome, QUEUE,
        SUMMARY_LINES, choose, classify, compose,
    };
    use crate::jobs::Job;
    use crate::staff_channels::events::{ACCOUNT_SIGNED_UP, Events, RELEASE_LIVE, TEST_EVENT};

    fn at(seconds: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 7, 12, 0, 0)
            .single()
            .expect("a valid moment")
            + TimeDelta::seconds(seconds)
    }

    fn row(event_type: &str, created: i64) -> DeliveryRow {
        DeliveryRow {
            id: Uuid::new_v4(),
            event_type: event_type.to_owned(),
            payload: json!({ "email_domain": format!("example{created}.com") }),
            status: "pending".to_owned(),
            attempts: 0,
            response_status: None,
            last_error: None,
            sent_at: None,
            created_at: at(created),
        }
    }

    #[test]
    fn the_first_of_a_burst_goes_alone_and_at_once() {
        let waiting = [row(ACCOUNT_SIGNED_UP, 0), row(ACCOUNT_SIGNED_UP, 1)];

        let choice = choose(&waiting, &HashMap::new(), at(2)).expect("something is due");

        assert_eq!(choice.due, at(2));
        assert_eq!(choice.rows.len(), 1);
        assert_eq!(choice.rows[0].id, waiting[0].id);
    }

    #[test]
    fn the_rest_of_a_burst_waits_for_the_window_and_goes_together() {
        let waiting = [
            row(ACCOUNT_SIGNED_UP, 1),
            row(ACCOUNT_SIGNED_UP, 2),
            row(ACCOUNT_SIGNED_UP, 3),
        ];
        let last_sent = HashMap::from([(ACCOUNT_SIGNED_UP.to_owned(), at(0))]);

        let choice = choose(&waiting, &last_sent, at(5)).expect("something is due");

        assert_eq!(choice.due, at(0) + FOLD_WINDOW, "it waits for the window");
        assert_eq!(choice.rows.len(), 3, "and folds everything that waited");
    }

    #[test]
    fn a_burst_whose_run_comes_late_is_still_one_summary() {
        let waiting = [row(ACCOUNT_SIGNED_UP, 1), row(ACCOUNT_SIGNED_UP, 2)];
        let last_sent = HashMap::from([(ACCOUNT_SIGNED_UP.to_owned(), at(0))]);

        let choice = choose(&waiting, &last_sent, at(90)).expect("something is due");

        assert!(choice.due <= at(90), "the summary is due at once");
        assert_eq!(choice.rows.len(), 2, "and still folds the burst");
    }

    #[test]
    fn an_event_after_a_quiet_minute_goes_alone() {
        let waiting = [row(ACCOUNT_SIGNED_UP, 70), row(ACCOUNT_SIGNED_UP, 71)];
        let last_sent = HashMap::from([(ACCOUNT_SIGNED_UP.to_owned(), at(0))]);

        let choice = choose(&waiting, &last_sent, at(72)).expect("something is due");

        assert_eq!(choice.due, at(72));
        assert_eq!(
            choice.rows.len(),
            1,
            "the first after the window opens the next"
        );
    }

    #[test]
    fn another_kind_is_not_held_back_by_a_burst() {
        let waiting = [row(ACCOUNT_SIGNED_UP, 1), row(RELEASE_LIVE, 2)];
        let last_sent = HashMap::from([(ACCOUNT_SIGNED_UP.to_owned(), at(0))]);

        let choice = choose(&waiting, &last_sent, at(5)).expect("something is due");

        assert_eq!(choice.due, at(5));
        assert_eq!(choice.rows[0].event_type, RELEASE_LIVE);
    }

    #[test]
    fn a_test_is_never_folded() {
        let waiting = [row(TEST_EVENT, 1), row(TEST_EVENT, 2)];
        let last_sent = HashMap::from([(TEST_EVENT.to_owned(), at(0))]);

        let choice = choose(&waiting, &last_sent, at(5)).expect("something is due");

        assert_eq!(choice.due, at(5));
        assert_eq!(choice.rows.len(), 1);
    }

    #[test]
    fn a_summary_counts_the_burst_and_names_its_first_events() {
        let rows: Vec<DeliveryRow> = (0..12)
            .map(|second| row(ACCOUNT_SIGNED_UP, second))
            .collect();

        let message = compose(&Events::framework(), &rows);

        assert_eq!(message.title(), "Sign-up: 12 more in the last minute");
        let slack = message.to_slack();
        let body = slack["blocks"][1]["text"]["text"].as_str().expect("a body");
        assert_eq!(body.lines().count(), SUMMARY_LINES + 1, "{body}");
        assert!(body.ends_with("and 2 more"), "{body}");
    }

    #[test]
    fn answers_are_read_as_the_two_services_mean_them() {
        let none = HeaderMap::new();
        assert!(matches!(
            classify(StatusCode::NO_CONTENT, &none, ""),
            Outcome::Accepted { status: 204, .. }
        ));
        assert!(matches!(
            classify(StatusCode::NOT_FOUND, &none, "no_service"),
            Outcome::Refused { status: 404, ref words } if words == "no_service"
        ));
        assert!(matches!(
            classify(StatusCode::BAD_REQUEST, &none, "invalid_payload"),
            Outcome::Rejected {
                status: Some(400),
                ..
            }
        ));
        assert!(matches!(
            classify(StatusCode::BAD_GATEWAY, &none, ""),
            Outcome::Failed { status: Some(502), ref words } if words == "The service answered 502."
        ));

        let mut limited = HeaderMap::new();
        limited.insert("retry-after", HeaderValue::from_static("1.5"));
        assert_eq!(
            classify(StatusCode::TOO_MANY_REQUESTS, &limited, ""),
            Outcome::RateLimited {
                retry_after: TimeDelta::milliseconds(1500)
            },
        );
        limited.insert("retry-after", HeaderValue::from_static("86400"));
        assert_eq!(
            classify(StatusCode::TOO_MANY_REQUESTS, &limited, ""),
            Outcome::RateLimited {
                retry_after: MAX_RETRY_AFTER
            },
            "a day's wait is held to the most a channel is silenced for",
        );

        let mut spent = HeaderMap::new();
        spent.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        spent.insert("x-ratelimit-reset-after", HeaderValue::from_static("2.25"));
        assert_eq!(
            classify(StatusCode::NO_CONTENT, &spent, ""),
            Outcome::Accepted {
                status: 204,
                wait: TimeDelta::milliseconds(2250)
            },
        );
    }

    #[test]
    fn a_refusal_quoting_a_secret_is_redacted_before_it_is_kept() {
        let outcome = classify(
            StatusCode::FORBIDDEN,
            &HeaderMap::new(),
            "invalid_token for ada@example.com",
        );

        let Outcome::Refused { words, .. } = outcome else {
            panic!("a 403 refuses the address: {outcome:?}");
        };
        assert!(!words.contains("ada@example.com"), "{words}");
    }

    #[test]
    fn the_job_is_namespaced_and_runs_on_its_own_queue() {
        assert!(DeliverStaffChannel::KIND.starts_with("anubis."));
        assert_eq!(DeliverStaffChannel::QUEUE, QUEUE);
        assert_ne!(QUEUE, crate::webhooks::QUEUE);
    }
}
