//! A connected client, played by the test: the steps Claude Code takes.
//!
//! The authorization server fetches a client's metadata document from the URL
//! that is its `client_id`, so [`MetadataDocument`] serves one on a loopback
//! port, which the server allows outside production. The rest are the
//! requests a client and the person's browser make, in the order they make
//! them, so a narrative reads as the ceremony it is. The device grant's are at
//! the end: a headless program starting and polling, and the person entering
//! its code.

use std::net::SocketAddr;

use axum::body::Body;
use axum::http::header::{ACCEPT, CONTENT_TYPE, COOKIE, HOST, LOCATION};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use url::Url;

use super::harness::send;

/// The device grant's `grant_type`, RFC 8628 section 3.4.
pub const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// The RFC 7636 appendix B verifier, and the challenge it answers.
pub const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
/// `BASE64URL(SHA256(VERIFIER))`.
pub const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// The registered redirect URI, port-less the way Claude Code registers it.
pub const REGISTERED_REDIRECT: &str = "http://localhost/callback";
/// What the client presents at sign-in time, with the port it bound.
pub const REDIRECT: &str = "http://localhost:53682/callback";

/// The origin the harness's `APP_URL` names, which the MCP endpoint checks
/// `Host` against.
pub const APP_HOST: &str = "127.0.0.1:3000";
/// The resource the public endpoint's tokens are bound to.
pub const RESOURCE: &str = "http://127.0.0.1:3000/mcp";

/// The resource the operator endpoint's tokens are bound to.
pub const OPERATOR_RESOURCE: &str = "http://127.0.0.1:3000/mcp/operator";

/// A Client ID Metadata Document served on a loopback port.
#[derive(Debug, Clone)]
pub struct MetadataDocument {
    /// The document's URL, which is the client's `client_id`.
    pub client_id: String,
}

impl MetadataDocument {
    /// Serves a document naming `name` and the port-less loopback redirects,
    /// for the authorization code flow, the way Claude Code's reads.
    ///
    /// # Panics
    /// Panics when no loopback port is available.
    pub fn serve(name: &str) -> Self {
        Self::serve_with(
            name,
            &["authorization_code", "refresh_token"],
            &[REGISTERED_REDIRECT, "http://127.0.0.1/callback"],
        )
    }

    /// Serves a document for a headless program: the device grant, and
    /// nowhere to be redirected.
    ///
    /// # Panics
    /// Panics when no loopback port is available.
    pub fn serve_device(name: &str) -> Self {
        Self::serve_with(name, &[DEVICE_CODE_GRANT, "refresh_token"], &[])
    }

    /// Serves a document naming `name`, declaring `grant_types`, and
    /// registering `redirect_uris`.
    ///
    /// # Panics
    /// Panics when no loopback port is available.
    pub fn serve_with(name: &str, grant_types: &[&str], redirect_uris: &[&str]) -> Self {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port must be available");
        let address: SocketAddr = listener.local_addr().expect("the listener is bound");

        let client_id = format!("http://127.0.0.1:{}/client.json", address.port());
        // A client of the code flow names its response type, as Claude Code's
        // document does; one that never visits the authorization endpoint
        // names none.
        let response_types: &[&str] = if grant_types.contains(&"authorization_code") {
            &["code"]
        } else {
            &[]
        };
        let document = json!({
            "client_id": client_id,
            "client_name": name,
            "client_uri": "https://example.com",
            "redirect_uris": redirect_uris,
            "grant_types": grant_types,
            "response_types": response_types,
            "token_endpoint_auth_method": "none",
        });
        let router = Router::new().route(
            "/client.json",
            get(move || {
                let document = document.clone();
                async move { Json(document) }
            }),
        );

        // The listener that chose the port serves it, so no other test can
        // take the port in between.
        listener
            .set_nonblocking(true)
            .expect("the listener must go non-blocking");
        let listener =
            tokio::net::TcpListener::from_std(listener).expect("the listener adopts the socket");
        tokio::spawn(async move {
            let _served = axum::serve(listener, router).await;
        });

        Self { client_id }
    }
}

/// The query an authorization request for the public endpoint carries,
/// before any test edits it.
#[must_use]
pub fn authorize_params(client_id: &str, scope: &str) -> Vec<(&'static str, String)> {
    authorize_params_for(client_id, scope, RESOURCE)
}

/// The query an authorization request for `resource` carries.
#[must_use]
pub fn authorize_params_for(
    client_id: &str,
    scope: &str,
    resource: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("response_type", "code".to_owned()),
        ("client_id", client_id.to_owned()),
        ("redirect_uri", REDIRECT.to_owned()),
        ("scope", scope.to_owned()),
        ("state", "client-state".to_owned()),
        ("code_challenge", CHALLENGE.to_owned()),
        ("code_challenge_method", "S256".to_owned()),
        ("resource", resource.to_owned()),
    ]
}

/// Sends the browser to `/oauth/authorize`, answering where it was sent.
///
/// # Panics
/// Panics when the endpoint answers anything but a redirect.
pub async fn authorize(router: &Router, params: &[(&str, String)]) -> Url {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().map(|(name, value)| (*name, value.as_str())))
        .finish();
    let response = router
        .clone()
        .oneshot(
            Request::get(format!("/oauth/authorize?{query}"))
                .body(Body::empty())
                .expect("the request builds"),
        )
        .await
        .expect("the router answers");

    assert!(
        response.status().is_redirection(),
        "authorize must redirect, got {}",
        response.status(),
    );
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .expect("a redirect carries a location")
        .to_owned();
    Url::parse(&location)
        .or_else(|_relative| {
            Url::parse("http://127.0.0.1:3000").and_then(|base| base.join(&location))
        })
        .expect("the location is a URL")
}

/// One query parameter of `url`.
#[must_use]
pub fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Approves or denies a consent request as the signed-in person.
///
/// # Panics
/// Panics when the decision is refused.
pub async fn decide(router: &Router, cookie: &str, request_id: &str, approve: bool) -> Url {
    let (status, _headers, body) = send(
        router,
        "POST",
        &format!("/oauth/requests/{request_id}"),
        Some(&json!({ "approve": approve })),
        Some(cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    Url::parse(
        body["redirect_to"]
            .as_str()
            .expect("a decision says where to go"),
    )
    .expect("the destination is a URL")
}

/// Posts a form, as a client calls the token and revocation endpoints.
///
/// # Panics
/// Panics when the request cannot be built or answered.
pub async fn post_form(router: &Router, path: &str, pairs: &[(&str, &str)]) -> (StatusCode, Value) {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    let response = router
        .clone()
        .oneshot(
            Request::post(path)
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .expect("the request builds"),
        )
        .await
        .expect("the router answers");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("the body collects")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Exchanges a code for tokens.
pub async fn exchange(router: &Router, client_id: &str, code: &str) -> (StatusCode, Value) {
    exchange_for(router, client_id, code, RESOURCE).await
}

/// Exchanges a code for tokens, naming `resource`.
pub async fn exchange_for(
    router: &Router,
    client_id: &str,
    code: &str,
    resource: &str,
) -> (StatusCode, Value) {
    post_form(
        router,
        "/oauth/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
            ("resource", resource),
        ],
    )
    .await
}

/// Rotates a refresh token.
pub async fn refresh(router: &Router, client_id: &str, refresh_token: &str) -> (StatusCode, Value) {
    post_form(
        router,
        "/oauth/token",
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("resource", RESOURCE),
        ],
    )
    .await
}

/// The tokens a finished ceremony leaves the client holding.
#[derive(Debug, Clone)]
pub struct Connection {
    pub access_token: String,
    pub refresh_token: String,
}

/// Runs the whole ceremony for the public endpoint: authorize, consent,
/// exchange.
///
/// # Panics
/// Panics when any step is refused.
pub async fn connect(router: &Router, cookie: &str, client_id: &str, scope: &str) -> Connection {
    connect_to(router, cookie, client_id, scope, RESOURCE).await
}

/// Runs the whole ceremony for `resource`.
///
/// # Panics
/// Panics when any step is refused.
pub async fn connect_to(
    router: &Router,
    cookie: &str,
    client_id: &str,
    scope: &str,
    resource: &str,
) -> Connection {
    let consent = authorize(router, &authorize_params_for(client_id, scope, resource)).await;
    let request_id = param(&consent, "request").expect("authorize opens the consent screen");
    let callback = decide(router, cookie, &request_id, true).await;
    let code = param(&callback, "code").expect("an approval delivers a code");

    let (status, tokens) = exchange_for(router, client_id, &code, resource).await;
    assert_eq!(status, StatusCode::OK, "body: {tokens}");
    Connection {
        access_token: tokens["access_token"]
            .as_str()
            .expect("an access token")
            .to_owned(),
        refresh_token: tokens["refresh_token"]
            .as_str()
            .expect("a refresh token")
            .to_owned(),
    }
}

/// Sends one JSON-RPC message to the MCP endpoint, as a client would.
///
/// `access_token` is the bearer, or nothing for a client that has not
/// connected yet. `extra` adds headers such as the 2026 revision's
/// `MCP-Protocol-Version` and `Mcp-Method`.
///
/// # Panics
/// Panics when the request cannot be built or answered.
pub async fn mcp(
    router: &Router,
    access_token: Option<&str>,
    message: &Value,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    mcp_at(router, "/mcp", access_token, message, extra).await
}

/// Sends one JSON-RPC message to the MCP endpoint at `path`.
///
/// # Panics
/// Panics when the request cannot be built or answered.
pub async fn mcp_at(
    router: &Router,
    path: &str,
    access_token: Option<&str>,
    message: &Value,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::post(path)
        .header(HOST, APP_HOST)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json, text/event-stream");
    if let Some(token) = access_token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }

    let response = router
        .clone()
        .oneshot(
            builder
                .body(Body::from(
                    serde_json::to_vec(message).expect("the message serializes"),
                ))
                .expect("the request builds"),
        )
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("the body collects")
        .to_bytes();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Sends a request carrying a session cookie and no bearer to `/mcp`.
pub async fn mcp_with_cookie(router: &Router, cookie: &str, message: &Value) -> StatusCode {
    let response = router
        .clone()
        .oneshot(
            Request::post("/mcp")
                .header(HOST, APP_HOST)
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "application/json, text/event-stream")
                .header(COOKIE, format!("anubis_session={cookie}"))
                .body(Body::from(
                    serde_json::to_vec(message).expect("the message serializes"),
                ))
                .expect("the request builds"),
        )
        .await
        .expect("the router answers");
    response.status()
}

/// The codes a device authorization hands a headless program.
#[derive(Debug, Clone)]
pub struct DeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    /// The whole response, for a test that reads the rest of it.
    pub response: Value,
}

/// Starts a device authorization, as a headless program does.
pub async fn start_device(router: &Router, client_id: &str, scope: &str) -> (StatusCode, Value) {
    post_form(
        router,
        "/oauth/device_authorization",
        &[
            ("client_id", client_id),
            ("scope", scope),
            ("resource", RESOURCE),
        ],
    )
    .await
}

/// Starts a device authorization that must succeed.
///
/// # Panics
/// Panics when the endpoint refuses.
pub async fn device_codes(router: &Router, client_id: &str, scope: &str) -> DeviceAuthorization {
    let (status, response) = start_device(router, client_id, scope).await;
    assert_eq!(status, StatusCode::OK, "body: {response}");
    DeviceAuthorization {
        device_code: response["device_code"]
            .as_str()
            .expect("a device code")
            .to_owned(),
        user_code: response["user_code"]
            .as_str()
            .expect("a user code")
            .to_owned(),
        response,
    }
}

/// Polls the token endpoint with a device code.
pub async fn poll(router: &Router, client_id: &str, device_code: &str) -> (StatusCode, Value) {
    post_form(
        router,
        "/oauth/token",
        &[
            ("grant_type", DEVICE_CODE_GRANT),
            ("client_id", client_id),
            ("device_code", device_code),
        ],
    )
    .await
}

/// Enters a user code on the code-entry page as the signed-in person.
pub async fn enter_code(
    router: &Router,
    cookie: Option<&str>,
    user_code: &str,
) -> (StatusCode, Value) {
    let (status, _headers, body) = send(
        router,
        "POST",
        "/oauth/device_verification",
        Some(&json!({ "user_code": user_code })),
        cookie,
    )
    .await;
    (status, body)
}

/// Enters a user code that must name a waiting request, answering its id.
///
/// # Panics
/// Panics when the entry is refused.
pub async fn request_for_code(router: &Router, cookie: &str, user_code: &str) -> String {
    let (status, body) = enter_code(router, Some(cookie), user_code).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    body["request_id"]
        .as_str()
        .expect("an entry names a request")
        .to_owned()
}
