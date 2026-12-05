//! Native Hermes via the Switchboard plugin's finite REST bridge, never a gateway URL.
use crate::{authorized, Config};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, RwLock, Weak},
    time::Duration,
};
use tokio_stream::wrappers::ReceiverStream;

type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Clone)]
pub struct Error {
    status: StatusCode,
    code: String,
    retry: i64,
}
impl Error {
    fn new(status: StatusCode, code: &str) -> Self {
        Self {
            status,
            code: code.into(),
            retry: 30_000,
        }
    }
    fn bad(code: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code)
    }
    fn conflict(code: &str) -> Self {
        Self::new(StatusCode::CONFLICT, code)
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.status,
            [("cache-control", "no-store")],
            Json(json!({"error":{"code":self.code},"retryAfterMs":self.retry})),
        )
            .into_response()
    }
}
fn storage(e: impl ToString) -> Error {
    let text = e.to_string().to_ascii_lowercase();
    if text.contains("disk is full") || text.contains("disk full") {
        Error::new(StatusCode::INSUFFICIENT_STORAGE, "agent_storage_full")
    } else {
        Error::new(StatusCode::INTERNAL_SERVER_ERROR, "agent_storage_error")
    }
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn hash(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}
fn check(c: &Config, h: &HeaderMap) -> Result<()> {
    if authorized(h, c) {
        Ok(())
    } else {
        Err(Error::new(StatusCode::UNAUTHORIZED, "unauthorized"))
    }
}
fn string<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= max && !s.chars().any(|c| c == '\0'))
        .ok_or_else(|| Error::bad("invalid_arguments"))
}
fn id(v: &Value, key: &str) -> Result<String> {
    let s = string(v, key, 255)?;
    if s == "." || s == ".." || s.contains(['/', '\\']) || s.chars().any(char::is_control) {
        return Err(Error::bad("invalid_identity"));
    }
    Ok(s.into())
}
fn only(v: &Value, keys: &[&str]) -> Result<()> {
    if !v.is_object()
        || v.as_object()
            .unwrap()
            .keys()
            .any(|k| !keys.contains(&k.as_str()))
    {
        Err(Error::bad("unknown_argument"))
    } else {
        Ok(())
    }
}
fn terminal(v: &Value) -> bool {
    matches!(
        v["status"].as_str(),
        Some("completed" | "failed" | "cancelled" | "interrupted" | "unknown")
    )
}
fn valid_run_input(v: &Value) -> bool {
    if let Some(s)=v.as_str(){return !s.trim().is_empty()&&s.len()<=65_536}
    let Some(parts)=v.as_array() else{return false};
    if parts.is_empty()||parts.len()>8{return false}
    let mut images=0;let mut image_bytes=0usize;let mut text_bytes=0usize;
    for p in parts {match p["type"].as_str(){
        Some("input_text"|"text")=>{if !p.as_object().is_some_and(|o|o.keys().all(|k|k=="type"||k=="text")) {return false};let Some(s)=p["text"].as_str().filter(|s|!s.is_empty()) else{return false};text_bytes+=s.len();},
        Some("input_image"|"image_url")=>{if !p.as_object().is_some_and(|o|o.keys().all(|k|k=="type"||k=="image_url")) {return false};let u=p["image_url"].as_str().or_else(||p["image_url"]["url"].as_str()).unwrap_or(""); if !(u.starts_with("data:image/png;base64,")||u.starts_with("data:image/jpeg;base64,")||u.starts_with("data:image/webp;base64,")){return false};let data=u.split_once(',').map(|(_,d)|d).unwrap_or("");let Ok(b)=base64::Engine::decode(&base64::engine::general_purpose::STANDARD,data)else{return false};if b.is_empty(){return false};images+=1;image_bytes+=b.len();},
        _=>return false
    }}
    images<=4&&image_bytes<=4*1024*1024&&text_bytes<=65_536
}
pub fn is_source(v: &Value) -> bool {
    v["transport"] == "hermes-rest-v1"
}
pub fn validate_source(v: &Value) -> std::result::Result<(), String> {
    if !is_source(v) {
        return Ok(());
    }
    let safe = |key: &str| {
        v[key].as_str().is_some_and(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    };
    if v["kind"] != "agent"
        || v["contract"] == true
        || !safe("profile")
        || v["profile"]
            .as_str()
            .is_some_and(|s| s.len() > 64 || s.contains('.'))
        || !safe("backendId")
        || v.get("allowSend").is_some_and(|v| !v.is_boolean())
        || v.get("enabled").is_some_and(|v| !v.is_boolean())
    {
        return Err("Invalid Hermes source binding".into());
    }
    for k in [
        "sendOperation",
        "readOperation",
        "listOperation",
        "sendArguments",
        "gatewayUrl",
        "token",
        "url",
    ] {
        if v.get(k).is_some() {
            return Err("Hermes sources use REST and server-held Switchboard configuration".into());
        }
    }
    Ok(())
}
fn source(source_id: &str) -> Result<Value> {
    crate::chat::sources_config()
        .map_err(|_| Error::bad("invalid_source_configuration"))?
        .into_iter()
        .find(|s| s["id"] == source_id && is_source(s))
        .ok_or_else(|| Error::new(StatusCode::NOT_FOUND, "unknown_agent_source"))
}
fn db(c: &Config) -> Result<Connection> {
    let db = pocket_server::open(&c.db).map_err(storage)?;
    #[cfg(test)]
    {
        let limit = c
            .live
            .agents
            .test_max_pages
            .load(std::sync::atomic::Ordering::SeqCst);
        if limit > 0 {
            db.pragma_update(None, "max_page_count", limit)
                .map_err(storage)?;
        }
    }
    Ok(db)
}
fn load_json(db: &Connection, sql: &str, key: &str) -> Result<Value> {
    let raw: String = db
        .query_row(sql, [key], |r| r.get(0))
        .map_err(|_| Error::new(StatusCode::NOT_FOUND, "not_found"))?;
    serde_json::from_str(&raw).map_err(storage)
}
fn scrub(v: &mut Value, secret: &str) {
    match v {
        Value::String(s) => {
            if !secret.is_empty() {
                *s = s.replace(secret, "[redacted]");
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| scrub(v, secret)),
        Value::Object(o) => {
            for (k, v) in o {
                if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "authorization"
                        | "password"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "api_key"
                        | "credentials"
                ) {
                    *v = json!("[redacted]")
                } else {
                    scrub(v, secret)
                }
            }
        }
        _ => {}
    }
}

pub struct Request {
    pub base: String,
    pub token: String,
    pub method: reqwest::Method,
    pub path: String,
    pub body: Option<Value>,
}
type HttpFuture = Pin<Box<dyn Future<Output = Result<Value>> + Send>>;
pub trait Transport: Send + Sync {
    fn request(&self, r: Request) -> HttpFuture;
}
struct Rest;
impl Transport for Rest {
    fn request(&self, r: Request) -> HttpFuture {
        Box::pin(async move {
            let mut req = crate::contracts::client()
                .request(
                    r.method,
                    format!("{}{}", r.base.trim_end_matches('/'), r.path),
                )
                .bearer_auth(&r.token)
                .timeout(Duration::from_secs(20));
            if let Some(body) = r.body {
                req = req.json(&body)
            }
            let mut response = req
                .send()
                .await
                .map_err(|_| Error::new(StatusCode::BAD_GATEWAY, "switchboard_transport_error"))?;
            let status = response.status();
            let retry = response
                .headers()
                .get("retry-after")
                .and_then(|s| s.to_str().ok())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(30)
                .clamp(1, 86400)
                * 1000;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| {
                Error::new(StatusCode::BAD_GATEWAY, "switchboard_incomplete_response")
            })? {
                if bytes.len() + chunk.len() > 1024 * 1024 {
                    return Err(Error::new(
                        StatusCode::BAD_GATEWAY,
                        "agent_response_too_large",
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            if !status.is_success() {
                let mut e = Error::new(
                    if matches!(status.as_u16(), 401 | 403) {
                        StatusCode::UNAUTHORIZED
                    } else if status == StatusCode::NOT_FOUND {
                        status
                    } else {
                        StatusCode::BAD_GATEWAY
                    },
                    if matches!(status.as_u16(), 401 | 403) {
                        "agent_auth_required"
                    } else {
                        "agent_upstream_error"
                    },
                );
                e.retry = retry;
                return Err(e);
            }
            let mut v: Value = serde_json::from_slice(&bytes)
                .map_err(|_| Error::new(StatusCode::BAD_GATEWAY, "invalid_agent_json"))?;
            scrub(&mut v, &r.token);
            Ok(v)
        })
    }
}
pub struct Runtime {
    transport: RwLock<Arc<dyn Transport>>,
    jobs: Mutex<HashSet<String>>,
    observations: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    started: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    test_max_pages: std::sync::atomic::AtomicI64,
}
impl Default for Runtime {
    fn default() -> Self {
        Self {
            transport: RwLock::new(Arc::new(Rest)),
            jobs: Mutex::new(HashSet::new()),
            observations: Mutex::new(HashMap::new()),
            started: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            test_max_pages: std::sync::atomic::AtomicI64::new(0),
        }
    }
}
impl Runtime {
    fn observation(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.observations.lock().unwrap();
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key.into(), Arc::downgrade(&lock));
        lock
    }
    async fn request(&self, r: Request) -> Result<Value> {
        let http = self.transport.read().unwrap().clone();
        let token = r.token.clone();
        let mut result = http.request(r).await?;
        scrub(&mut result, &token);
        Ok(result)
    }
    #[cfg(test)]
    fn mock(&self, http: Arc<dyn Transport>) {
        *self.transport.write().unwrap() = http;
    }
}
#[derive(Clone)]
struct Backend {
    source: Value,
    base: String,
    token: String,
    scope: String,
    control_scope: String,
    cap: Value,
}
impl Backend {
    fn source_id(&self) -> &str {
        self.source["id"].as_str().unwrap()
    }
    async fn call(&self, c: &Config, op: &str, mut args: Value) -> Result<Value> {
        if !OPS.contains(&op) {
            return Err(Error::bad("unknown_agent_operation"));
        }
        if op != "hermes.profiles.list" {
            args["profile"] = self.source["profile"].clone();
        }
        c.live
            .agents
            .request(Request {
                base: self.base.clone(),
                token: self.token.clone(),
                method: reqwest::Method::POST,
                path: format!(
                    "/proxy/{}/operations/{op}",
                    segment(self.source["connection"].as_str().unwrap())
                ),
                body: Some(args),
            })
            .await
    }
    fn current(&self, c: &Config) -> Result<()> {
        let (base, token) = crate::admin::switchboard(c);
        if base != self.base || token != self.token || source(self.source_id())? != self.source {
            return Err(Error::conflict("agent_binding_changed"));
        }
        Ok(())
    }
}
const OPS: &[&str] = &[
    "hermes.profiles.list",
    "hermes.capabilities.get",
    "hermes.sessions.list",
    "hermes.session.get",
    "hermes.session.history",
    "hermes.session.create",
    "hermes.run.create",
    "hermes.run.status",
    "hermes.run.stop",
    "hermes.run.events",
    "hermes.run.approval",
    "hermes.run.clarify",
    "hermes.action.get",
];
fn segment(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}
fn hermes_connection(meta: &Value) -> bool {
    let Some(mut service) = meta["serviceId"].as_str() else {
        return false;
    };
    if service.starts_with("peer/") {
        let Some(peer) = meta["peer"]["id"].as_str() else {
            return false;
        };
        if !service.starts_with(&format!("peer/{peer}/")) {
            return false;
        }
        let mut hops = 0;
        while let Some(rest) = service.strip_prefix("peer/") {
            let Some((id, tail)) = rest.split_once('/') else {
                return false;
            };
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            {
                return false;
            }
            hops += 1;
            if hops > 8 {
                return false;
            }
            service = tail;
        }
    }
    service == "hermes-gateway" && meta["status"] == "ok"
}
async fn descriptor(c: &Config, connection: &str) -> Result<(String, String, Value)> {
    let (base, token) = crate::admin::switchboard(c);
    if base.is_empty() || token.is_empty() {
        return Err(Error::conflict("switchboard_not_configured"));
    }
    let request = |path: String| Request {
        base: base.clone(),
        token: token.clone(),
        method: reqwest::Method::GET,
        path,
        body: None,
    };
    let meta = c
        .live
        .agents
        .request(request(format!("/api/connections/{}", segment(connection))))
        .await?;
    if meta["id"] != connection || !hermes_connection(&meta) {
        return Err(Error::conflict("not_a_ready_hermes_connection"));
    }
    let api = c
        .live
        .agents
        .request(request(format!(
            "/api/connections/{}/openapi",
            segment(connection)
        )))
        .await?;
    let ops = api["operations"]
        .as_array()
        .ok_or_else(|| Error::conflict("missing_hermes_rest_operations"))?;
    for op in OPS {
        if !ops.iter().any(|v| {
            v["id"] == *op && v["method"] == "POST" && v["path"] == format!("/operations/{op}")
        }) {
            return Err(Error::conflict("missing_hermes_rest_operations"));
        }
    }
    Ok((base, token, meta))
}
async fn verified(c: &Config, s: Value) -> Result<(Backend, Value)> {
    if s["enabled"] == false {
        return Err(Error::conflict("agent_source_disabled"));
    }
    let (base, token, meta) = descriptor(c, s["connection"].as_str().unwrap()).await?;
    let mut binding = json!({"source":s["id"],"connection":s["connection"],"profile":s["profile"],"backendId":s["backendId"],"switchboard":base,"principal":hash(&json!(token)),"remoteConfig":hash(&json!({"config":meta["config"],"account":meta["account"],"credential":meta["credential"],"updatedAt":meta["updatedAt"],"peer":meta["peer"]["id"]}))});
    let scope = hash(&binding);
    let mut canonical = binding.clone();
    canonical.as_object_mut().unwrap().remove("source");
    let mut b = Backend {
        source: s,
        base,
        token,
        scope,
        control_scope: hash(&canonical),
        cap: Value::Null,
    };
    let profiles = b.call(c, "hermes.profiles.list", json!({})).await?;
    if profiles["profiles"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|p| p["id"] == b.source["profile"] && p["error"] == "gateway_auth_required")
    }) {
        return Err(Error::new(StatusCode::UNAUTHORIZED, "agent_auth_required"));
    }
    if !profiles["profiles"].as_array().is_some_and(|a| {
        a.iter()
            .any(|p| p["id"] == b.source["profile"] && p["available"] == true)
    }) {
        return Err(Error::conflict("profile_not_available"));
    }
    b.cap = b.call(c, "hermes.capabilities.get", json!({})).await?;
    if b.cap["object"] != "hermes.api_server.capabilities"
        || b.cap["platform"] != "hermes-agent"
        || !b.cap["features"].is_object()
    {
        return Err(Error::conflict("unsupported_agent_capabilities"));
    }
    let _guard = c
        .live
        .configuration
        .read()
        .unwrap_or_else(|e| e.into_inner());
    b.current(c)?;
    let mut db = db(c)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(storage)?;
    let old: Option<(String, String)> = tx
        .query_row(
            "SELECT scope,binding FROM agent_profiles WHERE source=?",
            [b.source_id()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(storage)?;
    if let Some((scope, saved)) = old {
        let saved: Value = serde_json::from_str(&saved).map_err(storage)?;
        if binding_identity(&saved, true) != binding_identity(&binding, true) {
            return Err(Error::conflict("agent_backend_revision_changed"));
        }
        // The endpoint is a route, not session identity. Keep the original scope
        // and control claims across aliases; requests still use the current URL
        // and current() fences configuration changes during an operation.
        binding = saved;
        b.scope = scope;
    } else {
        // A second source pointing at the same profile must share control claims
        // even if it was added after an endpoint change. Pin the same original
        // endpoint in its identity record, without using it for network requests.
        let mut q = tx.prepare("SELECT binding FROM agent_profiles ORDER BY source").map_err(storage)?;
        let rows = q.query_map([], |r| r.get::<_, String>(0)).map_err(storage)?;
        for row in rows {
            let saved: Value = serde_json::from_str(&row.map_err(storage)?).map_err(storage)?;
            if binding_identity(&saved, false) == binding_identity(&binding, false) {
                binding["switchboard"] = saved["switchboard"].clone();
                break;
            }
        }
        b.scope = hash(&binding);
    }
    let mut canonical = binding.clone();
    canonical.as_object_mut().unwrap().remove("source");
    b.control_scope = hash(&canonical);
    tx.execute("INSERT INTO agent_profiles VALUES(?,?,?,?,?) ON CONFLICT(source) DO UPDATE SET capabilities=excluded.capabilities,updated=excluded.updated",params![b.source_id(),b.scope,binding.to_string(),b.cap.to_string(),now()]).map_err(storage)?;
    tx.commit().map_err(storage)?;
    Ok((b, profiles))
}
fn binding_identity(binding: &Value, include_source: bool) -> Value {
    let mut identity = binding.clone();
    if let Some(fields) = identity.as_object_mut() {
        fields.remove("switchboard");
        if !include_source {
            fields.remove("source");
        }
    }
    identity
}
fn require(b: &Backend, name: &str) -> Result<()> {
    if b.cap["features"][name] == true {
        Ok(())
    } else {
        Err(Error::conflict("agent_capability_unavailable"))
    }
}
fn bound(c: &Config, scope: &str) -> Result<Value> {
    load_json(
        &db(c)?,
        "SELECT binding FROM agent_profiles WHERE scope=?",
        scope,
    )
}
fn session(c: &Config, key: &str) -> Result<Value> {
    db(c)?.query_row("SELECT id,scope,remote,canonical,title,history,revision FROM agent_sessions WHERE id=?",[key],|r|Ok(json!({"id":r.get::<_,String>(0)?,"scope":r.get::<_,String>(1)?,"remoteSessionId":r.get::<_,String>(2)?,"canonicalSessionId":r.get::<_,String>(3)?,"title":r.get::<_,String>(4)?,"history":serde_json::from_str::<Value>(&r.get::<_,String>(5)?).unwrap_or(Value::Null),"revision":r.get::<_,i64>(6)?}))).map_err(|_|Error::new(StatusCode::NOT_FOUND,"unknown_agent_session"))
}
fn run(c: &Config, key: &str) -> Result<Value> {
    db(c)?
        .query_row(
        "SELECT scope,session,remote,value,revision,watermark,next_poll FROM agent_runs WHERE id=?",
            [key],
            |r| {
                let mut v: Value =
                    serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or(json!({}));
                v["id"] = json!(key);
                v["scope"] = json!(r.get::<_, String>(0)?);
                v["sessionId"] = json!(r.get::<_, String>(1)?);
                v["remoteRunId"] = json!(r.get::<_, String>(2)?);
                v["projectionRevision"] = json!(r.get::<_, i64>(4)?);
            v["resumeAfter"] = json!(r.get::<_, i64>(5)?);
            v["nextAllowed"] = json!(r.get::<_, i64>(6)?);
                Ok(v)
            },
        )
        .map_err(|_| Error::new(StatusCode::NOT_FOUND, "unknown_agent_run"))
}
async fn backend_for(c: &Config, scope: &str) -> Result<Backend> {
    let binding = bound(c, scope)?;
    let (b, _) = verified(c, source(string(&binding, "source", 128)?)?).await?;
    if b.scope != scope {
        return Err(Error::conflict("agent_binding_changed"));
    }
    Ok(b)
}
fn insert_session(c: &Config, b: &Backend, remote: &str, title: &str) -> Result<Value> {
    let mut db = db(c)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage)?;
    let key = session_tx(&tx, b, remote, title)?;
    tx.commit().map_err(storage)?;
    let mut v = session(c, &key)?;
    v["sourceId"] = b.source["id"].clone();
    Ok(v)
}
fn session_tx(tx: &Connection, b: &Backend, remote: &str, title: &str) -> Result<String> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM agent_sessions WHERE scope=? AND (remote=? OR canonical=?) LIMIT 1",
            params![b.scope, remote, remote],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage)?;
    let key = if let Some(id) = existing.clone() {
        id
    } else {
        let local: Option<String> = tx
            .query_row(
                "SELECT id FROM chat_conversations WHERE source=? AND target=?",
                params![b.source_id(), remote],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        let key = local.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        tx.execute(
            "INSERT OR IGNORE INTO chat_conversations VALUES(?,?,?,?)",
            params![key, b.source_id(), remote, title],
        )
        .map_err(storage)?;
        tx.execute(
            "INSERT INTO agent_sessions(id,scope,remote,canonical,title) VALUES(?,?,?,?,?)",
            params![key, b.scope, remote, remote, title],
        )
        .map_err(storage)?;
        key
    };
    // An older archive can retain the immutable agent ledger while replacing
    // the generic conversation projection. Recreate it using the original ID.
    let original: String = tx
        .query_row(
            "SELECT remote FROM agent_sessions WHERE id=?",
            [&key],
            |r| r.get(0),
        )
        .map_err(storage)?;
    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO chat_conversations VALUES(?,?,?,?)",
            params![key, b.source_id(), original, title],
        )
        .map_err(storage)?;
    tx.execute(
        "UPDATE agent_sessions SET title=? WHERE id=?",
        params![title, key],
    )
    .map_err(storage)?;
    let changed = tx
        .execute(
            "UPDATE chat_conversations SET title=? WHERE id=? AND title<>?",
            params![title, key, title],
        )
        .map_err(storage)?;
    if existing.is_none() || inserted > 0 || changed > 0 {
        pocket_server::live_store::chat(&tx).map_err(storage)?;
    }
    Ok(key)
}

/// Live controls are derived only from native pending state and exact capabilities.
pub fn controls(cap: &Value, status: &Value) -> Vec<Value> {
    if terminal(status) {
        return vec![];
    }
    let authority = status["execution_generation"]
        .as_u64()
        .filter(|n| *n <= 1_000_000)
        .zip(status["pending_controls"].as_array());
    if let Some((generation, pending)) = authority {
        pending
            .iter()
            .filter_map(|p| {
                let kind = p["kind"].as_str()?;
                let prompt = id(p, "prompt_id").ok()?;
                if p.get("execution_generation")
                    .is_some_and(|n| n.as_u64() != Some(generation))
                {
                    return None;
                }
                if !(kind == "approval" && cap["features"]["run_approval_response"] == true
                    || kind == "clarify" && cap["features"]["run_unknown_resolution"] == true)
                {
                    return None;
                }
                let mut v = p.clone();
                v["kind"] = json!(kind);
                v["requestId"] = json!(prompt);
                v["executionGeneration"] = json!(generation);
                if kind == "approval" {
                    v["choices"] = json!(["once", "deny"])
                }
                Some(v)
            })
            .collect()
    } else if cap["features"]["run_approval_response"] == true {
        let p = &status["approval"];
        let prompt = p["request_id"].as_str().or_else(|| p["prompt_id"].as_str());
        prompt.filter(|s|!s.is_empty()&&s.len()<=255).map(|request|vec![json!({"kind":"approval","requestId":request,"choices":["once","deny"],"detail":p})]).unwrap_or_default()
    } else {
        vec![]
    }
}

pub async fn profiles(c: &Config, source_id: &str) -> Result<Value> {
    let (_, profiles) = verified(c, source(source_id)?).await?;
    Ok(profiles)
}
pub async fn sessions(c: &Config, source_id: &str, offset: u64, limit: u64) -> Result<Value> {
    if offset > 1_000_000 || !(1..=200).contains(&limit) {
        return Err(Error::bad("invalid_pagination"));
    }
    let configured = source(source_id)?;
    let (b, _) = match verified(c, configured).await {
        Ok(v) => v,
        Err(e) => return cached_sessions(c, source_id, offset, limit, e),
    };
    require(&b, "session_resources")?;
    let page = b
        .call(
            c,
            "hermes.sessions.list",
            json!({"offset":offset,"limit":limit}),
        )
        .await?;
    b.current(c)?;
    let rows = page["data"]
        .as_array()
        .filter(|a| a.len() <= 200)
        .ok_or_else(|| Error::conflict("invalid_session_page"))?;
    let mut result = vec![];
    for row in rows {
        let remote = id(row, "id")?;
        let mut public = insert_session(c, &b, &remote, row["title"].as_str().unwrap_or(&remote))?;
        public.as_object_mut().unwrap().remove("scope");
        result.push(public)
    }
    Ok(
        json!({"sessions":result,"nextOffset":if page["has_more"]==true{json!(offset+limit)}else{Value::Null}}),
    )
}
fn cached_sessions(
    c: &Config,
    source_id: &str,
    offset: u64,
    limit: u64,
    error: Error,
) -> Result<Value> {
    let db = db(c)?;
    let count:i64=db.query_row("SELECT count(*) FROM agent_sessions s JOIN agent_profiles p ON p.scope=s.scope WHERE p.source=?",[source_id],|r|r.get(0)).map_err(storage)?;
    if count == 0 {
        return Err(error);
    }
    let mut q=db.prepare("SELECT s.id FROM agent_sessions s JOIN agent_profiles p ON p.scope=s.scope WHERE p.source=? ORDER BY s.rowid DESC LIMIT ? OFFSET ?").map_err(storage)?;
    let keys = q
        .query_map(params![source_id, limit, offset], |r| r.get::<_, String>(0))
        .map_err(storage)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(storage)?;
    drop(q);
    drop(db);
    let mut rows = vec![];
    for key in keys {
        let mut s = session(c, &key)?;
        s.as_object_mut().unwrap().remove("scope");
        s["sourceId"] = json!(source_id);
        rows.push(s)
    }
    Ok(
        json!({"sessions":rows,"nextOffset":if offset+limit<count as u64{json!(offset+limit)}else{Value::Null},"offline":true,"error":error.code}),
    )
}
pub async fn history(c: &Config, session_id: &str, offset: u64, limit: u64) -> Result<Value> {
    if offset > 1_000_000 || !(1..=500).contains(&limit) {
        return Err(Error::bad("invalid_pagination"));
    }
    let s = session(c, session_id)?;
    let b = match backend_for(c, string(&s, "scope", 128)?).await {
        Ok(b) => b,
        Err(e) => {
            if s["history"]["data"].is_array()
                && s["history"]["pagination"]["offset"].as_u64() == Some(offset)
                && s["history"]["pagination"]["limit"].as_u64() == Some(limit)
            {
                return Ok(
                    json!({"sessionId":s["id"],"originalSessionId":s["remoteSessionId"],"canonicalSessionId":s["canonicalSessionId"],"page":s["history"],"offline":true,"error":e.code,"coverage":{"scope":"cached_native_history_page","complete":false}}),
                );
            }
            return Err(e);
        }
    };
    history_with(c, &b, &s, offset, limit).await
}
async fn history_with(
    c: &Config,
    b: &Backend,
    s: &Value,
    offset: u64,
    limit: u64,
) -> Result<Value> {
    require(b, "session_resources")?;
    let page=b.call(c,"hermes.session.history",json!({"sessionId":s["canonicalSessionId"],"offset":offset,"limit":limit,"order":"latest"})).await?;
    b.current(c)?;
    let canonical = id(&page, "session_id")?;
    let rows = page["data"]
        .as_array()
        .filter(|a| a.len() <= 500)
        .ok_or_else(|| Error::conflict("invalid_history_page"))?;
    if rows
        .iter()
        .any(|v| !v["id"].is_string() && !v["id"].is_i64())
    {
        return Err(Error::conflict("missing_history_identity"));
    }
    db(c)?.execute("UPDATE agent_sessions SET canonical=?,history=?,revision=revision+1 WHERE id=? AND scope=?",params![canonical,page.to_string(),s["id"].as_str().unwrap(),b.scope]).map_err(storage)?;
    Ok(
        json!({"sessionId":s["id"],"originalSessionId":s["remoteSessionId"],"canonicalSessionId":canonical,"page":page,"coverage":{"scope":"native_history_page","complete":false}}),
    )
}

fn receipt(c: &Config, op: &str) -> Result<Value> {
    load_json(&db(c)?, "SELECT receipt FROM agent_actions WHERE op=?", op)
}
fn claim(scope: &str, remote: &str, kind: &str, request: &Value, generation: &Value) -> String {
    hash(&json!([scope, remote, kind, request, generation]))
}
fn validate_action(kind: &str, v: &Value) -> Result<String> {
    let keys = match kind {
        "session.create" => vec!["opId", "title"],
        "run.create" => vec!["opId", "input"],
        "stop" => vec!["opId", "kind"],
        "approval" => vec!["opId", "kind", "requestId", "executionGeneration", "choice"],
        "clarify" => vec!["opId", "kind", "requestId", "executionGeneration", "answer"],
        _ => return Err(Error::bad("unknown_agent_action")),
    };
    only(v, &keys)?;
    let op = string(v, "opId", 64)?;
    uuid::Uuid::parse_str(op).map_err(|_| Error::bad("invalid_operation_identity"))?;
    if kind == "session.create" {
        if v.get("title").is_some() {
            string(v, "title", 256)?;
        }
    }
    if kind == "run.create" {
        if !valid_run_input(&v["input"]) { return Err(Error::bad("invalid_run_input")); }
    }
    if matches!(kind, "approval" | "clarify") {
        id(v, "requestId")?;
        if v.get("executionGeneration")
            .is_some_and(|n| n.as_u64().is_none_or(|n| n > 1_000_000))
        {
            return Err(Error::bad("invalid_execution_generation"));
        }
        if kind == "clarify" {
            string(v, "answer", 65536)?;
            if v["executionGeneration"].is_null() {
                return Err(Error::bad("missing_execution_generation"));
            }
        }
        if kind == "approval" && !matches!(v["choice"].as_str(), Some("once" | "deny")) {
            return Err(Error::bad("invalid_approval_choice"));
        }
    }
    Ok(op.into())
}

pub async fn mutate(
    c: &Config,
    source_id: &str,
    session_id: Option<&str>,
    run_id: Option<&str>,
    kind: &str,
    v: Value,
) -> Result<Value> {
    let op = validate_action(kind, &v)?;
    let frozen =
        json!({"source":source_id,"session":session_id,"run":run_id,"kind":kind,"request":v});
    {
        let db = db(c)?;
        let old: Option<(String, String)> = db
            .query_row(
                "SELECT args,receipt FROM agent_actions WHERE op=?",
                [&op],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage)?;
        if let Some((args, result)) = old {
            if !matches_frozen(
                &serde_json::from_str::<Value>(&args).map_err(storage)?,
                &frozen,
            ) {
                return Err(Error::conflict("operation_identity_conflict"));
            }
            return serde_json::from_str(&result).map_err(storage);
        }
    }
    let (b, _) = verified(c, source(source_id)?).await?;
    if b.source["allowSend"] != true {
        return Err(Error::new(StatusCode::FORBIDDEN, "agent_read_only"));
    }
    if pocket_server::archive::paused(&db(c)?) {
        return Err(Error::conflict("external_writes_paused"));
    }
    let s = if let Some(key) = session_id {
        let s = session(c, key)?;
        if s["scope"] != b.scope {
            return Err(Error::conflict("foreign_agent_session"));
        }
        Some(s)
    } else {
        None
    };
    let r = if let Some(key) = run_id {
        let r = run(c, key)?;
        if r["scope"] != b.scope {
            return Err(Error::conflict("foreign_agent_run"));
        }
        Some(r)
    } else {
        None
    };
    let operation = match kind {
        "session.create" => "hermes.session.create",
        "run.create" => "hermes.run.create",
        "stop" => "hermes.run.stop",
        "approval" => "hermes.run.approval",
        "clarify" => "hermes.run.clarify",
        _ => unreachable!(),
    };
    let mut args = json!({"operationId":op});
    let mut control_claim = None;
    match kind {
        "session.create" => {
            require(&b, "session_resources")?;
            if let Some(title) = v.get("title") {
                args["title"] = title.clone();
            }
        }
        "run.create" => {
            require(&b, "run_submission")?;
            require(&b, "run_events_sse")?;
            if b.cap["features"]["runs_idempotency"]["supported"] != true
                || b.cap["features"]["runs_idempotency"]["durable"] != true
            {
                return Err(Error::conflict("durable_run_idempotency_required"));
            }
            args["sessionId"] = s.as_ref().ok_or_else(|| Error::bad("missing_session"))?
                ["canonicalSessionId"]
                .clone();
            args["input"] = v["input"].clone();
        }
        "stop" => {
            require(&b, "run_stop")?;
            args["runId"] =
                r.as_ref().ok_or_else(|| Error::bad("missing_run"))?["remoteRunId"].clone();
        }
        "approval" | "clarify" => {
            let r = r.as_ref().ok_or_else(|| Error::bad("missing_run"))?;
            let status = b
                .call(c, "hermes.run.status", json!({"runId":r["remoteRunId"]}))
                .await?;
            if status["run_id"] != r["remoteRunId"] {
                return Err(Error::conflict("foreign_run_status"));
            }
            let pending = controls(&b.cap, &status);
            if !pending.iter().any(|p| {
                p["kind"] == kind
                    && p["requestId"] == v["requestId"]
                    && p.get("executionGeneration") == v.get("executionGeneration")
            }) {
                return Err(Error::conflict("prompt_not_current_or_supported"));
            }
            args["runId"] = r["remoteRunId"].clone();
            args["requestId"] = v["requestId"].clone();
            if let Some(generation) = v.get("executionGeneration") {
                args["executionGeneration"] = generation.clone();
            }
            let field = if kind == "approval" {
                "choice"
            } else {
                "answer"
            };
            args[field] = v[field].clone();
            control_claim = Some(claim(
                &b.control_scope,
                string(r, "remoteRunId", 255)?,
                kind,
                &v["requestId"],
                &v["executionGeneration"],
            ));
        }
        _ => unreachable!(),
    }
    let initial = json!({"opId":op,"sourceId":source_id,"kind":kind,"status":"uncertain","sessionId":session_id,"runId":run_id,"createdAt":now()});
    {
        let _configuration = c
            .live
            .configuration
            .read()
            .unwrap_or_else(|e| e.into_inner());
        b.current(c)?;
        let mut db = db(c)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(storage)?;
        // Recheck while holding the writer: concurrent duplicates never dispatch twice.
        let old: Option<(String, String)> = tx
            .query_row(
                "SELECT args,receipt FROM agent_actions WHERE op=?",
                [&op],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage)?;
        if let Some((args, result)) = old {
            if !matches_frozen(
                &serde_json::from_str::<Value>(&args).map_err(storage)?,
                &frozen,
            ) {
                return Err(Error::conflict("operation_identity_conflict"));
            }
            return serde_json::from_str(&result).map_err(storage);
        }
        if let Some(claim) = &control_claim {
            if tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_actions WHERE claim=?)",
                    [claim],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(storage)?
            {
                return Err(Error::conflict("prompt_already_attempted"));
            }
        }
        let mut light = frozen.clone();
        light["fingerprint"] = json!(hash(&frozen));
        light["request"] = json!({"title":v["title"],"requestId":v["requestId"],"executionGeneration":v["executionGeneration"],"choice":v["choice"]});
        tx.execute(
            "INSERT INTO agent_actions VALUES(?,?,?,?,?,?,?,?)",
            params![
                op,
                b.scope,
                source_id,
                kind,
                light.to_string(),
                initial.to_string(),
                "dispatching",
                control_claim
            ],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)?;
    }
    // From this point every error is outcome-uncertain. A single immutable POST,
    // including ambiguous HTTP errors; later recovery uses action.get only.
    let result = b.call(c, operation, args).await;
    let upstream = match result {
        Ok(v) => v,
        Err(e) => json!({"operationId":op,"status":"uncertain","error":e.code}),
    };
    finish(c, &b, &op, &frozen, upstream)
}

fn finish(c: &Config, b: &Backend, op: &str, frozen: &Value, upstream: Value) -> Result<Value> {
    let kind = frozen["kind"].as_str().unwrap();
    let requested = &frozen["request"];
    let status = upstream["status"]
        .as_str()
        .filter(|s| matches!(*s, "accepted" | "rejected" | "uncertain"))
        .unwrap_or("uncertain");
    let expected = match kind {
        "stop" => "run.stop",
        "approval" => "run.approval",
        "clarify" => "run.clarify",
        other => other,
    };
    let identity_ok = upstream["operationId"] == op
        && (!matches!(status, "accepted" | "rejected") || upstream["kind"] == expected);
    let mut db = db(c)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage)?;
    let mut result = load_json(&tx, "SELECT receipt FROM agent_actions WHERE op=?", op)?;
    if matches!(result["status"].as_str(), Some("accepted" | "rejected")) {
        return Ok(result);
    }
    result["status"] = json!(if identity_ok { status } else { "uncertain" });
    if identity_ok {
        result["upstream"] = json!({"operationId":upstream["operationId"],"status":upstream["status"],"kind":upstream["kind"],"error":upstream["error"],"sessionId":upstream["sessionId"],"result":{"run_id":upstream["result"]["run_id"],"status":upstream["result"]["status"],"accepted":upstream["result"]["accepted"],"session":{"id":upstream["result"]["session"]["id"],"title":upstream["result"]["session"]["title"]}}});
    } else {
        result["error"] = json!("invalid_action_receipt")
    }
    if result["status"] == "accepted" {
        let projected = (|| -> Result<()> {
            if kind == "session.create" {
                let remote = id(&upstream["result"]["session"], "id")?;
                if upstream
                    .get("sessionId")
                    .is_some_and(|v| v != &json!(remote))
                {
                    return Err(Error::conflict("session_identity_mismatch"));
                }
                let key = session_tx(
                    &tx,
                    b,
                    &remote,
                    requested["title"].as_str().unwrap_or(&remote),
                )?;
                result["sessionId"] = json!(key);
                result["remoteSessionId"] = json!(remote);
            } else if kind == "run.create" {
                let remote = id(&upstream["result"], "run_id")?;
                let session = frozen["session"]
                    .as_str()
                    .ok_or_else(|| Error::bad("missing_session"))?;
                let old: Option<(String, String)> = tx
                    .query_row(
                        "SELECT id,session FROM agent_runs WHERE scope=? AND remote=?",
                        params![b.scope, remote],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(storage)?;
                if old.as_ref().is_some_and(|(_, s)| s != session) {
                    return Err(Error::conflict("run_session_identity_mismatch"));
                }
                let key = old
                    .map(|(key, _)| key)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                tx.execute("INSERT OR IGNORE INTO agent_runs(id,scope,session,remote,value) VALUES(?,?,?,?,?)",params![key,b.scope,session,remote,json!({"status":upstream["result"]["status"].as_str().unwrap_or("queued"),"streamState":"pending","gap":false,"controls":[],"capabilities":b.cap,"originalSessionId":load_session_remote(&tx,session)?}).to_string()]).map_err(storage)?;
                result["runId"] = json!(key);
                result["remoteRunId"] = json!(remote);
            }
            Ok(())
        })();
        if let Err(e) = projected {
            // SQLITE_FULL can automatically roll this transaction back. Do not
            // mask it with a later COMMIT error; the pre-dispatch uncertain
            // receipt is already durable and must remain the retry authority.
            if e.status.is_server_error() {
                return Err(e);
            }
            result["status"] = json!("uncertain");
            result["error"] = json!(e.code)
        }
    }
    tx.execute("UPDATE agent_actions SET receipt=?,status=?,claim=CASE WHEN ?='rejected' THEN NULL ELSE claim END WHERE op=? AND scope=?",params![result.to_string(),result["status"].as_str().unwrap(),result["status"].as_str().unwrap(),op,b.scope]).map_err(storage)?;
    pocket_server::live_store::chat(&tx).map_err(storage)?;
    tx.commit().map_err(storage)?;
    Ok(result)
}
fn load_session_remote(db: &Connection, key: &str) -> Result<String> {
    db.query_row("SELECT remote FROM agent_sessions WHERE id=?", [key], |r| {
        r.get(0)
    })
    .map_err(storage)
}
fn matches_frozen(stored: &Value, request: &Value) -> bool {
    if let Some(fingerprint) = stored["fingerprint"].as_str() {
        fingerprint == hash(request)
    } else {
        stored == request
    }
}
pub async fn action(c: &Config, op: &str, reconcile: bool) -> Result<Value> {
    let r = receipt(c, op)?;
    if !reconcile || r["status"] != "uncertain" {
        return Ok(r);
    }
    let db = db(c)?;
    let (scope, args): (String, String) = db
        .query_row(
            "SELECT scope,args FROM agent_actions WHERE op=?",
            [op],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(storage)?;
    drop(db);
    let b = backend_for(c, &scope).await?;
    let upstream = match b
        .call(c, "hermes.action.get", json!({"operationId":op}))
        .await
    {
        Ok(v) => v,
        Err(_) => return receipt(c, op),
    };
    finish(
        c,
        &b,
        op,
        &serde_json::from_str(&args).map_err(storage)?,
        upstream,
    )
}

fn decorated_controls(
    db: &Connection,
    b: &Backend,
    remote: &str,
    status: &Value,
) -> Result<Vec<Value>> {
    let mut pending = controls(&b.cap, status);
    for p in &mut pending {
        let claim = claim(
            &b.control_scope,
            remote,
            p["kind"].as_str().unwrap(),
            &p["requestId"],
            &p["executionGeneration"],
        );
        let state: Option<String> = db
            .query_row(
                "SELECT status FROM agent_actions WHERE claim=?",
                [claim],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        p["available"] = json!(b.source["allowSend"] == true && state.is_none());
        if let Some(state) = state {
            p["actionStatus"] = json!(state)
        }
    }
    Ok(pending)
}

async fn poll(c: &Config, key: &str) -> Result<()> {
    observe(c, key, true).await
}

async fn observe(c: &Config, key: &str, explicit: bool) -> Result<()> {
    let lock = c.live.agents.observation(key);
    let _observation = lock.lock().await;
    if !explicit && run(c, key)?["nextAllowed"].as_i64().unwrap_or(i64::MAX) > now() {
        return Ok(());
    }
    let result = poll_inner(c, key).await;
    if let Err(e) = &result {
        // Failure publication is part of the same serialized observation.
        if let Ok(mut value) = run(c, key) {
            for field in [
                "id",
                "scope",
                "sessionId",
                "remoteRunId",
                "projectionRevision",
                "resumeAfter",
                "nextAllowed",
            ] {
                value.as_object_mut().unwrap().remove(field);
            }
            value["streamState"] = json!(if e.status == StatusCode::UNAUTHORIZED {
                "auth_required"
            } else {
                "paused"
            });
            value["error"] = json!(e.code);
            if let Some(pending) = value["controls"].as_array_mut() {
                for p in pending {
                    p["available"] = json!(false);
                }
            }
            if let Ok(mut db) = db(c) {
                if let Ok(tx) =
                    db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                {
                    if tx.execute("UPDATE agent_runs SET value=?,revision=revision+1,next_poll=? WHERE id=?", params![value.to_string(), if e.status == StatusCode::UNAUTHORIZED { i64::MAX } else { now() + e.retry.max(5000) }, key]).is_ok() {
                        let _ = pocket_server::live_store::chat(&tx);
                        let _ = tx.commit();
                    }
                }
            }
        }
    }
    result
}

async fn poll_inner(c: &Config, key: &str) -> Result<()> {
    let r = run(c, key)?;
    let b = backend_for(c, string(&r, "scope", 128)?).await?;
    require(&b, "run_status")?;
    require(&b, "run_events_sse")?;
    let remote = string(&r, "remoteRunId", 255)?;
    let status = b
        .call(c, "hermes.run.status", json!({"runId":remote}))
        .await?;
    if status["run_id"] != remote || !status["status"].is_string() {
        return Err(Error::conflict("foreign_run_status"));
    }
    let (after, revision): (i64, i64) = db(c)?
        .query_row(
            "SELECT after_seq,upstream_revision FROM agent_runs WHERE id=?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(storage)?;
    let page = b
        .call(
            c,
            "hermes.run.events",
            json!({"runId":remote,"afterSeq":after,"snapshotRevision":revision,"limit":100}),
        )
        .await?;
    commit_page(c, &b, key, &status, &page)?;
    if page["gap"] == true || page["resyncRequired"] == true || terminal(&status) {
        let s = session(c, string(&r, "sessionId", 128)?)?;
        if history_with(c, &b, &s, 0, 100).await.is_ok() {
            db(c)?.execute("UPDATE agent_runs SET value=json_set(value,'$.historyReconciled',json('true')) WHERE id=?",[key]).map_err(storage)?;
        }
    }
    maintain(c, 64)?;
    Ok(())
}

fn commit_page(c: &Config, b: &Backend, key: &str, status: &Value, page: &Value) -> Result<()> {
    let _configuration = c
        .live
        .configuration
        .read()
        .unwrap_or_else(|e| e.into_inner());
    b.current(c)?;
    let mut db = db(c)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage)?;
    let(remote,old_after,old_revision,raw):(String,i64,i64,String)=tx.query_row("SELECT remote,after_seq,upstream_revision,value FROM agent_runs WHERE id=? AND scope=?",params![key,b.scope],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(storage)?;
    if page["runId"] != remote {
        return Err(Error::conflict("foreign_event_page"));
    }
    let next = page["nextSeq"]
        .as_i64()
        .filter(|v| *v >= -1)
        .ok_or_else(|| Error::conflict("invalid_agent_cursor"))?;
    let revision = page["snapshotRevision"]
        .as_i64()
        .filter(|v| *v >= 0)
        .ok_or_else(|| Error::conflict("invalid_snapshot_revision"))?;
    if revision < old_revision {
        return Err(Error::conflict("plugin_snapshot_reset"));
    }
    let rows = page["events"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .ok_or_else(|| Error::conflict("invalid_event_page"))?;
    let mut changed = false;
    for event in rows {
        let seq = event["seq"]
            .as_i64()
            .filter(|n| *n >= 0 && *n <= 9_007_199_254_740_991)
            .ok_or_else(|| Error::conflict("invalid_native_sequence"))?;
        if event["run_id"] != remote || event["event"].as_str().is_none_or(|s| s.len() > 128) {
            return Err(Error::conflict("foreign_native_event"));
        }
        let raw = event.to_string();
        if raw.len() > 65536 {
            return Err(Error::conflict("agent_event_too_large"));
        }
        let old: Option<String> = tx
            .query_row(
                "SELECT value FROM agent_events WHERE run=? AND seq=?",
                params![key, seq],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        if let Some(old) = old {
            if old != raw {
                return Err(Error::conflict("event_sequence_conflict"));
            }
        } else {
            tx.execute(
                "INSERT INTO agent_events(run,seq,value,bytes) VALUES(?,?,?,?)",
                params![key, seq, raw, raw.len()],
            )
            .map_err(storage)?;
            changed = true;
        }
    }
    let mut rewind = next;
    if page["resyncRequired"] == true {
        rewind = page["rewindAfterSeq"]
            .as_i64()
            .filter(|v| *v >= -1 && *v <= old_after)
            .ok_or_else(|| Error::conflict("invalid_repair_cursor"))?;
    } else if next < old_after {
        return Err(Error::conflict("regressing_agent_cursor"));
    }
    let mut value: Value = serde_json::from_str(&raw).map_err(storage)?;
    let old_status = value["nativeStatus"].clone();
    let old_gap = (value["gap"].clone(), value["coverage"].clone());
    let collector_gap = page["gap"] == true || page["resyncRequired"] == true;
    if (collector_gap && value["collectorGap"] != true)
        || (page["resyncRequired"] == true && revision > old_revision)
    {
        value["gapRevision"] = json!(value["gapRevision"].as_u64().unwrap_or(0).saturating_add(1));
        changed = true;
    }
    value["collectorGap"] = json!(collector_gap);
    let old_stream = (value["streamState"].clone(), value["error"].clone());
    value["nativeStatus"] = status.clone();
    value["status"] = status["status"].clone();
    value["statusAt"] = json!(now());
    value["capabilities"] = b.cap.clone();
    value["controls"] = json!(decorated_controls(&tx, b, &remote, status)?);
    value["error"] = Value::Null;
    value["coverage"] = page["coverage"].clone();
    value["gap"] =
        json!(value["gap"] == true || page["gap"] == true || page["resyncRequired"] == true);
    let collector_paused = page["state"] == "paused"
        || page["error"].as_str().is_some()
        || page["collectorError"].as_str().is_some();
    let auth_paused = page["error"] == "gateway_auth_required"
        || page["collectorError"] == "gateway_auth_required";
    let settled = terminal(status)
        && page["hasMore"] != true
        && page["resyncRequired"] != true
        && !collector_paused;
    value["streamState"] = json!(if settled {
        "settled"
    } else if auth_paused {
        "auth_required"
    } else if collector_paused {
        "paused"
    } else {
        "observing"
    });
    if collector_paused {
        value["error"] = json!(if auth_paused {
            "agent_auth_required"
        } else {
            "agent_stream_paused"
        });
        if let Some(controls) = value["controls"].as_array_mut() {
            for control in controls {
                control["available"] = json!(false);
            }
        }
    }
    changed |= old_stream != (value["streamState"].clone(), value["error"].clone());
    let mut partial = String::new();
    let mut tools = serde_json::Map::new();
    let mut terminal_event = false;
    let mut q = tx
        .prepare("SELECT value FROM agent_events WHERE run=? ORDER BY seq")
        .map_err(storage)?;
    let events = q
        .query_map([key], |r| r.get::<_, String>(0))
        .map_err(storage)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(storage)?;
    drop(q);
    for raw in events {
        let e: Value = serde_json::from_str(&raw).map_err(storage)?;
        if e["event"] == "message.delta" {
            if let Some(delta) = e["delta"].as_str() {
                if partial.len() + delta.len() <= 262144 {
                    partial.push_str(delta)
                } else {
                    value["partialTruncated"] = json!(true);
                }
            }
        }
        if matches!(e["event"].as_str(), Some("tool.started" | "tool.completed")) {
            let tool = e["tool_call_id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("event:{}", e["seq"]));
            tools.insert(tool, e.clone());
        }
        if e["event"].as_str().is_some_and(|s| {
            matches!(
                s,
                "run.completed"
                    | "run.failed"
                    | "run.cancelled"
                    | "run.interrupted"
                    | "run.unknown"
            )
        }) {
            terminal_event = true;
        }
    }
    value["partialAssistant"] = json!(partial);
    value["tools"] = json!(tools);
    value["terminalEventObserved"] = json!(terminal_event);
    if settled && !terminal_event {
        value["gap"] = json!(true);
        value["terminalRecoveredFromStatus"] = json!(true);
    }
    // Eviction is explicit. Even an evicted late sequence advances the delivery
    // watermark, forcing snapshot/history reconciliation rather than silent loss.
    loop {
        let (n, bytes): (i64, i64) = tx
            .query_row(
                "SELECT count(*),COALESCE(sum(bytes),0) FROM agent_events WHERE run=?",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(storage)?;
        if n <= 2000 && bytes <= 2 * 1024 * 1024 {
            break;
        }
        let cursor: i64 = tx
            .query_row(
                "SELECT cursor FROM agent_events WHERE run=? ORDER BY seq LIMIT 1",
                [key],
                |r| r.get(0),
            )
            .map_err(storage)?;
        tx.execute("DELETE FROM agent_events WHERE cursor=?", [cursor])
            .map_err(storage)?;
        tx.execute(
            "UPDATE agent_runs SET watermark=MAX(watermark,?) WHERE id=?",
            params![cursor, key],
        )
        .map_err(storage)?;
        value["gap"] = json!(true);
    }
    changed |= old_gap != (value["gap"].clone(), value["coverage"].clone());
    let next_poll = if auth_paused {
        i64::MAX
    } else {
        now()
            + if collector_paused {
                30000
            } else if settled {
                86400000
            } else if page["hasMore"] == true || page["resyncRequired"] == true {
                100
            } else {
                5000
            }
    };
    tx.execute("UPDATE agent_runs SET value=?,after_seq=?,upstream_revision=?,revision=revision+?,next_poll=? WHERE id=?",params![value.to_string(),rewind,revision,if changed||old_status!=*status{1}else{0},next_poll,key]).map_err(storage)?;
    if changed || old_status != *status {
        pocket_server::live_store::chat(&tx).map_err(storage)?;
    }
    tx.commit().map_err(storage)?;
    Ok(())
}

fn gap_ack(c: &Config, key: &str, snapshot: &Value) -> Result<String> {
    let generation: String = db(c)?
        .query_row(
            "SELECT value FROM dataset_state WHERE key='generation'",
            [],
            |r| r.get(0),
        )
        .map_err(storage)?;
    Ok(hash(&json!([
        generation,
        key,
        snapshot["gap"],
        snapshot["gapRevision"],
        snapshot["resumeAfter"],
        snapshot["coverage"],
        snapshot["terminalRecoveredFromStatus"]
    ])))
}

pub fn events(c: &Config, key: &str, after: i64, limit: u64) -> Result<Value> {
    if after < 0 || !(1..=100).contains(&limit) {
        return Err(Error::bad("invalid_event_cursor"));
    }
    let r = run(c, key)?;
    let db = db(c)?;
    let watermark = r["resumeAfter"].as_i64().unwrap_or(0);
    let high: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(cursor),?) FROM agent_events WHERE run=?",
            params![watermark, key],
            |r| r.get(0),
        )
        .map_err(storage)?;
    if after < watermark {
        return Err(Error::conflict("cursor_gap"));
    }
    if after > high {
        return Err(Error::conflict("cursor_ahead"));
    }
    if after != 0
        && after != watermark
        && !db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_events WHERE run=? AND cursor=?)",
                params![key, after],
                |r| r.get::<_, bool>(0),
            )
            .map_err(storage)?
    {
        return Err(Error::conflict("cursor_gap"));
    }
    let mut q=db.prepare("SELECT cursor,seq,value FROM agent_events WHERE run=? AND cursor>? ORDER BY cursor LIMIT ?").map_err(storage)?;
    let rows=q.query_map(params![key,after,limit],|r|Ok(json!({"cursor":r.get::<_,i64>(0)?,"seq":r.get::<_,i64>(1)?,"event":serde_json::from_str::<Value>(&r.get::<_,String>(2)?).unwrap_or(Value::Null)}))).map_err(storage)?.collect::<std::result::Result<Vec<_>,_>>().map_err(storage)?;
    let mut bounded = vec![];
    let mut size = 0;
    for row in rows {
        size += row.to_string().len();
        if size > 524288 {
            break;
        }
        bounded.push(row);
    }
    let cursor = bounded
        .last()
        .and_then(|v| v["cursor"].as_i64())
        .unwrap_or(after);
    Ok(
        json!({"events":bounded,"cursor":cursor,"hasMore":cursor<high,"projectionRevision":r["projectionRevision"],"resumeAfter":watermark,"gap":r["gap"],"coverage":r["coverage"],"terminalRecoveredFromStatus":r["terminalRecoveredFromStatus"],"gapRevision":r["gapRevision"],"gapAck":gap_ack(c,key,&r)?}),
    )
}

/// Bound hot terminal payloads, not the lifetime number of turns. The immutable
/// action fingerprints/receipts, run/session identities and unknown work survive.
fn maintain(c: &Config, hot: u64) -> Result<usize> {
    let mut db = db(c)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage)?;
    let mut q=tx.prepare("SELECT id,value FROM agent_runs WHERE json_extract(value,'$.status') IN ('completed','failed','cancelled','interrupted') AND json_extract(value,'$.streamState')='settled' AND json_extract(value,'$.historyReconciled')=1 ORDER BY rowid DESC LIMIT -1 OFFSET ?").map_err(storage)?;
    let rows = q
        .query_map([hot], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(storage)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(storage)?;
    drop(q);
    for (key, raw) in &rows {
        let v: Value = serde_json::from_str(raw).map_err(storage)?;
        let high: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(cursor),0) FROM agent_events WHERE run=?",
                [key],
                |r| r.get(0),
            )
            .map_err(storage)?;
        tx.execute("DELETE FROM agent_events WHERE run=?", [key])
            .map_err(storage)?;
        let retired = json!({"status":v["status"],"streamState":"retired","payloadRetired":true,"historyReconciled":true,"gap":true,"controls":[],"coverage":{"scope":"native_history_recovery","complete":false,"reason":"confirmed_terminal_payload_retired"}});
        tx.execute("UPDATE agent_runs SET value=?,watermark=MAX(watermark,?),revision=revision+1,next_poll=? WHERE id=?",params![retired.to_string(),high,i64::MAX,key]).map_err(storage)?;
    }
    tx.commit().map_err(storage)?;
    Ok(rows.len())
}

pub async fn open_existing(c: &Config, source_id: &str, remote: &str) -> Result<Value> {
    let (b, _) = verified(c, source(source_id)?).await?;
    let v = b
        .call(c, "hermes.session.get", json!({"sessionId":remote}))
        .await?;
    b.current(c)?;
    if v["session"]["id"] != remote {
        return Err(Error::conflict("session_identity_mismatch"));
    }
    insert_session(
        c,
        &b,
        remote,
        v["session"]["title"].as_str().unwrap_or(remote),
    )
}
fn run_view(c: &Config, key: &str) -> Result<Value> {
    let mut r = run(c, key)?;
    let binding = bound(c, string(&r, "scope", 128)?)?;
    r["sourceId"] = binding["source"].clone();
    r["profile"] = binding["profile"].clone();
    r["backendId"] = binding["backendId"].clone();
    let writable = source(string(&binding, "source", 128)?)
        .is_ok_and(|s| s["enabled"] != false && s["allowSend"] == true);
    let fresh = now() - r["statusAt"].as_i64().unwrap_or(0) < 15_000;
    if !writable || !fresh {
        if let Some(a) = r["controls"].as_array_mut() {
            for p in a {
                p["available"] = json!(false);
            }
        }
    }
    r["gapAck"] = json!(gap_ack(c, key, &r)?);
    r.as_object_mut().unwrap().remove("scope");
    Ok(r)
}
pub fn used(c: &Config, source_id: &str) -> bool {
    db(c)
        .and_then(|db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_profiles WHERE source=?)",
                [source_id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(storage)
        })
        .unwrap_or(true)
}
pub fn start(c: Arc<Config>) {
    if c.live
        .agents
        .started
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    // Expose crash-left dispatches as uncertain; there is no resend worker.
    if let Ok(db) = db(&c) {
        let _=db.execute("UPDATE agent_actions SET status='uncertain',receipt=json_set(receipt,'$.status','uncertain') WHERE status='dispatching'",[]);
    }
    tokio::spawn(async move {
        loop {
            let keys=db(&c).and_then(|db|{let mut q=db.prepare("SELECT id FROM agent_runs WHERE next_poll<=? AND COALESCE(json_extract(value,'$.streamState'),'pending')<>'settled' ORDER BY next_poll LIMIT 16").map_err(storage)?;let rows=q.query_map([now()],|r|r.get::<_,String>(0)).map_err(storage)?.collect::<std::result::Result<Vec<_>,_>>().map_err(storage)?;Ok(rows)}).unwrap_or_default();
            for key in keys {
                let mut jobs = c.live.agents.jobs.lock().unwrap();
                if jobs.len() >= 4 {
                    break;
                }
                if !jobs.insert(key.clone()) {
                    continue;
                }
                drop(jobs);
                let c = c.clone();
                tokio::spawn(async move {
                    let _ = observe(&c, &key, false).await;
                    c.live.agents.jobs.lock().unwrap().remove(&key);
                });
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
}

#[derive(Deserialize)]
pub struct Page {
    #[serde(default)]
    offset: u64,
    #[serde(default = "default_limit")]
    limit: u64,
    #[serde(default)]
    after: i64,
    #[serde(default, rename = "gapAck")]
    gap_ack: Option<String>,
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    reconcile: bool,
}
fn default_limit() -> u64 {
    100
}
#[derive(serde::Deserialize)]
struct RunPage {
    #[serde(default)]
    offset: u64,
    #[serde(default = "default_run_limit")]
    limit: u64,
}
fn default_run_limit() -> u64 {
    50
}
pub fn router(_c: Arc<Config>) -> Router<Arc<Config>> {
    Router::new()
        .route("/v1/agents/sources/{source}/profiles", get(profiles_http))
        .route(
            "/v1/agents/sources/{source}/sessions",
            get(sessions_http).post(create_http),
        )
        .route("/v1/agents/sessions/{session}", get(session_http))
        .route("/v1/agents/sessions/{session}/history", get(history_http))
        .route(
            "/v1/agents/sessions/{session}/runs",
            get(runs_http).post(run_http),
        )
        .route("/v1/agents/runs/{run}", get(run_http_get))
        .route("/v1/agents/runs/{run}/actions", post(control_http))
        .route("/v1/agents/actions/{op}", get(action_http))
        .route("/v1/agents/runs/{run}/events", get(events_http))
        .route("/v1/agents/runs/{run}/stream", get(stream_http))
        .route_layer(axum::middleware::from_fn_with_state(
            _c,
            |State(c): State<Arc<Config>>,
             request: axum::extract::Request,
             next: axum::middleware::Next| async move {
                if let Err(e) = check(&c, request.headers()) {
                    return e.into_response();
                }
                next.run(request).await
            },
        ))
        .layer(axum::middleware::from_fn(
            |request: axum::extract::Request, next: axum::middleware::Next| async move {
                let mut response = next.run(request).await;
                response
                    .headers_mut()
                    .insert("cache-control", "no-store".parse().unwrap());
                response
                    .headers_mut()
                    .insert("x-content-type-options", "nosniff".parse().unwrap());
                response
            },
        ))
}
async fn profiles_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    profiles(&c, &key).await.map(Json)
}
async fn sessions_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    sessions(&c, &key, q.offset, q.limit).await.map(Json)
}
async fn create_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    mutate(&c, &key, None, None, "session.create", v)
        .await
        .map(Json)
}
async fn session_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    let mut s = session(&c, &key)?;
    let binding = bound(&c, string(&s, "scope", 128)?)?;
    s["sourceId"] = binding["source"].clone();
    let page = cached_run_page(&c, &key, 0, default_run_limit())?;
    s.as_object_mut().unwrap().remove("scope");
    s["runs"] = page["runs"].clone();
    s["nextRunOffset"] = page["nextOffset"].clone();
    s["runCount"] = page["total"].clone();
    Ok(Json(s))
}

/// Immutable admission order, independent of mutable status/projection revision.
/// The session index includes rowid, so only page identities/payloads are loaded.
fn cached_run_page(c: &Config, key: &str, offset: u64, limit: u64) -> Result<Value> {
    let offset = i64::try_from(offset).map_err(|_| Error::bad("invalid_pagination"))?;
    if !(1..=100).contains(&limit) {
        return Err(Error::bad("invalid_pagination"));
    }
    let db = db(&c)?;
    // Keep count and page identities from the same SQLite read snapshot.
    let tx = db.unchecked_transaction().map_err(storage)?;
    let total: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM agent_runs WHERE session=?",
            [key],
            |r| r.get(0),
        )
        .map_err(storage)?;
    let mut q = tx
        .prepare("SELECT id FROM agent_runs WHERE session=? ORDER BY rowid DESC LIMIT ? OFFSET ?")
        .map_err(storage)?;
    let ids = q
        .query_map(params![key, limit, offset], |r| r.get::<_, String>(0))
        .map_err(storage)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(storage)?;
    drop(q);
    tx.commit().map_err(storage)?;
    drop(db);
    let next = offset.saturating_add(ids.len() as i64);
    let runs = ids
        .iter()
        .map(|key| run_view(c, key))
        .collect::<Result<Vec<_>>>()?;
    Ok(
        json!({"sessionId":key,"runs":runs,"nextOffset":if next<total {json!(next)} else {Value::Null},"total":total}),
    )
}

async fn runs_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(q): Query<RunPage>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    // Unknown sessions must not look like valid empty collections.
    session(&c, &key)?;
    cached_run_page(&c, &key, q.offset, q.limit).map(Json)
}
async fn history_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    history(&c, &key, q.offset, q.limit).await.map(Json)
}
async fn run_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    let s = session(&c, &key)?;
    let binding = bound(&c, string(&s, "scope", 128)?)?;
    mutate(
        &c,
        string(&binding, "source", 128)?,
        Some(&key),
        None,
        "run.create",
        v,
    )
    .await
    .map(Json)
}
async fn run_http_get(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    if q.refresh {
        poll(&c, &key).await?;
    }
    run_view(&c, &key).map(Json)
}
async fn control_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    let kind = string(&v, "kind", 32)?.to_owned();
    let r = run(&c, &key)?;
    let binding = bound(&c, string(&r, "scope", 128)?)?;
    mutate(
        &c,
        string(&binding, "source", 128)?,
        r["sessionId"].as_str(),
        Some(&key),
        &kind,
        v,
    )
    .await
    .map(Json)
}
async fn action_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    action(&c, &key, q.reconcile).await.map(Json)
}
async fn events_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    events(&c, &key, q.after, q.limit).map(Json)
}
fn stream_gap_state(page: &Value) -> Value {
    page["gapAck"].clone()
}
async fn stream_http(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(key): Path<String>,
    Query(q): Query<Page>,
) -> Result<Sse<ReceiverStream<std::result::Result<Event, Infallible>>>> {
    check(&c, &h)?;
    let mut after = h
        .get("last-event-id")
        .map(|s| {
            s.to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| Error::bad("invalid_event_cursor"))
        })
        .transpose()?
        .unwrap_or(q.after);
    let (initial, cursor_error) = match events(&c, &key, after, 100) {
        Ok(page) => (page, None),
        Err(e) if matches!(e.code.as_str(), "cursor_gap" | "cursor_ahead") => {
            after = run(&c, &key)?["resumeAfter"].as_i64().unwrap_or(0);
            (events(&c, &key, after, 100)?, Some(e.code))
        }
        Err(e) => return Err(e),
    };
    let (sender, receiver) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        let expires = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut gap_state = stream_gap_state(&initial);
        let mut needs_resync = cursor_error.is_some()
            || (initial["gap"] == true && q.gap_ack.as_deref() != initial["gapAck"].as_str());
        while tokio::time::Instant::now() < expires && !sender.is_closed() {
            let page = match events(&c, &key, after, 100) {
                Ok(v) => v,
                Err(_) => {
                    let _ = sender
                        .send(Ok(Event::default().event("resync").data("{}")))
                        .await;
                    break;
                }
            };
            let next_gap_state = stream_gap_state(&page);
            needs_resync |= page["gap"] == true && next_gap_state != gap_state;
            gap_state = next_gap_state;
            if needs_resync {
                let recovery = json!({"reason":cursor_error,"gapAck":page["gapAck"],"gap":page["gap"],"coverage":page["coverage"],"projectionRevision":page["projectionRevision"],"resumeAfter":page["resumeAfter"]});
                let _ = sender
                    .send(Ok(Event::default()
                        .event("resync")
                        .data(recovery.to_string())))
                    .await;
                break;
            }
            for item in page["events"].as_array().into_iter().flatten() {
                after = item["cursor"].as_i64().unwrap();
                if sender
                    .send(Ok(Event::default()
                        .event("agent.event")
                        .id(after.to_string())
                        .data(item.to_string())))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            if sender
                .send(Ok(Event::default()
                    .event("heartbeat")
                    .data(json!({"cursor":after}).to_string())))
                .await
                .is_err()
            {
                return;
            }
            tokio::select! {_=sender.closed()=>break,_=tokio::time::sleep(Duration::from_secs(1))=>{}}
        }
    });
    Ok(Sse::new(ReceiverStream::new(receiver)))
}

pub async fn admin_profiles(
    State(c): State<Arc<Config>>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    profiles(&c, &key).await.map(Json)
}
pub async fn admin_connection_profiles(
    State(c): State<Arc<Config>>,
    Path(connection): Path<String>,
) -> Result<Json<Value>> {
    let (base, token, _) = descriptor(&c, &connection).await?;
    c.live
        .agents
        .request(Request {
            base,
            token,
            method: reqwest::Method::POST,
            path: format!(
                "/proxy/{}/operations/hermes.profiles.list",
                segment(&connection)
            ),
            body: Some(json!({})),
        })
        .await
        .map(Json)
}
pub fn chat_error(e: Error) -> (StatusCode, String) {
    (e.status, e.code)
}

#[cfg(test)]
#[path = "../tests/support/agent_chat.rs"]
mod tests;
