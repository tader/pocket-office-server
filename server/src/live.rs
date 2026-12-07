//! Authenticated downstream SSE; passive streams never renew foreground leases.
use crate::{authorized, Config};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, Sse},
    Json,
};
use pocket_server::live_store::Store;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::{mpsc, Notify};
use tokio_stream::wrappers::ReceiverStream;
type Result<T> = std::result::Result<T, (StatusCode, String)>;
pub struct Runtime {
    pub agents: Arc<crate::chat::agent::Runtime>,
    pub active_chat: Arc<crate::active_chat::Runtime>,
    pub wake: Notify,
    pub manual: Arc<tokio::sync::Semaphore>,
    pub configuration: std::sync::RwLock<()>,
    pub generation: std::sync::atomic::AtomicU64,
}
impl Runtime {
    pub fn new() -> Self {
        Self {
            agents: Arc::new(crate::chat::agent::Runtime::default()),
            active_chat: Arc::new(crate::active_chat::Runtime::default()),
            wake: Notify::new(),
            manual: Arc::new(tokio::sync::Semaphore::new(2)),
            configuration: std::sync::RwLock::new(()),
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }
}
fn storage(e: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
fn check(c: &Config, h: &HeaderMap) -> Result<()> {
    if authorized(h, c) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()))
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    client_id: String,
    active: bool,
}
#[derive(Deserialize, Default)]
pub struct Cursor {
    #[serde(default)]
    cursor: i64,
}
fn activity(c: &Config, input: Activity) -> Result<Json<Value>> {
    let now = chrono::Utc::now().timestamp_millis();
    let state = Store::open(&c.db)
        .map_err(storage)?
        .activity(&input.client_id, input.active, now)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    c.live.wake.notify_one();
    Ok(Json(state))
}
pub async fn device_activity(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Json(input): Json<Activity>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    activity(&c, input)
}
pub async fn admin_activity(
    State(c): State<Arc<Config>>,
    Json(input): Json<Activity>,
) -> Result<Json<Value>> {
    activity(&c, input)
}
fn state(c: &Config) -> Result<Json<Value>> {
    let s = Store::open(&c.db).map_err(storage)?;
    Ok(Json(
        json!({"cursor":s.cursor().map_err(storage)?,"activity":s.activity_state(chrono::Utc::now().timestamp_millis()).map_err(storage)?,"protocol":1,"sources":crate::upstream::source_states(c),"upstream":crate::upstream::control_state(c)}),
    ))
}
pub async fn device_state(State(c): State<Arc<Config>>, h: HeaderMap) -> Result<Json<Value>> {
    check(&c, &h)?;
    crate::chat::dataset_check(&h,&c)?;
    state(&c)
}
pub async fn admin_state(State(c): State<Arc<Config>>) -> Result<Json<Value>> {
    state(&c)
}
fn changes(c: &Config, cursor: i64) -> Result<Json<Value>> {
    Store::open(&c.db)
        .map_err(storage)?
        .events(cursor)
        .map(Json)
        .map_err(|e| (StatusCode::CONFLICT, e))
}
pub async fn device_changes(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Query(q): Query<Cursor>,
) -> Result<Json<Value>> {
    check(&c, &h)?;
    changes(&c, q.cursor)
}
pub async fn admin_changes(
    State(c): State<Arc<Config>>,
    Query(q): Query<Cursor>,
) -> Result<Json<Value>> {
    changes(&c, q.cursor)
}
async fn stream(
    c: Arc<Config>,
    h: HeaderMap,
    q: Cursor,
) -> Result<Sse<ReceiverStream<std::result::Result<Event, Infallible>>>> {
    let mut cursor = h
        .get("last-event-id")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.parse::<i64>())
        .transpose()
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid cursor".into()))?
        .unwrap_or(q.cursor);
    let _ = changes(&c, cursor)?;
    let (sender, receiver) = mpsc::channel(16);
    tokio::spawn(async move {
        // Periodic close also revalidates proxy/session authentication on web reconnect.
        let expires = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut heartbeat = tokio::time::Instant::now();
        // Flush the handshake immediately, even when the feed is currently empty.
        if sender
            .send(Ok(Event::default()
                .event("heartbeat")
                .data(json!({"cursor":cursor}).to_string())))
            .await
            .is_err()
        {
            return;
        }
        loop {
            tokio::select! {_ = sender.closed()=>break,_=tick.tick()=>{}}
            if tokio::time::Instant::now() >= expires {
                break;
            }
            let page = match Store::open(&c.db).and_then(|s| s.events(cursor)) {
                Ok(v) => v,
                Err(_) => {
                    let _ = sender
                        .send(Ok(Event::default().event("resync").data("{}")))
                        .await;
                    break;
                }
            };
            for change in page["changes"].as_array().into_iter().flatten() {
                let id = change["cursor"].as_i64().unwrap_or(cursor);
                if sender
                    .send(Ok(Event::default()
                        .event("change")
                        .id(id.to_string())
                        .data(change.to_string())))
                    .await
                    .is_err()
                {
                    return;
                }
                cursor = id;
            }
            if heartbeat.elapsed() >= Duration::from_secs(20) {
                if sender
                    .send(Ok(Event::default()
                        .event("heartbeat")
                        .data(json!({"cursor":cursor}).to_string())))
                    .await
                    .is_err()
                {
                    break;
                }
                heartbeat = tokio::time::Instant::now();
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(receiver)))
}
pub async fn device_events(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Query(q): Query<Cursor>,
) -> Result<Sse<ReceiverStream<std::result::Result<Event, Infallible>>>> {
    check(&c, &h)?;
    stream(c, h, q).await
}
pub async fn admin_events(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Query(q): Query<Cursor>,
) -> Result<Sse<ReceiverStream<std::result::Result<Event, Infallible>>>> {
    stream(c, h, q).await
}
pub fn polling(c: &Config) -> bool {
    Store::open(&c.db)
        .and_then(|s| s.activity_state(chrono::Utc::now().timestamp_millis()))
        .is_ok_and(|v| v["polling"] == true)
}
pub fn start(c: Arc<Config>) {
    if let Ok(s) = Store::open(&c.db) {
        let _ = s.clear_activity();
    }
    crate::upstream::start(c.clone());
    crate::chat::start_active(c.clone());
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        loop {
            timer.tick().await;
            let path = c.db.clone();
            let _ = tokio::task::spawn_blocking(move || {
                Store::open(&path).and_then(|mut s| s.prune(chrono::Utc::now().timestamp_millis()))
            })
            .await;
        }
    });
}

pub async fn device_refresh(State(c): State<Arc<Config>>, h: HeaderMap) -> Result<Json<Value>> {
    check(&c, &h)?;
    crate::upstream::manual_refresh(c).map(Json)
}
pub async fn admin_refresh(State(c): State<Arc<Config>>) -> Result<Json<Value>> {
    crate::upstream::manual_refresh(c).map(Json)
}
