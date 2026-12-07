//! The operator surface: the staff channels, their events, a test, and each one's log.
//!
//! [`router`] returns the routes an application mounts under `/platform`,
//! behind [`crate::guard::layer`]. Every route takes a [`PlatformMember`] and
//! asks it for the action on [`SUBJECT`], so an account without a platform
//! role is answered `404` and an operator without the grant `403`:
//!
//! | Route | Grant | What it does |
//! |---|---|---|
//! | `GET /staff-channels` | `read` | Every channel, its address shown with the token hidden |
//! | `GET /staff-channel-events` | `read` | The events a channel may subscribe to |
//! | `POST /staff-channels` | `create` | Adds a channel, sealing its address |
//! | `GET /staff-channels/{id}` | `read` | One channel |
//! | `PATCH /staff-channels/{id}` | `update` | Renames, changes events or address, pauses or resumes |
//! | `DELETE /staff-channels/{id}` | `destroy` | Removes it, its log, and its address |
//! | `POST /staff-channels/{id}/test` | `update` | Queues a test message |
//! | `GET /staff-channels/{id}/deliveries` | `read` | Its delivery log, newest first |

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use uuid::Uuid;

use super::SUBJECT;
use super::channel::StaffChannel;
use super::channels::{NewStaffChannel, StaffChannelDelivery, StaffChannelUpdate, StaffChannels};
use crate::audit;
use crate::guard::PlatformMember;
use crate::http::{ApiError, ListParams};
use crate::roles::Action;

/// Returns the staff channel routes, to mount under `/platform`.
///
/// ```ignore
/// .nest("/platform", anubis::staff_channels::router(staff_channels.clone()))
/// ```
pub fn router(staff_channels: StaffChannels) -> Router {
    Router::new()
        .route("/staff-channels", get(list).post(create))
        .route("/staff-channel-events", get(events))
        .route(
            "/staff-channels/{channel_id}",
            get(find).patch(update).delete(remove),
        )
        .route("/staff-channels/{channel_id}/test", post(send_test))
        .route("/staff-channels/{channel_id}/deliveries", get(deliveries))
        .with_state(staff_channels)
}

#[derive(Serialize)]
struct ChannelsBody {
    staff_channels: Vec<StaffChannel>,
}

#[derive(Serialize)]
struct ChannelBody {
    staff_channel: StaffChannel,
}

/// One event a channel may subscribe to, as the settings screen lists it.
#[derive(Serialize)]
struct EventView<'a> {
    event_type: &'a str,
    label: &'a str,
    description: &'a str,
}

#[derive(Serialize)]
struct EventsBody<'a> {
    events: Vec<EventView<'a>>,
}

#[derive(Serialize)]
struct DeliveryBody {
    delivery: StaffChannelDelivery,
}

async fn list(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Read, SUBJECT)?;
    Ok(Json(ChannelsBody {
        staff_channels: staff_channels.list().await?,
    }))
}

async fn events(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Read, SUBJECT)?;
    let events = staff_channels
        .events()
        .iter()
        .map(|declared| EventView {
            event_type: declared.event_type(),
            label: declared.label(),
            description: declared.description(),
        })
        .collect();
    Ok(Json(EventsBody { events }).into_response())
}

async fn create(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
    context: audit::Context,
    Json(body): Json<NewStaffChannel>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Create, SUBJECT)?;
    let staff_channel = staff_channels
        .create(&context.by(&operator.user), body)
        .await?;
    Ok((StatusCode::CREATED, Json(ChannelBody { staff_channel })))
}

async fn find(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
    Path(channel_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Read, SUBJECT)?;
    Ok(Json(ChannelBody {
        staff_channel: staff_channels.find(channel_id).await?,
    }))
}

async fn update(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
    context: audit::Context,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<StaffChannelUpdate>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Update, SUBJECT)?;
    let staff_channel = staff_channels
        .update(&context.by(&operator.user), channel_id, body)
        .await?;
    Ok(Json(ChannelBody { staff_channel }))
}

async fn remove(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
    context: audit::Context,
    Path(channel_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Destroy, SUBJECT)?;
    staff_channels
        .delete(&context.by(&operator.user), channel_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn send_test(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
    Path(channel_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Update, SUBJECT)?;
    let delivery = staff_channels.send_test(channel_id).await?;
    Ok((StatusCode::ACCEPTED, Json(DeliveryBody { delivery })))
}

async fn deliveries(
    State(staff_channels): State<StaffChannels>,
    operator: PlatformMember,
    Path(channel_id): Path<Uuid>,
    Query(params): Query<ListParams>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Read, SUBJECT)?;
    Ok(Json(staff_channels.deliveries(channel_id, &params).await?))
}
