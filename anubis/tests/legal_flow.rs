//! Legal documents and consent end to end, against a real Postgres database.
//!
//! Each narrative composes the framework's routers the way an application
//! does, then layers the legal catalog over them, so the gate is exercised
//! through the same extractors every real route resolves an account with. A
//! deploy that publishes a new version is two compositions over one database:
//! the same accounts, a newer catalog.
//!
//! Requires `DATABASE_URL`; without it the tests log a skip and pass. CI
//! always provides one.

mod support;

use std::net::SocketAddr;

use anubis::legal::{DocumentSet, LEGAL_ACCEPTANCE_REQUIRED, LEGAL_VERSION_OUTDATED};
use anubis::schema::{audit_events, cookie_consents, legal_document_acceptances, users};
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::{CONTENT_TYPE, COOKIE, USER_AGENT};
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use serde_json::{Value, json};
use support::{Harness, PASSWORD, TestDatabase, register, send, session_token};
use tower::ServiceExt;
use uuid::Uuid;

/// The catalog in force at first: the terms and the privacy notice require
/// acceptance, the cookie policy is agreed to through the banner.
const FIRST_PUBLICATION: &str = "
documents:
  - key: terms_and_conditions
    title: Terms and Conditions
    slug: terms-and-conditions
    summary: The agreement.
    version: 2026-12-01T00:00:00Z
    requires_acceptance: true
  - key: privacy_notice
    title: Privacy Notice
    slug: privacy-notice
    summary: The notice.
    version: 2026-12-01T00:00:00Z
    requires_acceptance: true
  - key: cookie_policy
    title: Cookie Policy
    slug: cookie-policy
    summary: The policy.
    version: 2026-12-01T00:00:00Z

cookies:
  policy: cookie_policy
  categories: [analytics, marketing]
";

/// The same catalog after a deploy that published a new privacy notice.
const SECOND_PUBLICATION: &str = "
documents:
  - key: terms_and_conditions
    title: Terms and Conditions
    slug: terms-and-conditions
    summary: The agreement.
    version: 2026-12-01T00:00:00Z
    requires_acceptance: true
  - key: privacy_notice
    title: Privacy Notice
    slug: privacy-notice
    summary: The notice.
    version: 2026-12-08T12:00:00Z
    requires_acceptance: true
  - key: cookie_policy
    title: Cookie Policy
    slug: cookie-policy
    summary: The policy.
    version: 2026-12-01T00:00:00Z

cookies:
  policy: cookie_policy
  categories: [analytics, marketing]
";

/// The browser the origin narratives sign up from.
const BROWSER: &str = "Mozilla/5.0 (X11; Linux x86_64) Firefox/155.0";

/// A route behind `CurrentUser`, standing for every route the gate covers.
const INBOX: &str = "/account/notifications";

/// The framework's routers with the legal catalog layered over them.
///
/// The origin layer trusts `x-forwarded-for`, as a deployment behind a proxy
/// does, so the address each record keeps is the one the proxy saw.
fn compose(harness: &Harness, catalog: &str) -> Router {
    let documents = DocumentSet::from_yaml(catalog).expect("the catalog must parse");
    let router = harness
        .router
        .clone()
        .nest("/account", anubis::legal::router(harness.pool.clone()))
        .layer(anubis::legal::layer(documents));

    let behind_proxy = anubis::config::AppConfig::from_lookup(|name| match name {
        "ANUBIS_ENV" => Some("test".to_owned()),
        "TRUSTED_PROXY_HEADER" => Some("x-forwarded-for".to_owned()),
        _ => None,
    })
    .expect("the test config must parse");
    anubis::server::origin::layer(router, &behind_proxy)
}

/// One acceptance, as a browser sends it.
fn acceptance(document: &str, version: &str) -> Value {
    json!({
        "document": document,
        "version": version,
        "accepted_at": "2026-12-08T16:41:09.512Z",
    })
}

/// What a sign-up under the first publication accepts.
fn first_acceptances() -> Value {
    json!([
        acceptance("terms_and_conditions", "2026-12-01T00:00:00Z"),
        acceptance("privacy_notice", "2026-12-01T00:00:00.000Z"),
    ])
}

/// Sends one JSON request the way a browser behind a proxy does.
async fn send_from_browser(
    router: &Router,
    method: &str,
    path: &str,
    body: Option<&Value>,
    session: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(USER_AGENT, BROWSER)
        .header("x-forwarded-for", "10.0.0.1, 203.0.113.5");
    if let Some(token) = session {
        builder = builder.header(COOKIE, format!("anubis_session={token}"));
    }
    let mut request = match body {
        Some(value) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(value).expect("the body serializes"),
            )),
        None => builder.body(Body::empty()),
    }
    .expect("the request builds");
    let peer: SocketAddr = "198.51.100.7:43210"
        .parse()
        .expect("a literal address parses");
    request.extensions_mut().insert(ConnectInfo(peer));

    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("the body collects")
        .to_bytes();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Registers through `router`, accepting `acceptances`, and answers the session.
async fn sign_up(router: &Router, email: &str, acceptances: &Value) -> String {
    let body = json!({ "email": email, "password": PASSWORD, "legal_acceptances": acceptances });
    let (status, headers, answer) =
        send_from_browser(router, "POST", "/auth/register", Some(&body), None).await;
    assert_eq!(status, StatusCode::CREATED, "body: {answer}");
    session_token(&headers)
}

/// The acceptance rows recorded for `email`, oldest first.
async fn acceptance_rows(harness: &Harness, email: &str) -> Vec<AcceptanceRow> {
    let mut connection = harness.pool.get().await.expect("a connection");
    legal_document_acceptances::table
        .filter(legal_document_acceptances::email.eq(email))
        .order(legal_document_acceptances::created_at.asc())
        .select((
            legal_document_acceptances::user_id,
            legal_document_acceptances::document,
            legal_document_acceptances::document_version,
            legal_document_acceptances::source,
            legal_document_acceptances::ip_address,
            legal_document_acceptances::user_agent,
        ))
        .load(&mut connection)
        .await
        .expect("the acceptances must be readable")
}

type AcceptanceRow = (
    Option<Uuid>,
    String,
    DateTime<Utc>,
    String,
    Option<String>,
    Option<String>,
);

#[tokio::test]
async fn a_sign_up_must_accept_every_required_document_and_records_where_it_came_from() {
    let Some(database) = TestDatabase::create("legal_flow_sign_up").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = compose(&harness, FIRST_PUBLICATION);
    let email = format!("sign-up-{}@legal.test", Uuid::new_v4());

    let missing = json!({ "email": email, "password": PASSWORD });
    let (status, _headers, body) =
        send_from_browser(&router, "POST", "/auth/register", Some(&missing), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body["code"], LEGAL_ACCEPTANCE_REQUIRED);

    let partial = json!({
        "email": email,
        "password": PASSWORD,
        "legal_acceptances": [acceptance("terms_and_conditions", "2026-12-01T00:00:00Z")],
    });
    let (status, _headers, body) =
        send_from_browser(&router, "POST", "/auth/register", Some(&partial), None).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "the privacy notice was left out: {body}"
    );

    let outdated = json!({
        "email": email,
        "password": PASSWORD,
        "legal_acceptances": [
            acceptance("terms_and_conditions", "2026-12-01T00:00:00Z"),
            acceptance("privacy_notice", "2026-11-01T00:00:00Z"),
        ],
    });
    let (status, _headers, body) =
        send_from_browser(&router, "POST", "/auth/register", Some(&outdated), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(body["code"], LEGAL_VERSION_OUTDATED);

    let session = sign_up(&router, &email, &first_acceptances()).await;

    let rows = acceptance_rows(&harness, &email).await;
    assert_eq!(
        rows.len(),
        2,
        "one row per document, never one for everything: {rows:?}"
    );
    let documents: Vec<&str> = rows.iter().map(|row| row.1.as_str()).collect();
    assert!(documents.contains(&"terms_and_conditions"));
    assert!(documents.contains(&"privacy_notice"));
    for (user_id, _document, version, source, ip_address, user_agent) in &rows {
        assert!(user_id.is_some());
        assert_eq!(version.to_rfc3339(), "2026-12-01T00:00:00+00:00");
        assert_eq!(source, "sign_up");
        assert_eq!(
            ip_address.as_deref(),
            Some("203.0.113.5"),
            "the address is the one the trusted proxy saw, not one the client wrote",
        );
        assert_eq!(user_agent.as_deref(), Some(BROWSER));
    }

    let (status, _headers, me) = send(&router, "GET", "/auth/me", None, Some(&session)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["user"]["pending_legal_documents"], json!([]));

    let (status, _headers, _body) = send(&router, "GET", INBOX, None, Some(&session)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an account that accepted everything passes the gate"
    );

    let mut connection = harness.pool.get().await.expect("a connection");
    let audited: i64 = audit_events::table
        .filter(audit_events::user_id.eq(rows[0].0.expect("the account exists")))
        .filter(audit_events::action.eq(anubis::audit::LEGAL_DOCUMENT_ACCEPTED))
        .count()
        .get_result(&mut connection)
        .await
        .expect("the audit log must be readable");
    assert_eq!(
        audited, 2,
        "each acceptance is in the account's own audit log"
    );
}

#[tokio::test]
async fn a_new_version_holds_every_signed_in_route_until_it_is_accepted() {
    let Some(database) = TestDatabase::create("legal_flow_new_version").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let before = compose(&harness, FIRST_PUBLICATION);
    let email = format!("returning-{}@legal.test", Uuid::new_v4());
    let session = sign_up(&before, &email, &first_acceptances()).await;
    let team_id = harness.bootstrapped_team(&session).await;

    // The deploy: the same accounts, a newer privacy notice.
    let after = compose(&harness, SECOND_PUBLICATION);

    for path in [
        INBOX.to_owned(),
        format!("/tenancy/teams/{team_id}/roles"),
        "/account/audit-events".to_owned(),
    ] {
        let (status, _headers, body) = send(&after, "GET", &path, None, Some(&session)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} is held: {body}");
        assert_eq!(body["code"], LEGAL_ACCEPTANCE_REQUIRED, "for {path}");
    }

    let (status, _headers, me) = send(&after, "GET", "/auth/me", None, Some(&session)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "reading itself is how the browser learns why"
    );
    assert_eq!(
        me["user"]["pending_legal_documents"],
        json!([{
            "key": "privacy_notice",
            "title": "Privacy Notice",
            "slug": "privacy-notice",
            "version": "2026-12-08T12:00:00Z",
        }]),
        "only the document with a new version is pending",
    );

    let stale = json!({ "acceptances": [acceptance("privacy_notice", "2026-12-01T00:00:00Z")] });
    let (status, _headers, body) = send(
        &after,
        "POST",
        "/account/legal/acceptances",
        Some(&stale),
        Some(&session),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "yesterday's text is never recorded: {body}"
    );
    assert_eq!(body["code"], LEGAL_VERSION_OUTDATED);

    let current = json!({ "acceptances": [acceptance("privacy_notice", "2026-12-08T12:00:00Z")] });
    let (status, _headers, body) = send_from_browser(
        &after,
        "POST",
        "/account/legal/acceptances",
        Some(&current),
        Some(&session),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["pending_legal_documents"], json!([]));

    let (status, _headers, _body) = send(&after, "GET", INBOX, None, Some(&session)).await;
    assert_eq!(status, StatusCode::OK, "accepting lifts the gate at once");

    let rows = acceptance_rows(&harness, &email).await;
    let latest = rows.last().expect("the new acceptance is recorded");
    assert_eq!(latest.1, "privacy_notice");
    assert_eq!(latest.2.to_rfc3339(), "2026-12-08T12:00:00+00:00");
    assert_eq!(latest.3, "prompt");
    assert_eq!(
        rows.len(),
        3,
        "the earlier acceptances stand beside the new one"
    );
}

#[tokio::test]
async fn an_account_the_gate_holds_can_still_leave() {
    let Some(database) = TestDatabase::create("legal_flow_leave").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let before = compose(&harness, FIRST_PUBLICATION);
    let email = format!("leaving-{}@legal.test", Uuid::new_v4());
    let session = sign_up(&before, &email, &first_acceptances()).await;
    let after = compose(&harness, SECOND_PUBLICATION);

    let (status, _headers, body) = send(
        &after,
        "DELETE",
        "/auth/account",
        Some(&json!({ "password": PASSWORD })),
        Some(&session),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "body: {body}");

    let rows = acceptance_rows(&harness, &email).await;
    assert_eq!(rows.len(), 2, "the evidence outlives the account");
    assert!(
        rows.iter().all(|row| row.0.is_none()),
        "the account link is cleared, and the copied email still names who it was",
    );
}

#[tokio::test]
async fn an_account_created_without_a_sign_up_form_meets_the_gate_first() {
    let Some(database) = TestDatabase::create("legal_flow_no_form").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let email = format!("no-form-{}@legal.test", Uuid::new_v4());

    // An account that accepted nothing, the way a first Google sign-in, an
    // operator invitation, or the seeded administrator arrives.
    let session = register(&harness.router, &email).await;
    let router = compose(&harness, FIRST_PUBLICATION);

    let (status, _headers, body) = send(&router, "GET", INBOX, None, Some(&session)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(body["code"], LEGAL_ACCEPTANCE_REQUIRED);

    let (_status, _headers, me) = send(&router, "GET", "/auth/me", None, Some(&session)).await;
    let pending: Vec<&str> = me["user"]["pending_legal_documents"]
        .as_array()
        .expect("pending documents are a list")
        .iter()
        .filter_map(|document| document["key"].as_str())
        .collect();
    assert_eq!(pending, ["terms_and_conditions", "privacy_notice"]);

    let body = json!({ "acceptances": first_acceptances() });
    let (status, _headers, answer) = send(
        &router,
        "POST",
        "/account/legal/acceptances",
        Some(&body),
        Some(&session),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");

    let (status, _headers, _body) = send(&router, "GET", INBOX, None, Some(&session)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one linear narrative: the refusals, the decisions, then the rows they left"
)]
async fn a_cookie_decision_is_tied_to_the_account_as_it_was_made() {
    let Some(database) = TestDatabase::create("legal_flow_cookies").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = compose(&harness, FIRST_PUBLICATION);
    let email = format!("cookies-{}@legal.test", Uuid::new_v4());
    let session = sign_up(&router, &email, &first_acceptances()).await;

    let decision = |decision: &str, categories: Value| {
        json!({
            "decision": decision,
            "categories": categories,
            "policy_version": "2026-12-01T00:00:00Z",
            "decided_at": "2026-12-08T16:40:51.003Z",
        })
    };
    let path = "/account/legal/cookie-consents";

    let (status, _headers, body) = send(
        &router,
        "POST",
        path,
        Some(&decision("custom", json!({ "analytics": true }))),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a decision needs an account: {body}"
    );

    let (status, _headers, body) = send_from_browser(
        &router,
        "POST",
        path,
        Some(&decision("custom", json!({ "analytics": true }))),
        Some(&session),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    assert!(body["consent"]["id"].is_string());

    let (status, _headers, _body) = send(
        &router,
        "POST",
        path,
        Some(&decision("accept_all", json!({ "analytics": false }))),
        Some(&session),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _headers, body) = send(
        &router,
        "POST",
        path,
        Some(&decision("custom", json!({ "fingerprinting": true }))),
        Some(&session),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unknown category is refused: {body}"
    );

    let future = json!({
        "decision": "reject_all",
        "policy_version": "2027-01-01T00:00:00Z",
        "decided_at": "2026-12-08T16:40:51.003Z",
    });
    let (status, _headers, _body) =
        send(&router, "POST", path, Some(&future), Some(&session)).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unpublished version is refused"
    );

    let mut connection = harness.pool.get().await.expect("a connection");
    let recorded: Vec<(String, Value, Option<String>, Option<String>)> = cookie_consents::table
        .filter(cookie_consents::email.eq(&email))
        .order(cookie_consents::created_at.asc())
        .select((
            cookie_consents::decision,
            cookie_consents::categories,
            cookie_consents::ip_address,
            cookie_consents::user_agent,
        ))
        .load(&mut connection)
        .await
        .expect("the decisions must be readable");
    assert_eq!(
        recorded.len(),
        2,
        "refused decisions write nothing: {recorded:?}"
    );

    let (decision, categories, ip_address, user_agent) = &recorded[0];
    assert_eq!(decision, "custom");
    assert_eq!(
        categories,
        &json!({ "analytics": true, "marketing": false }),
        "a category the browser left out is recorded as off",
    );
    assert_eq!(ip_address.as_deref(), Some("203.0.113.5"));
    assert_eq!(user_agent.as_deref(), Some(BROWSER));

    assert_eq!(
        recorded[1].1,
        json!({ "analytics": true, "marketing": true }),
        "accept all means every category, whatever rode along with it",
    );
}

#[tokio::test]
async fn without_a_catalog_nothing_is_gated_or_recorded() {
    let Some(database) = TestDatabase::create("legal_flow_off").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = harness
        .router
        .clone()
        .nest("/account", anubis::legal::router(harness.pool.clone()));
    let email = format!("off-{}@legal.test", Uuid::new_v4());

    let session = register(&router, &email).await;

    let (status, _headers, _body) = send(&router, "GET", INBOX, None, Some(&session)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an application without legal.yml holds nobody"
    );

    let body = json!({ "acceptances": first_acceptances() });
    let (status, _headers, _body) = send(
        &router,
        "POST",
        "/account/legal/acceptances",
        Some(&body),
        Some(&session),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "there is nothing to accept");

    let mut connection = harness.pool.get().await.expect("a connection");
    let projection: Value = users::table
        .filter(users::email.eq(&email))
        .select(users::accepted_legal_versions)
        .first(&mut connection)
        .await
        .expect("the account must be readable");
    assert_eq!(projection, json!({}));
}
