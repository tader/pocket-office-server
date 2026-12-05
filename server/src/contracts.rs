//! Provider-independent Switchboard operations. Never calls provider endpoints.
use crate::{admin::switchboard, Config};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
pub type Result<T> = std::result::Result<T, (StatusCode, String)>;
pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(40))
            .build()
            .expect("HTTP client")
    })
}
#[derive(Debug, Clone)]
pub struct Failure {
    pub status: StatusCode,
    pub code: &'static str,
    pub retry_ms: u64,
}
impl Failure {
    fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            retry_ms: 60000,
        }
    }
    pub fn public(self) -> (StatusCode, String) {
        (self.status, self.code.into())
    }
}
pub async fn request(
    c: &Config,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value> {
    let (base, token) = switchboard(c);
    request_at(&base, &token, method, path, body)
        .await
        .map_err(Failure::public)
}
pub async fn request_at(
    base: &str,
    token: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> std::result::Result<Value, Failure> {
    if base.is_empty() || token.is_empty() {
        return Err(Failure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_configured",
        ));
    }
    let mut req = client()
        .request(method, format!("{}{}", base.trim_end_matches('/'), path))
        .bearer_auth(token)
        .timeout(Duration::from_secs(30));
    if let Some(body) = body {
        req = req.json(body);
    }
    let mut response = req
        .send()
        .await
        .map_err(|_| Failure::new(StatusCode::BAD_GATEWAY, "switchboard_unavailable"))?;
    let status = response.status();
    let retry = response
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .map(|n| n.saturating_mul(1000).clamp(1000, 86400000));
    let response_limit = if body
        .and_then(|v| v["operation"].as_str())
        .is_some_and(|s| s.starts_with("email."))
    {
        16 * 1024 * 1024
    } else {
        1024 * 1024
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure::new(StatusCode::BAD_GATEWAY, "incomplete_response"))?
    {
        if bytes.len() + chunk.len() > response_limit {
            return Err(Failure::new(StatusCode::BAD_GATEWAY, "response_too_large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let data: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|_| Failure::new(StatusCode::BAD_GATEWAY, "invalid_response"))?
    };
    if status.is_success() {
        return Ok(data);
    }
    let code = data
        .pointer("/error/code")
        .and_then(Value::as_str)
        .or_else(|| data["error"].as_str());
    let (public_status, public_code) = match (code, status.as_u16()) {
        (Some("authentication_required"), _) => (StatusCode::CONFLICT, "authentication_required"),
        (Some("invalid_cursor"), _) => (StatusCode::CONFLICT, "invalid_cursor"),
        // Switchboard answers 400 (input schema, missing operation/idempotency key) before it
        // stores a write intent, so nothing was dispatched: a definite refusal, not an outage.
        (_, 400) => (StatusCode::BAD_REQUEST, "invalid_request"),
        (_, 401) => (StatusCode::UNAUTHORIZED, "switchboard_auth_required"),
        (_, 403) => (StatusCode::FORBIDDEN, "permission_denied"),
        (_, 404) => (StatusCode::NOT_FOUND, "not_found"),
        (_, 409) => (StatusCode::CONFLICT, "conflict"),
        (_, 429) => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        (_, 501) => (StatusCode::NOT_IMPLEMENTED, "contracts_unavailable"),
        _ => (StatusCode::BAD_GATEWAY, "switchboard_unavailable"),
    };
    let retry_ms = data
        .pointer("/error/retryAfterMs")
        .and_then(Value::as_u64)
        .or(retry)
        .unwrap_or(60000)
        .clamp(1000, 86400000);
    Err(Failure {
        status: public_status,
        code: public_code,
        retry_ms,
    })
}
pub(crate) fn reference(id: &str) -> String {
    percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC).to_string()
}
pub async fn call(
    c: &Config,
    connection: &str,
    operation: &str,
    args: Value,
    key: Option<&str>,
) -> Result<Value> {
    let mut body = json!({"operation":operation,"arguments":args});
    if let Some(key) = key {
        body["idempotencyKey"] = json!(key);
    }
    let generation = c.live.generation.load(std::sync::atomic::Ordering::SeqCst);
    let (base, token) = switchboard(c);
    let result = request_at(
        &base,
        &token,
        reqwest::Method::POST,
        &format!(
            "/api/connections/{}/contracts/v1/call",
            reference(connection)
        ),
        Some(&body),
    )
    .await;
    if generation == c.live.generation.load(std::sync::atomic::Ordering::SeqCst) {
        if let Err(ref error) = result {
            crate::upstream::source_failure(c, connection, error);
        }
        if result.is_ok() && (operation.ends_with(".list") || operation.ends_with(".get")) {
            crate::upstream::source_success(c, connection);
        }
    }
    result.map_err(Failure::public)
}
pub async fn describe(State(c): State<Arc<Config>>, Path(id): Path<String>) -> Result<Json<Value>> {
    request(
        &c,
        reqwest::Method::GET,
        &format!("/api/connections/{}/contracts/v1", reference(&id)),
        None,
    )
    .await
    .map(Json)
}
#[derive(Deserialize)]
pub struct Category {
    category: String,
}
pub async fn discover(
    State(c): State<Arc<Config>>,
    Query(q): Query<Category>,
) -> Result<Json<Value>> {
    if !matches!(q.category.as_str(), "calendar" | "messaging" | "email") {
        return Err((StatusCode::BAD_REQUEST, "Invalid category".into()));
    }
    request(
        &c,
        reqwest::Method::GET,
        &format!("/api/contracts/v1/connections?category={}", q.category),
        None,
    )
    .await
    .map(Json)
}

pub async fn calendars(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut cursor = None;
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for _ in 0..100 {
        let mut args = json!({"limit":100});
        if let Some(token) = cursor.take() {
            args["cursor"] = json!(token);
        }
        let data = call(&c, &id, "calendar.calendars.list", args, None).await?;
        rows.extend(
            data["items"]
                .as_array()
                .ok_or_else(|| (StatusCode::BAD_GATEWAY, "Invalid calendar list".into()))?
                .iter()
                .cloned(),
        );
        if let Some(next) = data["nextCursor"].as_str() {
            if !seen.insert(next.to_owned()) {
                return Err((StatusCode::BAD_GATEWAY, "Invalid continuation".into()));
            }
            cursor = Some(next.to_owned());
        } else {
            return Ok(Json(json!({"calendars":rows,"coverage":data["coverage"]})));
        }
    }
    Err((
        StatusCode::BAD_GATEWAY,
        "Calendar list exceeds limit".into(),
    ))
}
