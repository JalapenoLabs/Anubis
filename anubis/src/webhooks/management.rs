//! The team-facing webhook screens: subscriptions, their delivery log, and the event list.
//!
//! [`router`] and [`router_with`] return the routes an application mounts
//! beside platform applications under `/developers`. Every route is
//! team-scoped through the [`TeamMember`] guard, and every route that reads or
//! changes a subscription additionally requires the admin role, for the same
//! reason platform applications do: a subscription decides where a team's
//! records are sent, which is an administrative decision, not an editorial
//! one. The list of events a team may subscribe to is open to every member,
//! because it describes the application rather than the team.
//!
//! The routes are a thin layer over [`Endpoints`], which is where the rules
//! live, so an application's own routes over the same calls behave exactly as
//! these do.
//!
//! A signing secret leaves the server exactly once, in the create response. A
//! team that loses one deletes the endpoint and creates another; there is no
//! rotation endpoint, because rotating in place would silently break every
//! receiver until its operator noticed.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::delivery::WebhookDelivery;
use super::endpoint::{Format, Resource, WebhookEndpoint};
use super::endpoints::{EndpointUpdate, Endpoints, NewEndpoint, Scope};
use super::events::EventType;
use super::options::Options;
use crate::config::AppConfig;
use crate::db::DbPool;
use crate::guard::TeamMember;
use crate::http::{ApiError, ListParams};
use crate::roles::RoleSet;

/// Returns the webhook subscription and debugging routes.
///
/// Mount it where platform applications are mounted:
///
/// ```ignore
/// .nest("/developers", anubis::api::management::router(pool.clone(), roles.clone()))
/// .nest("/developers", anubis::webhooks::router(pool.clone(), roles.clone(), &config))
/// ```
///
/// An application that declares events or gates endpoints calls
/// [`router_with`] instead.
pub fn router(pool: DbPool, roles: RoleSet, config: &AppConfig) -> Router {
    router_with(pool, roles, config, Options::default())
}

/// Returns the webhook routes under the application's declared events and gate.
///
/// Everything [`router`] says holds here; `options` adds what the application
/// declared, and [`Options::default`] is [`router`] exactly. Give the
/// application's [`super::Deliverer`] the same options, so an event reads in a
/// channel the way it was declared.
pub fn router_with(pool: DbPool, roles: RoleSet, config: &AppConfig, options: Options) -> Router {
    Router::new()
        .route("/teams/{team_id}/webhook-events", get(list_events))
        .route(
            "/teams/{team_id}/webhook-endpoints",
            get(list_endpoints).post(create_endpoint),
        )
        .route(
            "/teams/{team_id}/webhook-endpoints/{endpoint_id}",
            axum::routing::patch(update_endpoint).delete(delete_endpoint),
        )
        .route(
            "/teams/{team_id}/webhook-endpoints/{endpoint_id}/test",
            post(send_test),
        )
        .route(
            "/teams/{team_id}/webhook-endpoints/{endpoint_id}/deliveries",
            get(list_deliveries),
        )
        .route(
            "/teams/{team_id}/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver",
            post(redeliver),
        )
        .with_state(Endpoints::new(pool.clone(), config, options))
        .layer(crate::guard::layer(pool, roles))
}

/// A subscription request: an endpoint, optionally filtered to one record.
#[derive(Deserialize)]
struct CreateEndpointBody {
    #[serde(flatten)]
    endpoint: NewEndpoint,
    /// The kind of the record to filter to, given together with its id.
    resource_kind: Option<String>,
    /// The id of the record to filter to, given together with its kind.
    resource_id: Option<Uuid>,
}

/// Narrows a listing to the endpoints filtered to one record.
#[derive(Deserialize)]
struct ResourceQuery {
    resource_kind: Option<String>,
    resource_id: Option<Uuid>,
}

#[derive(Serialize)]
struct EndpointsBody {
    webhook_endpoints: Vec<WebhookEndpoint>,
}

#[derive(Serialize)]
struct EndpointBody {
    webhook_endpoint: WebhookEndpoint,
}

#[derive(Serialize)]
struct DeliveryBody {
    webhook_delivery: WebhookDelivery,
}

#[derive(Serialize)]
struct EventsBody<'a> {
    /// The events this application declares, in the order it declared them.
    webhook_events: Vec<&'a EventType>,
    /// The actions every model's lifecycle events end in.
    lifecycle_actions: [&'static str; 3],
    /// The formats an endpoint may take.
    formats: [Format; 3],
}

/// Any member may read the list: it describes the application, not the team.
async fn list_events(State(endpoints): State<Endpoints>, _member: TeamMember) -> Response {
    Json(EventsBody {
        webhook_events: endpoints.events().iter().collect(),
        lifecycle_actions: super::LIFECYCLE_ACTIONS,
        formats: [Format::Json, Format::Discord, Format::Slack],
    })
    .into_response()
}

async fn list_endpoints(
    State(endpoints): State<Endpoints>,
    member: TeamMember,
    Query(query): Query<ResourceQuery>,
) -> Result<impl IntoResponse, ApiError> {
    require_team_admin(&member)?;

    let scope = scope_for(member.team.id, query.resource_kind, query.resource_id)?;
    Ok(Json(EndpointsBody {
        webhook_endpoints: endpoints.list(&scope).await?,
    }))
}

async fn create_endpoint(
    State(endpoints): State<Endpoints>,
    member: TeamMember,
    Json(body): Json<CreateEndpointBody>,
) -> Result<impl IntoResponse, ApiError> {
    require_team_admin(&member)?;

    let scope = scope_for(member.team.id, body.resource_kind, body.resource_id)?;
    let created = endpoints.create(&scope, body.endpoint).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_endpoint(
    State(endpoints): State<Endpoints>,
    member: TeamMember,
    Path((_team_id, endpoint_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<EndpointUpdate>,
) -> Result<impl IntoResponse, ApiError> {
    require_team_admin(&member)?;

    let webhook_endpoint = endpoints
        .update(&Scope::team(member.team.id), endpoint_id, body)
        .await?;
    Ok(Json(EndpointBody { webhook_endpoint }))
}

async fn delete_endpoint(
    State(endpoints): State<Endpoints>,
    member: TeamMember,
    Path((_team_id, endpoint_id)): Path<(Uuid, Uuid)>,
) -> Result<impl IntoResponse, ApiError> {
    require_team_admin(&member)?;

    endpoints
        .delete(&Scope::team(member.team.id), endpoint_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn send_test(
    State(endpoints): State<Endpoints>,
    member: TeamMember,
    Path((_team_id, endpoint_id)): Path<(Uuid, Uuid)>,
) -> Result<impl IntoResponse, ApiError> {
    require_team_admin(&member)?;

    let webhook_delivery = endpoints
        .send_test(&Scope::team(member.team.id), endpoint_id)
        .await?;
    Ok((StatusCode::CREATED, Json(DeliveryBody { webhook_delivery })))
}

async fn list_deliveries(
    State(endpoints): State<Endpoints>,
    member: TeamMember,
    Path((_team_id, endpoint_id)): Path<(Uuid, Uuid)>,
    Query(params): Query<ListParams>,
) -> Result<impl IntoResponse, ApiError> {
    require_team_admin(&member)?;

    let page = endpoints
        .deliveries(&Scope::team(member.team.id), endpoint_id, &params)
        .await?;
    Ok(Json(page))
}

async fn redeliver(
    State(endpoints): State<Endpoints>,
    member: TeamMember,
    Path((_team_id, endpoint_id, delivery_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<impl IntoResponse, ApiError> {
    require_team_admin(&member)?;

    let webhook_delivery = endpoints
        .redeliver(&Scope::team(member.team.id), endpoint_id, delivery_id)
        .await?;
    Ok((StatusCode::CREATED, Json(DeliveryBody { webhook_delivery })))
}

/// The team's scope, narrowed to one record when a kind and an id are given.
///
/// Both or neither: a kind alone or an id alone names no record, and taking
/// either as "no filter" would subscribe an endpoint to far more than its
/// author asked for.
fn scope_for(
    team_id: Uuid,
    resource_kind: Option<String>,
    resource_id: Option<Uuid>,
) -> Result<Scope, ApiError> {
    match (resource_kind, resource_id) {
        (None, None) => Ok(Scope::team(team_id)),
        (Some(kind), Some(id)) => Resource::parse(&kind, id)
            .map(|resource| Scope::resource(team_id, resource))
            .ok_or_else(|| {
                ApiError::validation(
                    "A resource kind is a letter, then letters, digits, or underscores.",
                )
            }),
        _ => Err(ApiError::validation(
            "Give a resource kind and a resource id together, or neither.",
        )),
    }
}

/// A subscription decides where a team's records are sent, every model's
/// payload included, so it stays with the administrator role exactly as a
/// platform application does: a role that could subscribe an endpoint could
/// read through it what it may not read itself.
fn require_team_admin(member: &TeamMember) -> Result<(), ApiError> {
    member
        .access
        .require_administrator("manage webhook endpoints")
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use uuid::Uuid;

    use super::scope_for;

    #[test]
    fn a_resource_filter_takes_a_kind_and_an_id_together() {
        let team_id = Uuid::new_v4();
        let id = Uuid::new_v4();

        let scope = scope_for(team_id, None, None).expect("no filter is a team scope");
        assert_eq!(scope.filter(), None);

        let scope = scope_for(team_id, Some("server".to_owned()), Some(id))
            .expect("a kind and an id are a resource scope");
        assert_eq!(scope.filter().map(|resource| resource.id), Some(id));

        for (kind, id) in [
            (Some("server".to_owned()), None),
            (None, Some(id)),
            (Some("not a kind".to_owned()), Some(id)),
        ] {
            let refused = scope_for(team_id, kind, id).expect_err("must be refused");
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        }
    }
}
