//! Shared-contract receive/control loop; only foreground clients renew activity.
use crate::{
    admin, calendar,
    contracts::{self, Failure},
    Config,
};
use axum::http::StatusCode;
use pocket_server::live_store::Store;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::task::JoinHandle;
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn bad(code: &'static str) -> Failure {
    Failure {
        status: StatusCode::BAD_GATEWAY,
        code,
        retry_ms: 60000,
    }
}
fn store(c: &Config) -> std::result::Result<Store, Failure> {
    Store::open(&c.db).map_err(|_| bad("storage_failed"))
}
pub fn changed(c: &Config) {
    c.live.active_chat.reset();
    c.live.generation.fetch_add(1, Ordering::SeqCst);
    c.live.wake.notify_one();
    if let Ok(store) = store(c) {
        let _ = store.invalidate("source", None, true);
    }
}
pub fn source_states(c: &Config) -> Value {
    let Ok(s) = store(c) else { return json!([]) };
    let Ok(mut q) = s
        .db
        .prepare("SELECT connection,status,next_retry FROM upstream_sources ORDER BY connection")
    else {
        return json!([]);
    };
    let rows=q.query_map([],|r|Ok(json!({"connectionId":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?,"nextAllowed":r.get::<_,i64>(2)?}))).and_then(|r|r.collect::<std::result::Result<Vec<_>,_>>()).unwrap_or_default();
    json!(rows)
}
fn status(c: &Config, connection: &str, state: &str, retry: i64) {
    if let Ok(s) = store(c) {
        let previous =
            s.db.query_row(
                "SELECT status,next_retry FROM upstream_sources WHERE connection=?",
                [connection],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .ok();
        if state == "ready" && previous.as_ref().is_some_and(|(s, _)| s == "auth_required") {
            c.live.active_chat.resume(connection);
        }
        if previous.is_some_and(|(s, t)| s == state && t == retry) {
            return;
        }
        if s.db.execute("INSERT INTO upstream_sources VALUES(?,?,?) ON CONFLICT(connection) DO UPDATE SET status=excluded.status,next_retry=excluded.next_retry",params![connection,state,retry]).is_ok(){let _=s.invalidate("source",Some(connection),false);}
    }
}
pub fn source_success(c: &Config, connection: &str) {
    if let Ok(s) = store(c) {
        let state =
            s.db.query_row(
                "SELECT status FROM upstream_sources WHERE connection=?",
                [connection],
                |r| r.get::<_, String>(0),
            )
            .ok();
        if state.as_deref() == Some("auth_required") {
            status(c, connection, "ready", 0);
        }
    }
}
fn control_failure(c: &Config, d: &Desired, error: &Failure) {
    if let Ok(s) = store(c) {
        let _=s.db.execute("INSERT INTO upstream_control VALUES(?,?,?) ON CONFLICT(binding) DO UPDATE SET status=excluded.status,next_retry=excluded.next_retry",params![binding(d,&d.ids),if error.status==StatusCode::UNAUTHORIZED{"auth_required"}else{error.code},now()+error.retry_ms as i64]);
        let _ = s.invalidate("source", None, false);
    }
}
pub fn control_state(c: &Config) -> Value {
    let Ok(d) = desired(c) else {
        return json!({"status":"invalid_configuration"});
    };
    if d.base.is_empty() || d.token.is_empty() {
        return json!({"status":"not_configured"});
    }
    store(c)
        .ok()
        .and_then(|s| {
            s.db.query_row(
                "SELECT status,next_retry FROM upstream_control WHERE binding=?",
                [binding(&d, &d.ids)],
                |r| Ok(json!({"status":r.get::<_,String>(0)?,"nextAllowed":r.get::<_,i64>(1)?})),
            )
            .ok()
        })
        .unwrap_or(json!({"status":"ready"}))
}
pub fn source_failure(c: &Config, connection: &str, error: &Failure) {
    if error.code == "switchboard_auth_required" {
        if let Ok(d) = desired(c) {
            control_failure(c, &d, error);
        }
        return;
    }
    match error.code {
        "authentication_required" => status(c, connection, "auth_required", 0),
        "rate_limited" => status(c, connection, "backoff", now() + error.retry_ms as i64),
        "switchboard_unavailable" | "incomplete_response" => {
            status(c, connection, "backoff", now() + error.retry_ms as i64)
        }
        _ => {}
    }
}
pub fn can_read(c: &Config, connection: &str) -> bool {
    let Ok(s) = store(c) else { return false };
    match s
        .db
        .query_row(
            "SELECT status,next_retry FROM upstream_sources WHERE connection=?",
            [connection],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
    {
        Ok(None) => true,
        Ok(Some((state, retry))) => {
            state != "auth_required" && state != "access_revoked" && retry <= now()
        }
        Err(_) => false,
    }
}
pub fn check_read(c: &Config, connection: &str) -> std::result::Result<(), (StatusCode, String)> {
    let control = control_state(c);
    if control["status"] == "auth_required" {
        return Err((
            StatusCode::CONFLICT,
            "switchboard_authentication_required".into(),
        ));
    }
    if control["nextAllowed"].as_i64().unwrap_or(0) > now() || !can_read(c, connection) {
        return Err((StatusCode::CONFLICT, "source_paused".into()));
    }
    Ok(())
}
/// Queue explicit read refreshes; this grants no client activity and never bypasses cooldowns.
pub fn manual_refresh(c: Arc<Config>) -> std::result::Result<Value, (StatusCode, String)> {
    if !crate::live::polling(&c) {
        return Ok(json!({"queued":0,"reason":"inactive"}));
    }
    let d = desired(&c).map_err(Failure::public)?;
    let s = store(&c).map_err(Failure::public)?;
    let subscription: Option<String> =
        s.db.query_row(
            "SELECT subscription FROM upstream_live WHERE id=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "storage_failed".into()))?;
    let Some(subscription) = subscription else {
        return Ok(json!({"queued":0,"reason":"waiting_for_subscription"}));
    };
    if uuid::Uuid::parse_str(&subscription).is_err() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid_subscription".into(),
        ));
    }
    let mut queued = 0;
    for id in &d.ids {
        if check_read(&c, id).is_err() {
            continue;
        }
        let requested = now();
        let changed=s.db.execute("INSERT INTO live_refresh VALUES(?,?,1) ON CONFLICT(connection) DO UPDATE SET requested=excluded.requested,pending=1 WHERE (live_refresh.pending=0 AND live_refresh.requested<?) OR live_refresh.requested<?",params![id,requested,requested-10000,requested-60000]).map_err(|_|(StatusCode::INTERNAL_SERVER_ERROR,"storage_failed".into()))?;
        if changed == 0 {
            continue;
        }
        queued += 1;
        let c = c.clone();
        let d = d.clone();
        let id = id.clone();
        let subscription = subscription.clone();
        tokio::spawn(async move {
            let permit = c.live.manual.clone().acquire_owned().await;
            if let Ok(_permit) = permit {
                let run = async {
                    if d.revision != c.live.generation.load(Ordering::SeqCst)
                        || !crate::live::polling(&c)
                        || check_read(&c, &id).is_err()
                    {
                        return;
                    }
                    let status = match api(
                        &d,
                        reqwest::Method::GET,
                        &format!("/api/contracts/v1/subscriptions/{subscription}/status"),
                        None,
                    )
                    .await
                    {
                        Ok(v) => v,
                        Err(e) => {
                            control_failure(&c, &d, &e);
                            return;
                        }
                    };
                    let included = status["sources"]
                        .as_array()
                        .is_some_and(|sources| sources.iter().any(|s| s["connectionId"] == id));
                    if !included
                        || d.revision != c.live.generation.load(Ordering::SeqCst)
                        || !crate::live::polling(&c)
                        || check_read(&c, &id).is_err()
                    {
                        return;
                    }
                    match api(
                        &d,
                        reqwest::Method::POST,
                        &format!("/api/contracts/v1/subscriptions/{subscription}/refresh"),
                        Some(&json!({"connectionId":id})),
                    )
                    .await
                    {
                        Ok(value) if d.revision == c.live.generation.load(Ordering::SeqCst) => {
                            match value["status"].as_str() {
                                Some("auth_required") => {
                                    super::upstream::status(&c, &id, "auth_required", 0)
                                }
                                Some("failed") => {
                                    let delay = value["retryAfterMs"]
                                        .as_i64()
                                        .unwrap_or(60_000)
                                        .clamp(1, 86_400_000);
                                    super::upstream::status(&c, &id, "backoff", now() + delay);
                                }
                                Some("completed" | "coalesced" | "unsupported") => {
                                    // Unsupported collectors can still support direct reads.
                                    // Never treat idle or unknown results as successful collection.
                                    let _ = dirty(&c, &[id.clone()]);
                                    if let Ok(s) = store(&c) {
                                        let _ = s.invalidate("chat", Some(&id), false);
                                    }
                                    c.live.wake.notify_one();
                                }
                                _ => {}
                            }
                        }
                        Err(e) if d.revision == c.live.generation.load(Ordering::SeqCst) => {
                            source_failure(&c, &id, &e)
                        }
                        _ => {}
                    }
                };
                run.await;
            }
            if let Ok(s) = store(&c) {
                let _ = s.db.execute(
                    "UPDATE live_refresh SET pending=0 WHERE connection=? AND requested=?",
                    params![id, requested],
                );
            }
        });
    }
    Ok(json!({"queued":queued,"reason":if queued==0{"paused_or_coalesced"}else{"queued"}}))
}
#[derive(Clone)]
struct Desired {
    base: String,
    token: String,
    ids: Vec<String>,
    revision: u64,
}
fn desired(c: &Config) -> std::result::Result<Desired, Failure> {
    let _configuration = c
        .live
        .configuration
        .read()
        .unwrap_or_else(|e| e.into_inner());
    let (base, token) = admin::switchboard(c);
    let db = admin::db(c).map_err(|_| bad("storage_failed"))?;
    let mut q = db
        .prepare("SELECT config FROM calendars")
        .map_err(|_| bad("storage_failed"))?;
    let cfgs = q
        .query_map([], |r| r.get::<_, String>(0))
        .and_then(|r| r.collect::<std::result::Result<Vec<_>, _>>())
        .map_err(|_| bad("storage_failed"))?;
    let mut ids = BTreeSet::new();
    for raw in cfgs {
        let v: Value = serde_json::from_str(&raw).map_err(|_| bad("invalid_configuration"))?;
        if v["enabled"] == true && v["contract"] == true {
            if let Some(id) = v["connection"].as_str() {
                ids.insert(id.to_owned());
            }
        }
    }
    for source in crate::chat::sources_config().unwrap_or_default() {
        if source["contract"] == true && source["enabled"] != false {
            if let Some(id) = source["connection"].as_str() {
                ids.insert(id.to_owned());
            }
        }
    }
    {
        let mut q = db
            .prepare(
                "SELECT id FROM email_accounts WHERE id IN (SELECT id FROM email_account_settings WHERE enabled=1)",
            )
            .map_err(|_| bad("storage_failed"))?;
        let rows = q
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|_| bad("storage_failed"))?;
        for row in rows {
            ids.insert(row.map_err(|_| bad("storage_failed"))?);
        }
    }
    Ok(Desired {
        base,
        token,
        ids: ids.into_iter().collect(),
        revision: c.live.generation.load(Ordering::SeqCst),
    })
}
fn binding(d: &Desired, ids: &[String]) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!([d.base, d.token, ids])).unwrap())
    )
}
async fn api(
    d: &Desired,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> std::result::Result<Value, Failure> {
    contracts::request_at(&d.base, &d.token, method, path, body).await
}
async fn accessible(c: &Config, d: &Desired) -> std::result::Result<Vec<String>, Failure> {
    let mut allowed = BTreeSet::new();
    for category in ["calendar", "messaging", "email"] {
        let data = api(
            d,
            reqwest::Method::GET,
            &format!("/api/contracts/v1/connections?category={category}"),
            None,
        )
        .await?;
        let rows = data["connections"]
            .as_array()
            .ok_or_else(|| bad("invalid_discovery"))?;
        if category == "messaging" {
            c.live.active_chat.discovery(&data);
        }
        for row in rows {
            let readable = row["operations"].as_array().is_some_and(|ops| {
                ops.iter().any(|op| {
                    matches!(
                        op.as_str(),
                        Some(
                            "calendar.events.list"
                                | "messaging.messages.list"
                                | "email.messages.list"
                        )
                    )
                })
            });
            if readable {
                if let Some(id) = row["id"].as_str() {
                    allowed.insert(id.to_owned());
                }
            }
        }
    }
    for id in &d.ids {
        if !allowed.contains(id) {
            status(c, id, "access_revoked", 0);
        }
    }
    Ok(d.ids
        .iter()
        .filter(|id| allowed.contains(*id))
        .cloned()
        .collect())
}
fn dirty(c: &Config, ids: &[String]) -> std::result::Result<(), Failure> {
    let mut s = store(c)?;
    let tx = s.db.transaction().map_err(|_| bad("storage_failed"))?;
    for id in ids {
        tx.execute("INSERT INTO upstream_dirty VALUES(?,?) ON CONFLICT(connection) DO UPDATE SET updated=MAX(upstream_dirty.updated+1,excluded.updated)",params![id,now()]).map_err(|_|bad("storage_failed"))?;
    }
    tx.commit().map_err(|_| bad("storage_failed"))
}
fn source_update(c: &Config, data: &Value) {
    for row in data["sources"].as_array().into_iter().flatten() {
        let Some(id) = row["connectionId"].as_str() else {
            continue;
        };
        if row["reconciliation"]["status"] == "auth_required"
            || row["native"]["status"] == "auth_required"
        {
            status(c, id, "auth_required", 0);
            continue;
        }
        let previous = store(c).ok().and_then(|s| {
            s.db.query_row(
                "SELECT status,next_retry FROM upstream_sources WHERE connection=?",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .ok()
        });
        // nextAllowed also carries the collector's ordinary refresh budget.
        // Ready/unsupported collectors do not prohibit direct resource reads.
        let collector_retry = if row["reconciliation"]["status"] == "backoff" {
            row["reconciliation"]["nextAllowed"].as_i64().unwrap_or(0)
        } else {
            0
        };
        let retry = collector_retry.max(
            previous
                .filter(|(state, _)| state == "backoff")
                .map(|(_, retry)| retry)
                .unwrap_or(0),
        );
        status(
            c,
            id,
            if retry > now() { "backoff" } else { "ready" },
            retry,
        );
    }
}
#[derive(Default)]
struct Frame {
    event: String,
    id: String,
    data: String,
}
impl Frame {
    fn line(&mut self, line: &str) -> std::result::Result<Option<Self>, Failure> {
        if line.is_empty() {
            if self.data.is_empty() {
                *self = Self::default();
                return Ok(None);
            }
            return Ok(Some(std::mem::take(self)));
        }
        if line.starts_with(':') {
            return Ok(None);
        }
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match name {
            "event" => self.event = value.into(),
            "id" => self.id = value.into(),
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            _ => {}
        }
        if self.data.len() > 262144 || self.id.len() > 128 || self.event.len() > 128 {
            return Err(bad("invalid_stream"));
        }
        Ok(None)
    }
}
async fn receive(
    c: Arc<Config>,
    d: Desired,
    ids: Vec<String>,
    binding: String,
    id: String,
    cursor: String,
) -> std::result::Result<(), Failure> {
    let mut response = contracts::client()
        .get(format!(
            "{}/api/contracts/v1/subscriptions/{id}/events",
            d.base.trim_end_matches('/')
        ))
        .bearer_auth(&d.token)
        .header("last-event-id", &cursor)
        .send()
        .await
        .map_err(|_| bad("stream_unavailable"))?;
    if response.status() == 401 {
        return Err(Failure {
            status: StatusCode::UNAUTHORIZED,
            code: "switchboard_auth_required",
            retry_ms: 60000,
        });
    }
    if response.status() == 409 {
        return Err(bad("invalid_cursor"));
    }
    if !response.status().is_success() {
        return Err(bad("stream_unavailable"));
    }
    let mut bytes = Vec::new();
    let mut frame = Frame::default();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| bad("stream_unavailable"))?
    {
        if chunk.len() > 1024 * 1024 {
            return Err(bad("invalid_stream"));
        }
        bytes.extend_from_slice(&chunk);
        let mut consumed = 0;
        while let Some(offset) = bytes[consumed..].iter().position(|b| *b == b'\n') {
            let end = consumed + offset;
            let line = std::str::from_utf8(&bytes[consumed..end])
                .map_err(|_| bad("invalid_stream"))?
                .trim_end_matches('\r');
            consumed = end + 1;
            if let Some(f) = frame.line(line)? {
                let _configuration = c
                    .live
                    .configuration
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                if c.live.generation.load(Ordering::SeqCst) != d.revision
                    || !crate::live::polling(&c)
                {
                    return Ok(());
                }
                let value: Value =
                    serde_json::from_str(&f.data).map_err(|_| bad("invalid_stream"))?;
                let (cursor, connection, category, resync) = match f.event.as_str() {
                    "heartbeat" => (
                        value["cursor"]
                            .as_i64()
                            .map(|n| n.to_string())
                            .ok_or_else(|| bad("invalid_stream"))?,
                        None,
                        None,
                        false,
                    ),
                    "change" => {
                        let connection = value["connectionId"]
                            .as_str()
                            .filter(|v| ids.iter().any(|id| id == *v))
                            .ok_or_else(|| bad("invalid_stream"))?;
                        let category = value["category"]
                            .as_str()
                            .filter(|v| matches!(*v, "calendar" | "messaging" | "email"))
                            .ok_or_else(|| bad("invalid_stream"))?;
                        (
                            f.id,
                            Some(connection),
                            Some(category),
                            value["type"] == "resync.required",
                        )
                    }
                    _ => return Err(bad("invalid_stream")),
                };
                let changed = store(&c)?
                    .receive_typed(&binding, &id, &cursor, connection, category, resync, now())
                    .map_err(|_| bad("storage_failed"))?;
                if changed && category == Some("calendar") {
                    c.live.wake.notify_one();
                }
            }
        }
        bytes.drain(..consumed);
        if bytes.len() > 262144 {
            return Err(bad("invalid_stream"));
        }
    }
    Err(bad("stream_closed"))
}
struct Session {
    d: Desired,
    ids: Vec<String>,
    binding: String,
    id: String,
    reader: JoinHandle<std::result::Result<(), Failure>>,
    last_active: Option<bool>,
    last_heartbeat: i64,
}
async fn stop(session: Session, remove: bool) {
    session.reader.abort();
    let _ = session.reader.await;
    if remove {
        let _ = api(
            &session.d,
            reqwest::Method::DELETE,
            &format!("/api/contracts/v1/subscriptions/{}", session.id),
            None,
        )
        .await;
    }
}
async fn session(
    c: Arc<Config>,
    d: Desired,
    ids: Vec<String>,
) -> std::result::Result<Session, Failure> {
    let key = binding(&d, &ids);
    let saved = store(&c)?
        .subscription(&key)
        .map_err(|_| bad("storage_failed"))?;
    let mut created = false;
    let (id, cursor) = if let Some((id, cursor)) = saved {
        match api(
            &d,
            reqwest::Method::GET,
            &format!("/api/contracts/v1/subscriptions/{id}/status"),
            None,
        )
        .await
        {
            Ok(status) => {
                source_update(&c, &status);
                (id, cursor)
            }
            Err(e) if matches!(e.status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN) => {
                created = true;
                (String::new(), String::new())
            }
            Err(e) => return Err(e),
        }
    } else {
        created = true;
        (String::new(), String::new())
    };
    let (id, cursor) = if created {
        let value = api(
            &d,
            reqwest::Method::POST,
            "/api/contracts/v1/subscriptions",
            Some(&json!({"connections":ids})),
        )
        .await?;
        let id = value["id"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            .ok_or_else(|| bad("invalid_subscription"))?
            .to_owned();
        let cursor = value["cursor"]
            .as_i64()
            .map(|n| n.to_string())
            .ok_or_else(|| bad("invalid_subscription"))?;
        store(&c)?
            .bind(&key, &id, &cursor)
            .map_err(|_| bad("storage_failed"))?;
        (id, cursor)
    } else {
        (id, cursor)
    };
    dirty(&c, &ids)?;
    for connection in &ids {
        let _ = store(&c)?.invalidate("source", Some(connection), true);
    }
    let reader = tokio::spawn(receive(
        c,
        d.clone(),
        ids.clone(),
        key.clone(),
        id.clone(),
        cursor,
    ));
    Ok(Session {
        d,
        ids,
        binding: key,
        id,
        reader,
        last_active: None,
        last_heartbeat: 0,
    })
}
async fn drain(c: Arc<Config>, ids: Vec<String>, revision: u64) {
    let rows = store(&c)
        .ok()
        .and_then(|s| {
            let mut q = s
                .db
                .prepare("SELECT connection,updated FROM upstream_dirty ORDER BY updated LIMIT 100")
                .ok()?;
            let rows = q
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .ok()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok();
            rows
        })
        .unwrap_or_default();
    for (connection, generation) in rows {
        if c.live.generation.load(Ordering::SeqCst) != revision || !crate::live::polling(&c) {
            return;
        }
        if !ids.contains(&connection) {
            if let Ok(s) = store(&c) {
                let _ = s.db.execute(
                    "DELETE FROM upstream_dirty WHERE connection=?",
                    [&connection],
                );
            }
            continue;
        }
        if !can_read(&c, &connection) {
            continue;
        }
        let calendars = admin::db(&c)
            .ok()
            .and_then(|db| {
                let mut q = db.prepare("SELECT id,config FROM calendars").ok()?;
                let rows = q
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .ok()?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .ok();
                rows
            })
            .unwrap_or_default();
        let mut retry = false;
        for (id, raw) in calendars {
            let Ok(cfg) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if cfg["contract"] == true && cfg["enabled"] == true && cfg["connection"] == connection
            {
                if let Err(error) = calendar::execute_auto(&c, &id, revision).await {
                    if !matches!(error.0, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) {
                        retry = true;
                    }
                }
            }
        }
        if let Ok(s) = store(&c) {
            if retry {
                if can_read(&c, &connection) {
                    status(&c, &connection, "backoff", now() + 60000);
                }
            } else {
                let _ = s.db.execute(
                    "DELETE FROM upstream_dirty WHERE connection=? AND updated=?",
                    params![connection, generation],
                );
            }
        }
    }
}
pub fn start(c: Arc<Config>) {
    tokio::spawn(async move {
        let mut current: Option<Session> = None;
        let mut worker: Option<JoinHandle<()>> = None;
        let mut next_control = 0;
        let mut next_work = 0;
        let mut last_revision = 0;
        let mut was_polling = false;
        loop {
            let activity = store(&c)
                .and_then(|s| s.activity_state(now()).map_err(|_| bad("storage_failed")))
                .unwrap_or(json!({}));
            let polling = activity["polling"] == true;
            let active = activity["active"] == true;
            let desired = desired(&c).ok();
            let revision = c.live.generation.load(Ordering::SeqCst);
            if revision != last_revision || (polling && !was_polling) {
                next_control = 0;
                next_work = 0;
            }
            if !polling
                || desired
                    .as_ref()
                    .is_none_or(|d| d.ids.is_empty() || d.base.is_empty() || d.token.is_empty())
            {
                if let Some(w) = worker.take() {
                    w.abort();
                    let _ = w.await;
                }
                if let Some(s) = current.take() {
                    stop(s, true).await;
                }
            } else {
                if worker.as_ref().is_some_and(|w| w.is_finished()) {
                    let _ = worker.take().unwrap().await;
                }
                if revision != last_revision {
                    next_control = 0;
                    next_work = 0;
                    if let Some(w) = worker.take() {
                        w.abort();
                        let _ = w.await;
                    }
                }
                if current.as_ref().is_some_and(|s| s.reader.is_finished()) {
                    let s = current.take().unwrap();
                    let stale = s.d.revision != revision;
                    let result = s.reader.await;
                    let failure = result
                        .ok()
                        .and_then(|r| r.err())
                        .unwrap_or_else(|| bad("stream_closed"));
                    let code = failure.code;
                    if stale {
                        let _ = api(
                            &s.d,
                            reqwest::Method::DELETE,
                            &format!("/api/contracts/v1/subscriptions/{}", s.id),
                            None,
                        )
                        .await;
                        next_control = 0;
                    } else if code == "invalid_cursor" {
                        if let Ok(db) = store(&c) {
                            let _ = db
                                .db
                                .execute("DELETE FROM upstream_live WHERE binding=?", [s.binding]);
                        }
                        let _ = api(
                            &s.d,
                            reqwest::Method::DELETE,
                            &format!("/api/contracts/v1/subscriptions/{}", s.id),
                            None,
                        )
                        .await;
                        next_control = now() + 1000;
                    } else {
                        control_failure(&c, &s.d, &failure);
                        next_control = now() + failure.retry_ms as i64;
                    }
                }
                if now() >= next_control {
                    let d = desired.unwrap();
                    let root_key = binding(&d, &d.ids);
                    let paused = store(&c)
                        .ok()
                        .and_then(|s| {
                            s.db.query_row(
                                "SELECT status,next_retry FROM upstream_control WHERE binding=?",
                                [&root_key],
                                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                            )
                            .ok()
                        })
                        .is_some_and(|(state, retry)| state == "auth_required" || retry > now());
                    if !paused {
                        let result = async {
                            let ids = accessible(&c, &d).await?;
                            if current.as_ref().is_some_and(|s| {
                                s.binding != binding(&d, &ids) || s.d.revision != revision
                            }) {
                                if let Some(s) = current.take() {
                                    stop(s, true).await;
                                }
                            }
                            if ids.is_empty() {
                                return Ok::<(), Failure>(());
                            }
                            if current.is_none() {
                                current = Some(session(c.clone(), d.clone(), ids).await?);
                            }
                            let s = current.as_ref().unwrap();
                            let status = api(
                                &s.d,
                                reqwest::Method::GET,
                                &format!("/api/contracts/v1/subscriptions/{}/status", s.id),
                                None,
                            )
                            .await?;
                            source_update(&c, &status);
                            Ok(())
                        }
                        .await;
                        match result {
                            Err(error) => {
                                control_failure(&c, &d, &error);
                                if let Some(s) = current.take() {
                                    stop(s, false).await;
                                }
                            }
                            Ok(()) => {
                                if let Ok(s) = store(&c) {
                                    if s.db
                                        .execute(
                                            "DELETE FROM upstream_control WHERE binding=?",
                                            [root_key],
                                        )
                                        .unwrap_or(0)
                                        > 0
                                    {
                                        let _ = s.invalidate("source", None, false);
                                    }
                                }
                            }
                        }
                    }
                    next_control = now() + 30000;
                }
                let mut activity_error = None;
                if let Some(s) = current.as_mut() {
                    if s.last_active != Some(active) || now() - s.last_heartbeat >= 30000 {
                        match api(
                            &s.d,
                            reqwest::Method::POST,
                            &format!("/api/contracts/v1/subscriptions/{}/activity", s.id),
                            Some(&json!({"active":active})),
                        )
                        .await
                        {
                            Ok(_) => {
                                s.last_active = Some(active);
                                s.last_heartbeat = now();
                            }
                            Err(error) => activity_error = Some(error),
                        }
                    }
                    if activity_error.is_none() && worker.is_none() && now() >= next_work {
                        worker = Some(tokio::spawn(drain(c.clone(), s.ids.clone(), revision)));
                        next_work = now() + 1000;
                    }
                }
                if let Some(error) = activity_error {
                    if let Some(w) = worker.take() {
                        w.abort();
                        let _ = w.await;
                    }
                    if let Some(s) = current.take() {
                        control_failure(&c, &s.d, &error);
                        stop(s, false).await;
                    }
                    next_control = now() + error.retry_ms as i64;
                }
            }
            last_revision = revision;
            was_polling = polling;
            let mut delay = 30000_i64;
            for deadline in [
                activity["activeUntil"].as_i64().unwrap_or(0),
                activity["pollUntil"].as_i64().unwrap_or(0),
                next_control,
            ] {
                if deadline > now() {
                    delay = delay.min(deadline - now());
                }
            }
            if current.is_some() {
                delay = delay.min(1000);
            }
            tokio::select! {_=c.live.wake.notified()=>{},_=tokio::time::sleep(Duration::from_millis(delay.max(10) as u64))=>{}}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sse_multiline_comments_and_frame_reset() {
        let mut parser = Frame::default();
        for line in [
            ": keepalive",
            "id: 12",
            "event: change",
            "retry: 500",
            "data: {",
            "data: \"type\":\"invalidated\"}",
        ] {
            assert!(parser.line(line).unwrap().is_none());
        }
        let frame = parser.line("").unwrap().unwrap();
        assert_eq!(frame.id, "12");
        assert_eq!(frame.event, "change");
        assert_eq!(
            serde_json::from_str::<Value>(&frame.data).unwrap()["type"],
            "invalidated"
        );
        assert!(parser.line("").unwrap().is_none());
        parser.line("event: heartbeat").unwrap();
        parser.line("data: {\"cursor\":13}").unwrap();
        let next = parser.line("").unwrap().unwrap();
        assert!(next.id.is_empty());
        assert_eq!(next.event, "heartbeat");
    }
    #[test]
    fn sse_bounds_accumulated_data_and_headers() {
        for line in [
            format!("id: {}", "x".repeat(129)),
            format!("event: {}", "x".repeat(129)),
        ] {
            assert_eq!(
                Frame::default().line(&line).err().unwrap().code,
                "invalid_stream"
            );
        }
        let mut parser = Frame::default();
        parser
            .line(&format!("data: {}", "x".repeat(262144)))
            .unwrap();
        assert_eq!(parser.line("data: x").err().unwrap().code, "invalid_stream");
    }
}
