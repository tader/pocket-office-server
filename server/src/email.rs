//! A provider-independent Email client facade. Only Switchboard is contacted.
use crate::{authorized, contracts, Config};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{atomic::Ordering, Arc};
type Result<T> = std::result::Result<T, (StatusCode, String)>;
fn error(e: impl ToString) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, e.to_string())
}
fn auth(c: &Config, h: &HeaderMap) -> Result<()> {
    if authorized(h, c) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()))
    }
}
fn identity(s: &str) -> Result<()> {
    if s.is_empty() || s.len() > 2048 {
        Err(error("Invalid account/message identity"))
    } else {
        Ok(())
    }
}
struct Binding {
    base: String,
    token: String,
    generation: u64,
    id: String,
}
impl Binding {
    fn capture(c: &Config) -> Self {
        let _guard = c
            .live
            .configuration
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let (base, token) = crate::admin::switchboard(c);
        let id = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&json!([base, token])).unwrap())
        );
        Self {
            base,
            token,
            id,
            generation: c.live.generation.load(Ordering::SeqCst),
        }
    }
    fn current(&self, c: &Config) -> Result<()> {
        if self.generation == c.live.generation.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err((StatusCode::CONFLICT, "configuration_changed".into()))
        }
    }
    fn validate(&self, id: Option<&str>) -> Result<()> {
        if id == Some(self.id.as_str()) {
            Ok(())
        } else {
            Err((StatusCode::CONFLICT, "email_binding_changed".into()))
        }
    }
    async fn discover(&self, c: &Config) -> Result<Value> {
        self.current(c)?;
        let value = contracts::request_at(
            &self.base,
            &self.token,
            reqwest::Method::GET,
            "/api/contracts/v1/connections?category=email",
            None,
        )
        .await
        .map_err(contracts::Failure::public)?;
        self.current(c)?;
        Ok(value)
    }
    async fn call(
        &self,
        c: &Config,
        id: &str,
        operation: &str,
        args: Value,
        key: Option<&str>,
    ) -> Result<Value> {
        self.current(c)?;
        let body = upstream_call(operation, args, key);
        let encoded = percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
        let value = contracts::request_at(
            &self.base,
            &self.token,
            reqwest::Method::POST,
            &format!("/api/connections/{encoded}/contracts/v1/call"),
            Some(&body),
        )
        .await;
        if self.current(c).is_ok() {
            match &value {
                Err(e) => crate::upstream::source_failure(c, id, e),
                Ok(_) if operation.ends_with(".list") || operation.ends_with(".get") => {
                    crate::upstream::source_success(c, id)
                }
                _ => {}
            }
        }
        value.map_err(contracts::Failure::public)
    }
}
/// Write operations the client may submit; anything else is refused before Switchboard.
fn writable(operation: &str) -> bool {
    matches!(
        operation,
        "email.messages.send"
            | "email.messages.reply"
            | "email.messages.forward"
            | "email.messages.update"
            | "email.messages.move"
            | "email.messages.trash"
            | "email.drafts.create"
            | "email.drafts.update"
            | "email.drafts.delete"
            | "email.drafts.send"
    )
}
/// The contract call body: arguments pass through unchanged (e.g. `changes.isFlagged`).
fn upstream_call(operation: &str, args: Value, key: Option<&str>) -> Value {
    let mut body = json!({"operation":operation,"arguments":args});
    if let Some(key) = key {
        body["idempotencyKey"] = json!(key)
    }
    body
}
async fn account(c: &Config, binding: &Binding, id: &str, operation: &str) -> Result<()> {
    identity(id)?;
    let data = binding.discover(c).await?;
    let allowed = data["connections"].as_array().is_some_and(|rows| {
        rows.iter().any(|r| {
            r["id"] == id
                && r["operations"]
                    .as_array()
                    .is_some_and(|ops| ops.iter().any(|o| o == operation))
        })
    });
    if allowed {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            "Email operation not available for this account".into(),
        ))
    }
}
/// Disabled (or never enabled) accounts are not read, written or polled.
fn enabled(c: &Config, id: &str) -> Result<()> {
    let db = pocket_server::open(&c.db).map_err(error)?;
    if pocket_server::email_settings::enabled(&db, id).map_err(error)? {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "email_account_disabled".into()))
    }
}
fn settings(c: &Config) -> Result<(Vec<pocket_server::email_settings::Setting>, i64)> {
    let db = pocket_server::open(&c.db).map_err(error)?;
    Ok((
        pocket_server::email_settings::all(&db).map_err(error)?,
        pocket_server::email_settings::revision(&db).map_err(error)?,
    ))
}
/// Only enabled accounts, each with `displayName` beside the original Switchboard `name`.
pub async fn accounts(State(c): State<Arc<Config>>, h: HeaderMap) -> Result<Json<Value>> {
    auth(&c, &h)?;
    let binding = Binding::capture(&c);
    let data = binding.discover(&c).await?;
    let mut data = pocket_server::email_settings::device_view(&settings(&c)?.0, &data);
    data["binding"] = json!(binding.id);
    Ok(Json(data))
}
/// Web UI: every Switchboard Email connection with its sync switch and display name.
pub async fn admin_accounts(State(c): State<Arc<Config>>) -> Result<Json<Value>> {
    let binding = Binding::capture(&c);
    let (discovered, metadata) = tokio::join!(
        binding.discover(&c),
        contracts::request_at(&binding.base, &binding.token, reqwest::Method::GET, "/api/connections", None)
    );
    binding.current(&c)?;
    let (rows, revision) = settings(&c)?;
    let empty = json!({"connections":[]});
    let mut view = pocket_server::email_settings::admin_view(
        &rows,
        discovered.as_ref().unwrap_or(&empty),
        revision,
    );
    // General discovery retains names for configured connections whose Email
    // contract is temporarily unavailable. Metadata never authorizes Email calls.
    if let Ok(metadata) = metadata {
        let rows = metadata.as_array().or_else(|| metadata["connections"].as_array()).or_else(|| metadata["items"].as_array());
        for row in view["accounts"].as_array_mut().into_iter().flatten() {
            if let Some(meta) = rows.into_iter().flatten().find(|m| m["id"] == row["id"]) {
                row["name"] = meta["name"].clone();
                row["connectionExists"] = json!(true);
            }
        }
    }
    view["switchboardUrl"] = json!(binding.base);
    if let Err((_, e)) = discovered {
        view["discoveryError"] = json!(e);
    }
    Ok(Json(view))
}
pub async fn save_admin_accounts(
    State(c): State<Arc<Config>>,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let result = {
        let _configuration = c
            .live
            .configuration
            .write()
            .unwrap_or_else(|e| e.into_inner());
        pocket_server::email_settings::save(&c.db, &v).map_err(|e| {
            if e.starts_with(pocket_server::email_settings::STALE) {
                (StatusCode::CONFLICT, e)
            } else {
                error(e)
            }
        })?
    };
    // A rename only refreshes the device list; enabling/disabling also rebinds polling.
    if result["enabledChanged"] == true {
        crate::upstream::changed(&c);
    }
    let _ = pocket_server::live_store::Store::open(&c.db)
        .and_then(|s| s.invalidate("email", None, false));
    Ok(Json(result))
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    binding: Option<String>,
    cursor: Option<String>,
    collection_id: Option<String>,
}
impl Page {
    fn args(&self, limit: u32) -> Result<Value> {
        let mut args = json!({"limit":limit});
        for (key, value) in [
            ("cursor", &self.cursor),
            ("collectionId", &self.collection_id),
        ] {
            if let Some(s) = value {
                if s.is_empty() || s.len() > 65536 {
                    return Err(error("Invalid continuation"));
                }
                args[key] = json!(s)
            }
        }
        Ok(args)
    }
}
async fn read(
    c: &Config,
    id: &str,
    operation: &str,
    args: Value,
    expected: Option<&str>,
) -> Result<Json<Value>> {
    let binding = Binding::capture(c);
    binding.validate(expected)?;
    identity(id)?;
    enabled(c, id)?;
    account(c, &binding, id, operation).await?;
    crate::upstream::check_read(c, id)?;
    let data = binding.call(c, id, operation, args.clone(), None).await?;
    binding.current(c)?;
    if operation == "email.messages.get" && data["id"] != args["id"] {
        return Err((StatusCode::BAD_GATEWAY, "Invalid message identity".into()));
    }
    if operation.ends_with(".list")
        && (!data["items"].is_array() || !data["coverage"]["complete"].is_boolean())
    {
        return Err((StatusCode::BAD_GATEWAY, "Invalid Email page".into()));
    }
    let db = pocket_server::open(&c.db).map_err(error)?;
    let added = db
        .execute("INSERT OR IGNORE INTO email_accounts VALUES(?)", [id])
        .map_err(error)?;
    if added > 0 {
        c.live.wake.notify_one();
    }
    Ok(Json(data))
}
pub async fn mailboxes(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    auth(&c, &h)?;
    if page.collection_id.is_some() {
        return Err(error("Invalid mailbox filter"));
    }
    read(
        &c,
        &id,
        "email.mailboxes.list",
        page.args(10)?,
        page.binding.as_deref(),
    )
    .await
}
pub async fn messages(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    auth(&c, &h)?;
    // Existing provider cursors are bound to their page size. A cursor issued
    // before the increase remains usable with the old limit until refreshed.
    let result = read(&c, &id, "email.messages.list", page.args(25)?, page.binding.as_deref()).await;
    if page.cursor.is_some() && matches!(&result, Err((StatusCode::CONFLICT, code)) if code == "invalid_cursor") {
        return read(&c, &id, "email.messages.list", page.args(10)?, page.binding.as_deref()).await;
    }
    result
}
pub async fn message(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path((id, message)): Path<(String, String)>,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    auth(&c, &h)?;
    identity(&message)?;
    read(
        &c,
        &id,
        "email.messages.get",
        json!({"id":message}),
        page.binding.as_deref(),
    )
    .await
}
/// Internal read helper for context-agent previews; same account/binding/permission checks.
pub(crate) async fn context_message(c:&Config,id:&str,message:&str,binding:&str)->Result<Value>{
    identity(message)?;
    read(c,id,"email.messages.get",json!({"id":message}),Some(binding)).await.map(|v|v.0)
}
pub async fn action(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>> {
    auth(&c, &h)?;
    identity(&id)?;
    let op = body["opId"]
        .as_str()
        .ok_or_else(|| error("Missing operation identity"))?;
    let operation = body["operation"]
        .as_str()
        .ok_or_else(|| error("Missing operation"))?;
    if !writable(operation) {
        return Err(error("Unsupported Email write operation"));
    }
    let args = body["arguments"].clone();
    if !args.is_object() || args.to_string().len() > 1024 * 1024 {
        return Err(error("Invalid Email arguments"));
    }
    let binding = Binding::capture(&c);
    binding.validate(body["binding"].as_str())?;
    let input = json!({"binding":binding.id,"account":id,"operation":operation,"arguments":args});
    // Look up old receipts even if current access has expired; never perform a second write.
    // Permission is checked before creating any new reservation.
    let db = pocket_server::open(&c.db).map_err(error)?;
    let existing: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM email_actions WHERE id=?)",
            [op],
            |r| r.get(0),
        )
        .map_err(error)?;
    drop(db);
    // A recorded operation only returns its stored receipt; anything new needs an enabled account.
    if !existing {
        enabled(&c, &id)?;
        account(&c, &binding, &id, operation).await?;
        crate::upstream::check_read(&c, &id)?;
    }
    if let Some(receipt) = pocket_server::email_store::reserve(&c.db, op, &input).map_err(error)? {
        return Ok(Json(receipt));
    }
    let mut receipt = match binding.call(&c, &id, operation, args, Some(op)).await {
        Ok(v)
            if matches!(
                v["status"].as_str(),
                Some("accepted" | "rejected" | "uncertain")
            ) =>
        {
            v
        }
        Err((status, code)) if status.is_client_error() => json!({"status":"rejected","code":code}),
        _ => json!({"status":"uncertain"}),
    };
    receipt["opId"] = json!(op);
    pocket_server::email_store::complete(&c.db, op, &receipt).map_err(error)?;
    let _ = pocket_server::live_store::Store::open(&c.db)
        .and_then(|s| s.invalidate("email", Some(&id), false));
    Ok(Json(receipt))
}

pub async fn receipt(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path((id, op)): Path<(String, String)>,
) -> Result<Json<Value>> {
    auth(&c, &h)?;
    uuid::Uuid::parse_str(&op).map_err(error)?;
    let db = pocket_server::open(&c.db).map_err(error)?;
    let row: Option<(String, Option<String>)> = {
        use rusqlite::OptionalExtension;
        db.query_row(
            "SELECT input,receipt FROM email_actions WHERE id=?",
            [&op],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(error)?
    };
    let Some((input, receipt)) = row else {
        return Ok(Json(
            json!({"opId":op,"status":"uncertain","code":"not_recorded"}),
        ));
    };
    let input: Value = serde_json::from_str(&input).map_err(error)?;
    if input["account"] != id {
        return Err((StatusCode::NOT_FOUND, "Action not found".into()));
    }
    Ok(Json(match receipt {
        Some(value) => serde_json::from_str(&value).map_err(error)?,
        None => json!({"opId":op,"status":"uncertain"}),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn update_passes_is_flagged_through_unchanged() {
        assert!(writable("email.messages.update"));
        let args = json!({"id":"m1","changes":{"isFlagged":true}});
        let body = upstream_call("email.messages.update", args.clone(), Some("op-1"));
        assert_eq!(body["operation"], "email.messages.update");
        assert_eq!(body["arguments"], args);
        assert_eq!(body["arguments"]["changes"]["isFlagged"], json!(true));
        assert_eq!(body["idempotencyKey"], "op-1");
        let cleared = upstream_call(
            "email.messages.update",
            json!({"id":"m1","changes":{"isFlagged":false,"isRead":true}}),
            None,
        );
        assert_eq!(cleared["arguments"]["changes"]["isFlagged"], json!(false));
        assert_eq!(cleared["arguments"]["changes"]["isRead"], json!(true));
        assert!(cleared.get("idempotencyKey").is_none());
    }
    #[test]
    fn client_write_operations_are_allowlisted() {
        for op in [
            "email.messages.forward",
            "email.messages.move",
            "email.messages.trash",
            "email.messages.update",
        ] {
            assert!(writable(op), "{op}");
        }
        assert!(!writable("email.messages.delete"));
        assert!(!writable("email.messages.list"));
    }

    // A mock Switchboard that records every contract call so the tests can assert the
    // exact upstream payloads. Argument names follow Switchboard v0.9.0
    // `server/contracts/email-v1.json` (all write inputs are additionalProperties:false).
    #[derive(Clone, Default)]
    struct Upstream {
        calls: Arc<std::sync::Mutex<Vec<(String, String, Value)>>>,
        reply: Arc<std::sync::Mutex<Option<(u16, Value)>>>,
        message: Arc<std::sync::Mutex<Option<Value>>>,
        discovery: Arc<std::sync::Mutex<Option<Value>>>,
        metadata: Arc<std::sync::Mutex<Option<Value>>>,
    }
    const OPS: [&str; 9] = [
        "email.messages.list",
        "email.mailboxes.list",
        "email.messages.get",
        "email.messages.reply",
        "email.messages.forward",
        "email.messages.move",
        "email.messages.trash",
        "email.messages.update",
        "email.messages.send",
    ];
    async fn upstream() -> (Upstream, String) {
        use axum::routing::{get, post};
        let state = Upstream::default();
        let calls = state.clone();
        let discovered = state.clone();
        let metadata = state.clone();
        let app = axum::Router::new()
            .route(
                "/api/contracts/v1/connections",
                get(move || {let state=discovered.clone();async move {
                    Json(state.discovery.lock().unwrap().clone().unwrap_or_else(||json!({"connections":[{"id":"acct/1","name":"Mail","version":1,"operations":OPS}]})))
                }}),
            )
            .route(
                "/api/connections",
                get(move || {let state=metadata.clone();async move {
                    Json(state.metadata.lock().unwrap().clone().unwrap_or_else(||json!({"connections":[{"id":"acct/1","name":"Mail"}]})))
                }}),
            )
            .route(
                "/api/connections/{id}/contracts/v1/call",
                post(
                    move |uri: axum::http::Uri, h: HeaderMap, Json(body): Json<Value>| {
                        let calls = calls.clone();
                        async move {
                            let auth = h
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_string();
                            let read_message=body["operation"]=="email.messages.get";
                            let listing=body["operation"]=="email.messages.list"||body["operation"]=="email.mailboxes.list";
                            let legacy=body["arguments"]["cursor"]=="legacy-cursor"&&body["arguments"]["limit"]==25;
                            calls.calls.lock().unwrap().push((uri.path().to_string(), auth, body));
                            if legacy{return (StatusCode::CONFLICT,Json(json!({"error":{"code":"invalid_cursor"}})))}
                            if listing{return (StatusCode::OK,Json(json!({"items":[],"coverage":{"complete":true}})))}
                            let message=if read_message {calls.message.lock().unwrap().clone()}else{None};
                            let (status, value) = message.map(|v|(200,v)).or_else(||calls.reply.lock().unwrap().clone()).unwrap_or((200, json!({"status":"accepted","resourceId":"m-new"})));
                            (StatusCode::from_u16(status).unwrap(), Json(value))
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (state, base)
    }
    fn config(base: &str) -> Arc<Config> {
        let c = bare(base);
        set(&c, json!([{"id":"acct/1","enabled":true}]));
        c
    }
    /// Saves account settings the way the web UI does (current revision, fresh opId).
    fn set(c: &Config, accounts: Value) -> Value {
        let db = pocket_server::open(&c.db).unwrap();
        let revision = pocket_server::email_settings::revision(&db).unwrap();
        pocket_server::email_settings::save(
            &c.db,
            &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":revision,"accounts":accounts}),
        )
        .unwrap()
    }
    fn bare(base: &str) -> Arc<Config> {
        Arc::new(Config {
            admin_proxy_key: String::new(),
            admin_users: vec![],
            public_url: String::new(),
            calendar_lock: tokio::sync::Mutex::new(()),
            live: crate::live::Runtime::new(),
            db: std::env::temp_dir()
                .join(format!("email-contract-{}.sqlite", uuid::Uuid::new_v4()))
                .to_string_lossy()
                .into(),
            key: "fixture-device".into(),
            sprint_worker_key: String::new(),
            switchboard: base.into(),
            switchboard_token: "sb-token".into(),
        })
    }
    fn device() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", "Bearer fixture-device".parse().unwrap());
        h
    }
    async fn submit(c: &Arc<Config>, op: &str, operation: &str, args: Value) -> Result<Value> {
        let binding = Binding::capture(c).id;
        let body = json!({"opId":op,"binding":binding,"operation":operation,"arguments":args});
        action(State(c.clone()), device(), Path("acct/1".into()), Json(body))
            .await
            .map(|Json(v)| v)
    }

    #[tokio::test]
    async fn message_pages_are_larger_and_old_cursors_still_work() {
        let (mock, base) = upstream().await;
        let c = config(&base);let binding=Binding::capture(&c).id;
        let page=||Page{binding:Some(binding.clone()),collection_id:Some("inbox".into()),..Default::default()};
        let _ = messages(State(c.clone()),device(),Path("acct/1".into()),Query(page())).await.unwrap();
        let mut older=page();older.cursor=Some("legacy-cursor".into());
        let _ = messages(State(c.clone()),device(),Path("acct/1".into()),Query(older)).await.unwrap();
        let mut folders=page();folders.collection_id=None;
        let _ = mailboxes(State(c.clone()),device(),Path("acct/1".into()),Query(folders)).await.unwrap();
        let calls=mock.calls.lock().unwrap();let args:Vec<_>=calls.iter().map(|(_,_,body)|(&body["operation"],&body["arguments"])).collect();
        assert_eq!(args[0].1["limit"],25);assert_eq!(args[0].1["collectionId"],"inbox");
        assert_eq!(args[1].1["limit"],25);assert_eq!(args[2].1["limit"],10);assert_eq!(args[2].1["cursor"],"legacy-cursor");
        assert_eq!(args[3].0,"email.mailboxes.list");assert_eq!(args[3].1["limit"],10);
    }

    #[tokio::test]
    async fn write_operations_reach_switchboard_with_contract_argument_names() {
        let (mock, base) = upstream().await;
        let c = config(&base);
        // The exact client bodies (EmailApp.kt) and the contract inputs they must become.
        let cases = [
            ("email.messages.reply", json!({"text":"Thanks","id":"m1"})),
            ("email.messages.reply", json!({"text":"All","id":"m1","replyAll":true})),
            (
                "email.messages.forward",
                json!({"text":"FYI","to":[{"address":"b@example.org"}],"id":"m1"}),
            ),
            (
                "email.messages.move",
                json!({"id":"m1","destinationId":"archive-folder","sourceCollectionId":"inbox/1"}),
            ),
            ("email.messages.move", json!({"id":"m2","destinationId":"Label_7"})),
            ("email.messages.trash", json!({"id":"m1"})),
            ("email.messages.update", json!({"id":"m1","changes":{"isFlagged":true}})),
            ("email.messages.update", json!({"id":"m1","changes":{"isRead":false}})),
        ];
        let mut ops = vec![];
        for (operation, args) in &cases {
            let op = uuid::Uuid::new_v4().to_string();
            let receipt = submit(&c, &op, operation, args.clone()).await.unwrap();
            assert_eq!(receipt, json!({"status":"accepted","resourceId":"m-new","opId":op}));
            ops.push(op);
        }
        let calls = mock.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), cases.len());
        for ((path, auth, body), ((operation, args), op)) in calls.iter().zip(cases.iter().zip(&ops)) {
            assert_eq!(path, "/api/connections/acct%2F1/contracts/v1/call");
            assert_eq!(auth, "Bearer sb-token");
            // Exactly operation + arguments + idempotencyKey: no binding, opId or draft fields leak.
            assert_eq!(
                body,
                &json!({"operation":operation,"arguments":args,"idempotencyKey":op}),
                "{operation}"
            );
        }
    }

    #[tokio::test]
    async fn replay_does_not_call_switchboard_twice_and_schema_refusal_is_rejected() {
        let (mock, base) = upstream().await;
        let c = config(&base);
        let op = uuid::Uuid::new_v4().to_string();
        let args = json!({"id":"m1","changes":{"isFlagged":false}});
        let first = submit(&c, &op, "email.messages.update", args.clone()).await.unwrap();
        let again = submit(&c, &op, "email.messages.update", args).await.unwrap();
        assert_eq!(first, again);
        assert_eq!(mock.calls.lock().unwrap().len(), 1);
        // Switchboard answers 400 before persisting an intent when the input schema fails
        // (e.g. an empty sourceCollectionId): that is a definite non-write, so "rejected".
        *mock.reply.lock().unwrap() = Some((
            400,
            json!({"error":{"code":"Contract schema validation failed"}}),
        ));
        let bad = uuid::Uuid::new_v4().to_string();
        let receipt = submit(
            &c,
            &bad,
            "email.messages.move",
            json!({"id":"m1","destinationId":"a","sourceCollectionId":""}),
        )
        .await
        .unwrap();
        assert_eq!(receipt, json!({"status":"rejected","code":"invalid_request","opId":bad}));
        // A dispatched write whose provider call failed comes back as 202 uncertain.
        *mock.reply.lock().unwrap() = Some((202, json!({"status":"uncertain"})));
        let unsure = uuid::Uuid::new_v4().to_string();
        let receipt = submit(&c, &unsure, "email.messages.trash", json!({"id":"m1"}))
            .await
            .unwrap();
        assert_eq!(receipt["status"], "uncertain");
        // Operations outside the allowlist never reach Switchboard.
        let before = mock.calls.lock().unwrap().len();
        let refused = submit(
            &c,
            &uuid::Uuid::new_v4().to_string(),
            "email.messages.delete",
            json!({"id":"m1"}),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.0, StatusCode::BAD_REQUEST);
        assert_eq!(mock.calls.lock().unwrap().len(), before);
    }

    #[tokio::test]
    async fn new_connections_are_off_until_enabled_in_the_web_ui() {
        let (mock, base) = upstream().await;
        let c = bare(&base);
        let Json(list) = accounts(State(c.clone()), device()).await.unwrap();
        assert_eq!(list["connections"], json!([]));
        let binding = list["binding"].as_str().unwrap().to_owned();
        let page = Page { binding: Some(binding.clone()), ..Default::default() };
        let refused = messages(State(c.clone()), device(), Path("acct/1".into()), Query(page))
            .await
            .unwrap_err();
        assert_eq!(refused, (StatusCode::FORBIDDEN, "email_account_disabled".into()));
        let write = submit(&c, &uuid::Uuid::new_v4().to_string(), "email.messages.trash", json!({"id":"m1"}))
            .await
            .unwrap_err();
        assert_eq!(write.1, "email_account_disabled");
        assert!(mock.calls.lock().unwrap().is_empty());
        // Not polled either: the upstream watch set only takes enabled accounts.
        let db = pocket_server::open(&c.db).unwrap();
        db.execute("INSERT INTO email_accounts VALUES('acct/1')", []).unwrap();
        let polled: Vec<String> = db
            .prepare("SELECT id FROM email_accounts WHERE id IN (SELECT id FROM email_account_settings WHERE enabled=1)")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert!(polled.is_empty());
        // The admin view still lists the connection so it can be switched on.
        let Json(admin) = admin_accounts(State(c.clone())).await.unwrap();
        assert_eq!(admin["accounts"][0]["id"], "acct/1");
        assert_eq!(admin["accounts"][0]["name"], "Mail");
        assert_eq!(admin["accounts"][0]["enabled"], false);
    }

    #[tokio::test]
    async fn unavailable_email_keeps_current_connection_name_and_can_be_removed() {
        let (mock, base) = upstream().await;
        let c = bare(&base);
        pocket_server::open(&c.db).unwrap();
        pocket_server::email_settings::save(&c.db, &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":0,"accounts":[{"id":"acct/1","enabled":true,"displayName":""}]})).unwrap();
        *mock.discovery.lock().unwrap() = Some(json!({"connections":[]}));
        *mock.metadata.lock().unwrap() = Some(json!([{"id":"acct/1","name":"Renamed mailbox"}]));
        let Json(view) = admin_accounts(State(c.clone())).await.unwrap();
        assert_eq!(view["accounts"][0]["name"], "Renamed mailbox");
        assert_eq!(view["accounts"][0]["available"], false);
        assert_eq!(view["accounts"][0]["connectionExists"], true);
        assert!(accounts(State(c.clone()), device()).await.unwrap().0["connections"].as_array().unwrap().is_empty());
        let Json(saved) = save_admin_accounts(State(c.clone()),Json(json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"remove":["acct/1"]}))).await.unwrap();
        assert_eq!(saved["accounts"], json!([]));
        assert_eq!(saved["enabledChanged"], true);
        assert_eq!(admin_accounts(State(c.clone())).await.unwrap().0["accounts"],json!([]));
        assert!(mock.calls.lock().unwrap().is_empty());
        let _=std::fs::remove_file(&c.db);
    }

    #[tokio::test]
    async fn rename_keeps_binding_receipts_and_reads_and_disable_stops_them() {
        let (mock, base) = upstream().await;
        let c = config(&base);
        let Json(before) = accounts(State(c.clone()), device()).await.unwrap();
        assert_eq!(before["connections"][0]["displayName"], "Mail");
        let op = uuid::Uuid::new_v4().to_string();
        let receipt = submit(&c, &op, "email.messages.trash", json!({"id":"m1"})).await.unwrap();
        let generation = c.live.generation.load(Ordering::SeqCst);
        let Json(saved) = save_admin_accounts(
            State(c.clone()),
            Json(json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"accounts":[{"id":"acct/1","enabled":true,"displayName":"Werk"}]})),
        )
        .await
        .unwrap();
        assert_eq!(saved["enabledChanged"], false);
        // A rename does not bump the configuration generation: in-flight work is not cancelled.
        assert_eq!(c.live.generation.load(Ordering::SeqCst), generation);
        let Json(after) = accounts(State(c.clone()), device()).await.unwrap();
        assert_eq!(after["binding"], before["binding"]);
        assert_eq!(after["connections"][0]["id"], "acct/1");
        assert_eq!(after["connections"][0]["displayName"], "Werk");
        assert_eq!(after["connections"][0]["name"], "Mail");
        // Same op replays the stored receipt without a second upstream call.
        let calls = mock.calls.lock().unwrap().len();
        assert_eq!(submit(&c, &op, "email.messages.trash", json!({"id":"m1"})).await.unwrap(), receipt);
        assert_eq!(mock.calls.lock().unwrap().len(), calls);
        let Json(stored) = super::receipt(State(c.clone()), device(), Path(("acct/1".into(), op.clone())))
            .await
            .unwrap();
        assert_eq!(stored, receipt);
        // A stale revision from another window is a 409 and changes nothing.
        let stale = save_admin_accounts(
            State(c.clone()),
            Json(json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"accounts":[{"id":"acct/1","enabled":false}]})),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.0, StatusCode::CONFLICT);
        // Disabling hides the account, refuses new writes, and rebinds polling.
        let Json(off) = save_admin_accounts(
            State(c.clone()),
            Json(json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":2,"accounts":[{"id":"acct/1","enabled":false,"displayName":"Werk"}]})),
        )
        .await
        .unwrap();
        assert_eq!(off["enabledChanged"], true);
        assert!(c.live.generation.load(Ordering::SeqCst) > generation);
        let Json(hidden) = accounts(State(c.clone()), device()).await.unwrap();
        assert_eq!(hidden["connections"], json!([]));
        let refused = submit(&c, &uuid::Uuid::new_v4().to_string(), "email.messages.trash", json!({"id":"m2"}))
            .await
            .unwrap_err();
        assert_eq!(refused, (StatusCode::FORBIDDEN, "email_account_disabled".into()));
        assert_eq!(mock.calls.lock().unwrap().len(), calls);
        // Re-enabling restores the same account with its name; nothing was keyed on it.
        set(&c, json!([{"id":"acct/1","enabled":true,"displayName":"Werk"}]));
        let Json(back) = accounts(State(c.clone()), device()).await.unwrap();
        assert_eq!(back["connections"][0]["displayName"], "Werk");
        assert_eq!(back["binding"], before["binding"]);
    }

    #[tokio::test]
    async fn context_reply_preview_is_bound_to_the_same_resolved_recipient() {
        use axum::{body::{to_bytes,Body},http::Request};
        use tower::ServiceExt;
        let _serial=crate::chat::SOURCE_TEST_LOCK.lock().await;
        let (mock,base)=upstream().await;let c=config(&base);
        let sources_path=std::env::temp_dir().join(format!("email-context-sources-{}.json",uuid::Uuid::new_v4()));
        std::fs::write(&sources_path,json!([{"id":"agent","label":"Fixture","kind":"agent","transport":"hermes-rest-v1","profile":"fixture","backendId":"fixture-backend","connection":"fixture"}]).to_string()).unwrap();
        let old_sources=std::env::var_os("POCKET_CHAT_SOURCES");let old_token=std::env::var_os("POCKET_CONTEXT_TOOL_TOKEN");
        std::env::set_var("POCKET_CHAT_SOURCES",&sources_path);std::env::set_var("POCKET_CONTEXT_TOOL_TOKEN","fixture-context-token-123456");
        let d=pocket_server::open(&c.db).unwrap();let dataset=pocket_server::archive::identity(&d).unwrap();
        let session=uuid::Uuid::new_v4().to_string();let capture=json!({"app":"Email","context":{"refs":{"accountId":"acct/1","binding":Binding::capture(&c).id,"messageId":"m1"}}});
        let fence=json!({"dataset":dataset,"profile":"fixture","backendId":"fixture-backend","digest":"fixture-digest"});
        d.execute("INSERT INTO context_agent_sessions(id,op,input,capture,digest,source,fence,status,receipt,created,expires) VALUES(?,?,?,?,?,?,?,?,?,?,?)",rusqlite::params![session,"fixture-op","{}",capture.to_string(),"fixture-digest","agent",fence.to_string(),"accepted",json!({"remoteSessionId":"fixture-native"}).to_string(),1,i64::MAX]).unwrap();drop(d);
        let original=json!({"id":"m1","subject":"Fixture","from":[{"address":"sender@example.invalid"}],"replyTo":[{"address":"reply@example.invalid"}]});
        *mock.message.lock().unwrap()=Some(original.clone());
        async fn post(c:Arc<Config>,path:&str,token:&str,bridge:bool,body:Value)->(StatusCode,Value){
            let mut r=Request::builder().method("POST").uri(path).header("authorization",format!("Bearer {token}")).header("content-type","application/json");
            if bridge {r=r.header("x-hermes-session-id","fixture-native").header("x-hermes-profile","fixture");}
            let response=crate::context_agent::router().with_state(c).oneshot(r.body(Body::from(body.to_string())).unwrap()).await.unwrap();
            let status=response.status();let bytes=to_bytes(response.into_body(),1024*1024).await.unwrap();(status,serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }
        let prepare=json!({"toolCallId":uuid::Uuid::new_v4().to_string(),"tool":"email.reply.prepare","arguments":{"text":"Fixture reply"}});
        let (status,proposal)=post(c.clone(),"/v1/context-agent/tools/prepare","fixture-context-token-123456",true,prepare).await;
        assert_eq!(status,StatusCode::OK,"{proposal}");assert_eq!(proposal["preview"]["recipients"][0]["address"],"reply@example.invalid");assert_eq!(proposal["preview"]["text"],"Fixture reply");
        let mut changed=original.clone();changed["replyTo"][0]["address"]=json!("changed@example.invalid");*mock.message.lock().unwrap()=Some(changed);
        let path=format!("/v1/context-agent/proposals/{}/confirm",proposal["id"].as_str().unwrap());
        let (status,_)=post(c.clone(),&path,"fixture-device",false,json!({"opId":uuid::Uuid::new_v4().to_string(),"proposalRevision":proposal["revision"],"argumentHash":proposal["argumentHash"],"contextDigest":proposal["contextDigest"]})).await;
        assert_eq!(status,StatusCode::CONFLICT);
        assert!(mock.calls.lock().unwrap().iter().all(|(_,_,body)|body["operation"]!="email.messages.reply"));
        *mock.message.lock().unwrap()=Some(original);
        let confirmation=json!({"opId":uuid::Uuid::new_v4().to_string(),"proposalRevision":proposal["revision"],"argumentHash":proposal["argumentHash"],"contextDigest":proposal["contextDigest"]});
        let (status,receipt)=post(c.clone(),&path,"fixture-device",false,confirmation.clone()).await;assert_eq!(status,StatusCode::OK,"{receipt}");assert_eq!(receipt["status"],"accepted");
        let (status,replay)=post(c.clone(),&path,"fixture-device",false,confirmation).await;assert_eq!(status,StatusCode::OK);assert_eq!(replay,receipt);
        let calls=mock.calls.lock().unwrap();let sent:Vec<_>=calls.iter().filter(|(_,_,body)|body["operation"]=="email.messages.reply").collect();assert_eq!(sent.len(),1);assert_eq!(sent[0].2["arguments"]["id"],"m1");assert_eq!(sent[0].2["arguments"]["text"],"Fixture reply");assert_eq!(sent[0].2["arguments"]["replyAll"],false);drop(calls);
        match old_sources {Some(v)=>std::env::set_var("POCKET_CHAT_SOURCES",v),None=>std::env::remove_var("POCKET_CHAT_SOURCES")};match old_token {Some(v)=>std::env::set_var("POCKET_CONTEXT_TOOL_TOKEN",v),None=>std::env::remove_var("POCKET_CONTEXT_TOOL_TOKEN")};let _=std::fs::remove_file(sources_path);
    }
}
