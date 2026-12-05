use crate::Config;
use axum::{
    extract::{Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::Arc;
type Result<T> = std::result::Result<T, (StatusCode, String)>;
pub fn error(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, e.to_string())
}
pub fn db(c: &Config) -> Result<rusqlite::Connection> {
    let db = pocket_server::open(&c.db).map_err(error)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);CREATE TABLE IF NOT EXISTS calendars(id TEXT PRIMARY KEY,config TEXT NOT NULL,last_run TEXT,last_error TEXT,running INTEGER NOT NULL DEFAULT 0);CREATE TABLE IF NOT EXISTS calendar_links(source TEXT NOT NULL,external_id TEXT NOT NULL,entity TEXT NOT NULL,PRIMARY KEY(source,external_id));").map_err(error)?;
    Ok(db)
}
pub fn switchboard(c: &Config) -> (String, String) {
    let mut url = c.switchboard.clone();
    let mut token = c.switchboard_token.clone();
    if let Ok(db) = db(c) {
        if let Ok(mut q) = db.prepare(
            "SELECT key,value FROM settings WHERE key IN ('switchboardUrl','switchboardToken')",
        ) {
            if let Ok(rows) =
                q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            {
                for row in rows.flatten() {
                    if row.0 == "switchboardUrl" {
                        url = row.1;
                    } else {
                        token = row.1;
                    }
                }
            }
        }
    }
    (url, token)
}
fn header_value<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}
fn equal(a: &str, b: &str) -> bool {
    let mut diff = a.len() ^ b.len();
    for (i, v) in a.bytes().enumerate() {
        diff |= (v ^ b.as_bytes().get(i).copied().unwrap_or(0)) as usize
    }
    diff == 0
}
pub async fn guard(State(c): State<Arc<Config>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let username = header_value(h, "remote-user");
    if c.admin_proxy_key.len() < 32
        || !equal(header_value(h, "x-gemini-proxy-key"), &c.admin_proxy_key)
        || !c.admin_users.iter().any(|u| u == username)
    {
        return (StatusCode::UNAUTHORIZED, "Log in via Authelia").into_response();
    }
    if req.method() != axum::http::Method::GET
        && (header_value(h, "origin") != c.public_url || header_value(h, "x-gemini-request") != "1")
    {
        return (StatusCode::FORBIDDEN, "Invalid request origin").into_response();
    }
    let mut response = next.run(req).await;
    for(name,value)in [("cache-control","no-store"),("x-content-type-options","nosniff"),("referrer-policy","same-origin"),("content-security-policy","default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'")]{response.headers_mut().insert(axum::http::HeaderName::from_static(name),axum::http::HeaderValue::from_static(value));}
    response
}
pub fn router(c: Arc<Config>) -> Router<Arc<Config>> {
    Router::new()
        .route("/admin/releases/{id}", post(manual_apk_release).layer(axum::extract::DefaultBodyLimit::max(pocket_server::apk_release::MAX_APK)))
        .route(
            "/",
            get(|| async { Html(include_str!("../web/index.html")) }),
        )
        .route(
            "/ui.js",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    include_str!("../web/ui.js"),
                )
            }),
        )
        .route(
            "/ui.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/ui.css"),
                )
            }),
        )
        .route(
            "/documents.js",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    include_str!("../web/documents.js"),
                )
            }),
        )
        .route(
            "/feedback.js",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    include_str!("../web/feedback.js"),
                )
            }),
        )
        .route(
            "/admin/feedback/{id}/images/{image}",
            get(feedback_image).post(upload_image),
        )
        .route(
            "/admin/connections/{id}/calendars",
            get(crate::calendar::discover),
        )
        .route("/admin/state", get(state))
        .route(
            "/admin/feedback/plan",
            get(feedback_plan).post(save_feedback_plan),
        )
        .route("/admin/feedback/sprints", get(feedback_sprints))
        .route("/admin/feedback/sprints/{id}", get(feedback_sprint))
        .route("/admin/feedback/sprints/{id}/start", post(start_sprint_run))
        .route("/admin/feedback/sprints/{id}/start-items", post(start_item_sprint))
        .route("/admin/feedback/worker-settings", get(get_sprint_worker_settings).post(save_sprint_worker_settings))
        .route("/admin/feedback/runs", get(list_sprint_runs))
        .route("/admin/feedback/runs/{id}", get(get_sprint_run))
        .route("/admin/feedback/runs/{id}/approve", post(approve_sprint_run))
        .route("/admin/feedback/runs/{id}/item-runs", get(list_item_runs))
        .route("/admin/feedback/runs/{id}/item-releases", get(list_item_releases).post(request_item_release))
        .route("/admin/feedback/item-runs/{id}/approve", post(approve_item_run))
        .route("/admin/feedback/item-runs/{id}/retry", post(retry_item_run))
        .route("/admin/feedback/item-runs/{id}/plan-change", post(change_item_plan))
        .route("/admin/feedback/item-runs/{id}/answers", post(answer_item_question))
        .route("/admin/feedback/item-runs/{id}/comments", get(item_run_comments))
        .route("/admin/feedback/runs/{run}/items/{feedback}/comments", get(sprint_run_comments).post(add_sprint_run_comment))
        .route("/admin/feedback/runs/{run}/items/{feedback}/answers", post(answer_sprint_run_question))
        .route(
            "/admin/feedback/sprints/{id}/archive",
            post(archive_feedback_sprint),
        )
        .route(
            "/admin/feedback/sprints/{id}/restore",
            post(restore_feedback_sprint),
        )
        .route(
            "/feedback-board.js",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    include_str!("../web/feedback-board.js"),
                )
            }),
        )
        .route("/feedback-run.js", get(|| async { ([(header::CONTENT_TYPE, "application/javascript; charset=utf-8")], include_str!("../web/feedback-run.js")) }))
        .route(
            "/feedback-model.js",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    include_str!("../web/feedback-model.js"),
                )
            }),
        )
        .route("/admin/dataset", get(dataset))
        .route("/admin/dataset/export", get(export_dataset))
        .route(
            "/admin/dataset/review",
            post(review_dataset).layer(axum::extract::DefaultBodyLimit::max(100 * 1024 * 1024)),
        )
        .route("/admin/dataset/resume-writes", post(resume_dataset))
        .route(
            "/admin/connections/{id}/contract-calendars",
            get(crate::contracts::calendars),
        )
        .route(
            "/admin/contracts/connections",
            get(crate::contracts::discover),
        )
        .route(
            "/admin/connections/{id}/contracts",
            get(crate::contracts::describe),
        )
        .route("/admin/live/activity", post(crate::live::admin_activity))
        .route("/admin/live/refresh", post(crate::live::admin_refresh))
        .route("/admin/live/state", get(crate::live::admin_state))
        .route("/admin/live/changes", get(crate::live::admin_changes))
        .route("/admin/live/events", get(crate::live::admin_events))
        .route("/admin/entities", post(save_entity))
        .route("/admin/conflicts/{id}/resolve", post(resolve_conflict))
        .route("/admin/entity/{id}", get(entity))
        .route("/admin/document/{id}/versions", get(versions))
        .route("/admin/document/{id}/versions/{revision}", get(version))
        .route("/admin/document/{id}/restore", post(restore))
        .route("/admin/settings", get(settings).post(save_settings))
        .route("/admin/connections", get(connections))
        .route("/admin/agents/sources/{id}/profiles",get(crate::chat::agent::admin_profiles))
        .route("/admin/agents/connections/{id}/profiles",get(crate::chat::agent::admin_connection_profiles))
        .route(
            "/admin/chat-sources",
            get(chat_sources).post(save_chat_sources),
        )
        .route(
            "/admin/calendars",
            get(crate::calendar::list).post(crate::calendar::save),
        )
        .route("/admin/calendars/{id}/run", post(crate::calendar::run))
        .route(
            "/admin/calendars/{id}/delete",
            post(crate::calendar::delete),
        )
        .route(
            "/admin/email-accounts",
            get(crate::email::admin_accounts).post(crate::email::save_admin_accounts),
        )
        .route("/admin/connections/{id}/operations", get(operations))
        .route("/admin/device-token", post(device_token))
        .route_layer(axum::middleware::from_fn_with_state(c, guard))
}

#[derive(serde::Deserialize)]
#[serde(rename_all="camelCase")]
struct ManualRelease { version_code:i64, version_name:String, sha256:String }
async fn manual_apk_release(State(c):State<Arc<Config>>,Path(id):Path<String>,Query(q):Query<ManualRelease>,body:axum::body::Bytes)->Result<Json<Value>>{
 let result=tokio::task::spawn_blocking(move||{
  let mut db=pocket_server::open(&c.db)?;
  if pocket_server::archive::paused(&db){return Err("External writes paused".to_string())}
  pocket_server::apk_release::publish_manual(&mut db,&id,q.version_code,&q.version_name,&q.sha256,&body)
 }).await.map_err(error)?.map_err(error)?;
 Ok(Json(result))
}
async fn state(State(c): State<Arc<Config>>, h: HeaderMap) -> Result<Json<Value>> {
    let c2 = c.clone();
    let value=tokio::task::spawn_blocking(move||->Result<Value>{let db=db(&c2)?;let mut stmt=db.prepare("SELECT id,kind,CASE WHEN kind='feedback' THEN json_remove(payload,'$.image') ELSE payload END,revision,deleted,CASE WHEN kind='feedback' THEN length(json_extract(payload,'$.image'))>0 ELSE 0 END FROM entities ORDER BY rowid DESC").map_err(error)?;let records=stmt.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"kind":r.get::<_,String>(1)?,"payload":serde_json::from_str::<Value>(&r.get::<_,String>(2)?).unwrap_or(Value::Null),"revision":r.get::<_,i64>(3)?,"deleted":r.get::<_,bool>(4)?,"hasImage":r.get::<_,Option<bool>>(5)?.unwrap_or(false)}))).map_err(error)?.collect::<std::result::Result<Vec<_>,_>>().map_err(error)?;Ok(json!({"entities":records,"feedbackPlan":pocket_server::feedback_plan::read_on(&db).map_err(error)?,"conflicts":pocket_server::conflicts(&c2.db).map_err(error)?}))}).await.map_err(error)??;
    let mut value = value;
    value["user"] = json!(header_value(&h, "remote-user"));
    value["nativeOfficeSync"] = json!(true);
    Ok(Json(value))
}
async fn entity(State(c): State<Arc<Config>>, Path(id): Path<String>) -> Result<Json<Value>> {
    let db = db(&c)?;
    let value=db.query_row("SELECT kind,payload,revision,deleted FROM entities WHERE id=?",[&id],|r|Ok(json!({"id":id,"kind":r.get::<_,String>(0)?,"payload":serde_json::from_str::<Value>(&r.get::<_,String>(1)?).unwrap_or(Value::Null),"revision":r.get::<_,i64>(2)?,"deleted":r.get::<_,bool>(3)?}))).map_err(error)?;
    Ok(Json(value))
}
async fn save_entity(State(c): State<Arc<Config>>, Json(v): Json<Value>) -> Result<Json<Value>> {
    let id = v["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error("Missing identity"))?
        .to_string();
    let kind = v["kind"]
        .as_str()
        .ok_or_else(|| error("Missing kind"))?
        .to_string();
    let revision = v["revision"]
        .as_i64()
        .ok_or_else(|| error("Missing revision"))?;
    let payload = v["payload"].clone();
    if !payload.is_object() {
        return Err(error("Invalid document"));
    };
    if let Some(external) = payload.get("external") {
        if !external.is_null() {
            return Err(error("Imported calendar entries are read-only"));
        }
    }
    let db = db(&c)?;
    let imported: Option<String> = db
        .query_row("SELECT payload FROM entities WHERE id=?", [&id], |r| {
            r.get(0)
        })
        .ok();
    if imported
        .and_then(|p| serde_json::from_str::<Value>(&p).ok())
        .is_some_and(|p| p.get("external").is_some())
    {
        return Err(error("Imported calendar entries are read-only"));
    };
    drop(db);
    let op = pocket_server::Change {
        checkpoint_reason: None,
        op_id: v["opId"]
            .as_str()
            .ok_or_else(|| error("Missing operation identity"))?
            .to_owned(),
        entity_id: id,
        base_revision: revision,
        kind,
        payload,
        deleted: v["deleted"].as_bool().unwrap_or(false),
    };
    let dbpath = c.db.clone();
    let result =
        tokio::task::spawn_blocking(move || pocket_server::exchange_client(&dbpath, 0, vec![op]))
            .await
            .map_err(error)?
            .map_err(error)?;
    Ok(Json(result))
}
async fn settings(State(c): State<Arc<Config>>) -> Json<Value> {
    let (url, token) = switchboard(&c);
    Json(json!({"switchboardUrl":url,"hasToken":!token.is_empty(),"publicUrl":c.public_url}))
}
async fn save_settings(State(c): State<Arc<Config>>, Json(v): Json<Value>) -> Result<Json<Value>> {
    let _configuration = c
        .live
        .configuration
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let url = v["switchboardUrl"]
        .as_str()
        .unwrap_or("")
        .trim_end_matches('/');
    let parsed = reqwest::Url::parse(url).map_err(error)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(error("Invalid Switchboard URL"));
    };
    let mut storage = db(&c)?;
    let db = storage.transaction().map_err(error)?;
    db.execute(
        "INSERT OR REPLACE INTO settings VALUES('switchboardUrl',?)",
        [url],
    )
    .map_err(error)?;
    if let Some(token) = v["switchboardToken"].as_str().filter(|t| !t.is_empty()) {
        db.execute(
            "INSERT OR REPLACE INTO settings VALUES('switchboardToken',?)",
            [token],
        )
        .map_err(error)?;
    }
    db.commit().map_err(error)?;
    crate::upstream::changed(&c);
    Ok(Json(json!({"saved":true})))
}
async fn device_token(State(c): State<Arc<Config>>) -> Json<Value> {
    Json(json!({"token":c.key,"url":c.public_url}))
}
pub async fn switchboard_get(c: &Config, path: &str) -> Result<Value> {
    let (url, token) = switchboard(c);
    if url.is_empty() || token.is_empty() {
        return Err(error("Configure Switchboard and its access token first"));
    };
    let r = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(error)?
        .get(format!("{}{}", url.trim_end_matches('/'), path))
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| error("Switchboard unavailable"))?;
    if !r.status().is_success() {
        return Err(error(format!("Switchboard returned {}", r.status())));
    };
    r.json()
        .await
        .map_err(|_| error("Invalid Switchboard response"))
}
async fn connections(State(c): State<Arc<Config>>) -> Result<Json<Value>> {
    Ok(Json(switchboard_get(&c, "/api/connections").await?))
}
async fn operations(State(c): State<Arc<Config>>, Path(id): Path<String>) -> Result<Json<Value>> {
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(error("Invalid connection"));
    };
    Ok(Json(
        switchboard_get(&c, &format!("/api/connections/{id}/websocket/operations")).await?,
    ))
}
async fn chat_sources(State(_c): State<Arc<Config>>) -> Result<Json<Value>> {
    Ok(Json(
        json!({"sources":crate::chat::sources_config().map_err(|e|e)?}),
    ))
}
async fn save_chat_sources(
    State(c): State<Arc<Config>>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let _configuration = c
        .live
        .configuration
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let entries: Vec<Value> = serde_json::from_value(v["sources"].clone()).map_err(error)?;
    crate::chat::validate_sources(&entries)?;
    let db = db(&c)?;
    for old in crate::chat::sources_config()? {
        let agent_used=crate::chat::agent::is_source(&old)&&crate::chat::agent::used(&c,old["id"].as_str().unwrap());
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM chat_conversations WHERE source=?",
                [old["id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if (count > 0 || agent_used) && !entries.iter().any(|n| n["id"] == old["id"]) {
            return Err(error("A source with conversations cannot be removed"));
        }

        if let Some(new) = entries.iter().find(|n| n["id"] == old["id"]) {
            let used: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM chat_conversations WHERE source=?",
                    [old["id"].as_str().unwrap()],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if (used > 0 || agent_used)
                && (old["connection"] != new["connection"]
                    || (old["contract"] == true) != (new["contract"] == true)
                    || old["kind"] != new["kind"]
                    || old["sendArguments"] != new["sendArguments"])
            {
                return Err(error(
                    "A used source cannot change identity/profile; create a new source",
                ));
            }
            if agent_used && ["transport","profile","backendId"].iter().any(|k|old[*k]!=new[*k]) {
                return Err(error("A bound Hermes source requires a new source for a different profile/backend revision"));
            }
        }
    }
    let path = std::env::var("POCKET_CHAT_SOURCES")
        .map_err(|_| error("Chat source storage is not configured"))?;
    let temp = format!("{path}.tmp");
    std::fs::write(&temp, serde_json::to_vec_pretty(&entries).map_err(error)?).map_err(error)?;
    std::fs::rename(temp, path).map_err(error)?;
    crate::upstream::changed(&c);
    Ok(Json(json!({"saved":true})))
}

#[derive(serde::Deserialize)]
struct VersionQuery {
    before: Option<i64>,
    view: Option<String>,
}
async fn versions(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
    Query(q): Query<VersionQuery>,
) -> Result<Json<Value>> {
    Ok(Json(
        if q.view.as_deref() == Some("checkpoints") {
            pocket_server::document_checkpoints(&c.db, &id, q.before.unwrap_or(i64::MAX))
        } else {
            pocket_server::document_history(&c.db, &id, q.before.unwrap_or(i64::MAX))
        }
        .map_err(error)?,
    ))
}
async fn version(
    State(c): State<Arc<Config>>,
    Path((id, revision)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    Ok(Json(
        pocket_server::document_version(&c.db, &id, revision).map_err(error)?,
    ))
}
async fn restore(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let revision = v["version"]
        .as_i64()
        .ok_or_else(|| error("Missing version"))?;
    let archived = pocket_server::document_version(&c.db, &id, revision).map_err(error)?;
    if archived["deleted"] == true {
        return Err(error("Select a version before deletion"));
    }
    let op = pocket_server::Change {
        checkpoint_reason: Some("restore".into()),
        op_id: v["opId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| error("Missing operation identity"))?
            .to_owned(),
        entity_id: id,
        base_revision: v["revision"]
            .as_i64()
            .ok_or_else(|| error("Missing current revision"))?,
        kind: archived["kind"].as_str().unwrap().to_owned(),
        payload: archived["payload"].clone(),
        deleted: false,
    };
    let result =
        tokio::task::spawn_blocking(move || pocket_server::exchange_client(&c.db, 0, vec![op]))
            .await
            .map_err(error)?
            .map_err(error)?;
    Ok(Json(result))
}

pub(crate) async fn upload_image(
    State(c): State<Arc<Config>>,
    Path((id, image)): Path<(String, String)>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<Value>> {
    uuid::Uuid::parse_str(&image).map_err(error)?;
    if body.len() > 3 * 1024 * 1024 {
        return Err(error("Maximum 3 MiB per afbeelding"));
    }
    let mime = if body.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if body.starts_with(&[255, 216, 255]) {
        "image/jpeg"
    } else if body.starts_with(b"RIFF") && body.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return Err(error("Gebruik PNG, JPEG of WebP"));
    };
    if header_value(&h, "content-type") != mime {
        return Err(error("Afbeeldingstype klopt niet"));
    }
    let db = db(&c)?;
    let name = q
        .get("name")
        .cloned()
        .unwrap_or_else(|| "afbeelding".into());
    if name.len() > 1024 {
        return Err(error("Bestandsnaam te lang"));
    }
    db.execute(
        "DELETE FROM feedback_images WHERE used=0 AND created<unixepoch()-86400",
        [],
    )
    .map_err(error)?;
    db.execute("INSERT OR IGNORE INTO feedback_images(id,feedback,name,mime,body,created) VALUES(?,?,?,?,?,unixepoch())",rusqlite::params![image,id,name,mime,body.as_ref()]).map_err(error)?;
    let prior: (String, Vec<u8>) = db
        .query_row(
            "SELECT feedback,body FROM feedback_images WHERE id=?",
            [&image],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(error)?;
    if prior.0 != id || prior.1 != body.as_ref() {
        return Err(error("Image identity reused"));
    }
    Ok(Json(
        json!({"id":image,"name":name,"mime":mime,"size":body.len()}),
    ))
}
pub(crate) async fn feedback_image(
    State(c): State<Arc<Config>>,
    Path((id, image)): Path<(String, String)>,
) -> Result<Response> {
    let (mime, body): (String, Vec<u8>) = db(&c)?
        .query_row(
            "SELECT mime,body FROM feedback_images WHERE id=? AND feedback=?",
            rusqlite::params![image, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(error)?;
    Ok(([(header::CONTENT_TYPE, mime)], body).into_response())
}

async fn resolve_conflict(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    tokio::task::spawn_blocking(move || {
        pocket_server::resolve_conflict(&c.db, &id, &v)
            .map(Json)
            .map_err(error)
    })
    .await
    .map_err(error)?
}

async fn dataset(State(c): State<Arc<Config>>) -> Result<Json<Value>> {
    Ok(Json(
        pocket_server::archive::identity(&db(&c)?).map_err(error)?,
    ))
}
async fn export_dataset(State(c): State<Arc<Config>>) -> Result<Response> {
    let v = tokio::task::spawn_blocking(move || pocket_server::archive::export(&c.db))
        .await
        .map_err(error)?
        .map_err(error)?;
    Ok((
        [(
            header::CONTENT_DISPOSITION,
            "attachment; filename=gemini-dataset.json",
        )],
        Json(v),
    )
        .into_response())
}
async fn review_dataset(Json(v): Json<Value>) -> Result<Json<Value>> {
    Ok(Json(pocket_server::archive::review(&v).map_err(error)?))
}
async fn resume_dataset(State(c): State<Arc<Config>>, Json(v): Json<Value>) -> Result<Json<Value>> {
    let db = db(&c)?;
    let identity = pocket_server::archive::identity(&db).map_err(error)?;
    if v["datasetId"] != identity["datasetId"] || v["generation"] != identity["generation"] {
        return Err(error("Dataset changed; review again"));
    }
    db.execute(
        "INSERT OR REPLACE INTO dataset_state VALUES('external-writes-paused','0')",
        [],
    )
    .map_err(error)?;
    Ok(Json(json!({"resumed":true})))
}

async fn feedback_plan(State(c): State<Arc<Config>>) -> Result<Json<Value>> {
    Ok(Json(
        pocket_server::feedback_plan::read(&c.db).map_err(error)?,
    ))
}
async fn save_feedback_plan(
    State(c): State<Arc<Config>>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    tokio::task::spawn_blocking(move || {
        pocket_server::feedback_plan::save(&c.db, &v)
            .map(Json)
            .map_err(|e| {
                if e.starts_with("Planning gewijzigd") {
                    (StatusCode::CONFLICT, e)
                } else {
                    error(e)
                }
            })
    })
    .await
    .map_err(error)?
}
#[derive(serde::Deserialize)]
pub(crate) struct SprintListQuery {
    pub archived: Option<String>,
}
async fn feedback_sprints(
    State(c): State<Arc<Config>>,
    Query(q): Query<SprintListQuery>,
) -> Result<Json<Value>> {
    if q.archived.as_deref().is_some_and(|v| v != "all") {
        return Err(error("Invalid archive filter"));
    }
    Ok(Json(
        pocket_server::feedback_plan::all_sprints(&c.db, q.archived.is_some()).map_err(error)?,
    ))
}

async fn feedback_sprint(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    Ok(Json(
        pocket_server::feedback_plan::sprint(&c.db, &id).map_err(error)?,
    ))
}

fn sprint_field<'a>(body:&'a Value,name:&str)->Result<&'a str>{body[name].as_str().ok_or_else(||error(format!("Missing {name}")))}
async fn sprint_db<F>(c:Arc<Config>,action:F)->Result<Json<Value>>
where F:FnOnce(&mut rusqlite::Connection)->std::result::Result<Value,String>+Send+'static {
    tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;action(&mut db)}).await.map_err(error)?.map(Json).map_err(crate::feedback_http::run_error)
}
async fn start_sprint_run(State(c):State<Arc<Config>>,Path(sprint):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let id=sprint_field(&body,"id")?.to_owned();let op=sprint_field(&body,"opId")?.to_owned();let revision=body["planningRevision"].as_i64().ok_or_else(||error("Missing planningRevision"))?;
    sprint_db(c,move|db|pocket_server::sprint_run::start(db,&id,&sprint,&op,revision)).await
}
async fn get_sprint_worker_settings(State(c):State<Arc<Config>>)->Result<Json<Value>>{
    let value=tokio::task::spawn_blocking(move||{let db=db(&c)?;pocket_server::sprint_items::agent_limit(&db).map_err(error)}).await.map_err(error)??;Ok(Json(json!({"agentLimit":value})))
}
async fn save_sprint_worker_settings(State(c):State<Arc<Config>>,Json(body):Json<Value>)->Result<Json<Value>>{
    let value=body["agentLimit"].as_i64().ok_or_else(||error("Kies een aantal agents"))?;
    tokio::task::spawn_blocking(move||{let db=db(&c)?;pocket_server::sprint_items::set_agent_limit(&db,value).map_err(error)}).await.map_err(error)??;Ok(Json(json!({"agentLimit":value})))
}
async fn start_item_sprint(State(c):State<Arc<Config>>,Path(sprint):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let id=sprint_field(&body,"id")?.to_owned();let op=sprint_field(&body,"opId")?.to_owned();let revision=body["planningRevision"].as_i64().ok_or_else(||error("Missing planningRevision"))?;
    sprint_db(c,move|db|{if pocket_server::archive::paused(db){return Err("External writes paused".into())}pocket_server::sprint_items::start(db,&id,&sprint,&op,revision)}).await
}
async fn list_sprint_runs(State(c):State<Arc<Config>>,Query(q):Query<std::collections::HashMap<String,String>>)->Result<Json<Value>>{
    let cursor=q.get("after").map(|v|v.parse::<i64>().map_err(error)).transpose()?.unwrap_or(0);
    sprint_db(c,move|db|pocket_server::sprint_run::list(db,cursor)).await
}
async fn get_sprint_run(State(c):State<Arc<Config>>,Path(id):Path<String>)->Result<Json<Value>>{
    sprint_db(c,move|db|{
        let mut run=pocket_server::sprint_run::get(db,&id)?;
        let active:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sprint_worker_lease WHERE slot=1 AND run_id=? AND expires_at>?)",rusqlite::params![id,chrono::Utc::now().timestamp_millis()],|row|row.get(0)).map_err(|e|e.to_string())?;
        run["workerActive"]=json!(active);Ok(run)
    }).await
}
async fn list_item_runs(State(c):State<Arc<Config>>,Path(id):Path<String>)->Result<Json<Value>>{
    sprint_db(c,move|db|pocket_server::sprint_items::list(db,&id)).await
}
async fn list_item_releases(State(c):State<Arc<Config>>,Path(id):Path<String>)->Result<Json<Value>>{
    sprint_db(c,move|db|pocket_server::sprint_releases::list(db,&id)).await
}
async fn request_item_release(State(c):State<Arc<Config>>,Path(run):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let id=sprint_field(&body,"id")?.to_owned();let op=sprint_field(&body,"opId")?.to_owned();
    sprint_db(c,move|db|{if pocket_server::archive::paused(db){return Err("External writes paused".into())}pocket_server::sprint_releases::request(db,&run,&id,&op,false)}).await
}
async fn approve_item_run(State(c):State<Arc<Config>>,Path(id):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let revision=body["revision"].as_i64().ok_or_else(||error("Missing revision"))?;let hash=sprint_field(&body,"planHash")?.to_owned();let op=sprint_field(&body,"opId")?.to_owned();
    sprint_db(c,move|db|{pocket_server::sprint_items::approve(db,&id,revision,&hash,&op)?;Ok(json!({"ok":true}))}).await
}
async fn retry_item_run(State(c):State<Arc<Config>>,Path(id):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let revision=body["revision"].as_i64().ok_or_else(||error("Missing revision"))?;let op=sprint_field(&body,"opId")?.to_owned();let accept=match body.get("feedbackRevision"){None=>None,Some(v)=>Some(v.as_i64().ok_or_else(||error("Invalid feedbackRevision"))?)};
    sprint_db(c,move|db|{if pocket_server::archive::paused(db){return Err("External writes paused".into())}pocket_server::sprint_items::retry(db,&id,revision,&op,accept)?;Ok(json!({"ok":true}))}).await
}
async fn change_item_plan(State(c):State<Arc<Config>>,Path(id):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let revision=body["revision"].as_i64().ok_or_else(||error("Missing revision"))?;let message=sprint_field(&body,"id")?.to_owned();let text=sprint_field(&body,"text")?.to_owned();
    sprint_db(c,move|db|{pocket_server::sprint_items::request_plan_change(db,&id,revision,&message,&text)?;Ok(json!({"ok":true}))}).await
}
async fn answer_item_question(State(c):State<Arc<Config>>,Path(id):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let message=sprint_field(&body,"id")?.to_owned();let question=sprint_field(&body,"questionCommentId")?.to_owned();let key=sprint_field(&body,"questionId")?.to_owned();let value=sprint_field(&body,"value")?.to_owned();
    sprint_db(c,move|db|{pocket_server::sprint_items::answer(db,&id,&message,&question,&key,&value)?;Ok(json!({"ok":true}))}).await
}
async fn item_run_comments(State(c):State<Arc<Config>>,Path(id):Path<String>,Query(q):Query<std::collections::HashMap<String,String>>)->Result<Json<Value>>{
    let after=q.get("after").map(|v|v.parse::<i64>().map_err(error)).transpose()?.unwrap_or(0);
    sprint_db(c,move|db|pocket_server::sprint_items::messages(db,&id,after)).await
}
async fn approve_sprint_run(State(c):State<Arc<Config>>,Path(id):Path<String>,Json(body):Json<Value>)->Result<Json<Value>>{
    let op=sprint_field(&body,"opId")?.to_owned();let hash=sprint_field(&body,"planHash")?.to_owned();let revision=body["revision"].as_i64().ok_or_else(||error("Missing revision"))?;
    sprint_db(c,move|db|pocket_server::sprint_run::approve(db,&id,&op,revision,&hash)).await
}
async fn sprint_run_comments(State(c):State<Arc<Config>>,Path((run,feedback)):Path<(String,String)>,Query(q):Query<std::collections::HashMap<String,String>>)->Result<Json<Value>>{
    let cursor=q.get("after").map(|v|v.parse::<i64>().map_err(error)).transpose()?.unwrap_or(0);
    sprint_db(c,move|db|pocket_server::sprint_run::comments(db,&run,&feedback,cursor)).await
}
async fn add_sprint_run_comment(State(c):State<Arc<Config>>,Path((run,feedback)):Path<(String,String)>,Json(body):Json<Value>)->Result<Json<Value>>{
    let id=sprint_field(&body,"id")?.to_owned();let content=body.get("body").cloned().ok_or_else(||error("Missing body"))?;
    sprint_db(c,move|db|pocket_server::sprint_run::comment(db,&run,&feedback,&id,"user",&content)).await
}
async fn answer_sprint_run_question(State(c):State<Arc<Config>>,Path((run,feedback)):Path<(String,String)>,Json(body):Json<Value>)->Result<Json<Value>>{
    let id=sprint_field(&body,"id")?.to_owned();let question=sprint_field(&body,"questionCommentId")?.to_owned();let key=sprint_field(&body,"questionId")?.to_owned();let value=sprint_field(&body,"value")?.to_owned();
    sprint_db(c,move|db|pocket_server::sprint_run::answer(db,&run,&feedback,&id,&question,&key,&value)).await
}

pub(crate) fn feedback_lifecycle_error(e: String) -> (StatusCode, String) {
    let status = if e.starts_with("Planning gewijzigd") || e.contains("open feedbackitems") {
        StatusCode::CONFLICT
    } else if e == "Sprint not found" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, e)
}
async fn archive_feedback_sprint(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    feedback_lifecycle(c, id, true, v).await
}
async fn restore_feedback_sprint(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    feedback_lifecycle(c, id, false, v).await
}
async fn feedback_lifecycle(
    c: Arc<Config>,
    id: String,
    archive: bool,
    v: Value,
) -> Result<Json<Value>> {
    tokio::task::spawn_blocking(move || {
        pocket_server::feedback_plan::lifecycle(&c.db, &id, archive, &v)
            .map(Json)
            .map_err(feedback_lifecycle_error)
    })
    .await
    .map_err(error)?
}
