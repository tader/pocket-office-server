//! Durable chat identities and write receipts. Provider calls only go through Switchboard.
#[path = "agent_chat.rs"]
pub(crate) mod agent;
#[cfg(test)]
pub(crate) static SOURCE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
use crate::{authorized, Config};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;
pub(super) type Result<T> = std::result::Result<T, (StatusCode, String)>;
pub(super) fn fail(s: impl ToString) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, s.to_string())
}
pub(super) fn db(c: &Config) -> Result<Connection> {
    let db = Connection::open(&c.db).map_err(fail)?;
    db.busy_timeout(std::time::Duration::from_secs(10))
        .map_err(fail)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS chat_conversations(id TEXT PRIMARY KEY,source TEXT NOT NULL,target TEXT NOT NULL,title TEXT NOT NULL,UNIQUE(source,target));CREATE TABLE IF NOT EXISTS chat_writes(op TEXT PRIMARY KEY,conversation TEXT NOT NULL,text TEXT NOT NULL,status TEXT NOT NULL);" ).map_err(fail)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS chat_remote_metadata(conversation TEXT PRIMARY KEY,payload TEXT NOT NULL);CREATE TABLE IF NOT EXISTS chat_contract_writes(op TEXT PRIMARY KEY,args TEXT NOT NULL,receipt TEXT);CREATE TABLE IF NOT EXISTS chat_reaction_writes(op TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,receipt TEXT);").map_err(fail)?;
    Ok(db)
}
pub(crate) fn sources_config() -> Result<Vec<Value>> {
    let path = std::env::var("POCKET_CHAT_SOURCES").unwrap_or_default();
    if path.is_empty() {
        return Ok(vec![]);
    };
    let sources: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(path).map_err(fail)?).map_err(fail)?;
    validate_sources(&sources)?;
    Ok(sources)
}
pub(crate) fn validate_sources(sources: &[Value]) -> Result<()> {
    let mut ids = std::collections::HashSet::new();
    for source in sources {
        agent::validate_source(source).map_err(fail)?;
        let id = source["id"]
            .as_str()
            .ok_or_else(|| fail("Source needs an ID"))?;
        let connection = source["connection"]
            .as_str()
            .ok_or_else(|| fail("Source needs a connection ID"))?;
        let safe = |s: &str| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        };
        if source["contract"] == true
            && (source["kind"] != "human"
                || ["enabled", "allowSend"]
                    .iter()
                    .any(|f| source.get(*f).is_some_and(|v| !v.is_boolean())))
        {
            return Err(fail("Invalid Messaging source settings"));
        }
        if !safe(id)
            || !safe(connection)
            || !ids.insert(id)
            || !matches!(source["kind"].as_str(), Some("agent" | "human"))
            || source["label"].as_str().is_none()
        {
            return Err(fail("Invalid or duplicate chat source"));
        }
    }
    Ok(())
}

fn check(h: &HeaderMap, c: &Config) -> Result<()> {
    if authorized(h, c) {
        dataset_check(h,c)
    } else {
        Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()))
    }
}
/// Shared by the device live-state endpoint as well as typed chat operations.
pub(crate) fn dataset_check(h:&HeaderMap,c:&Config)->Result<()> {
 if h.contains_key("x-pocket-dataset")||h.contains_key("x-pocket-generation") {let identity=pocket_server::archive::identity(&pocket_server::open(&c.db).map_err(fail)?).map_err(fail)?;dataset_condition(h,&identity)}else{Ok(())}
}
/// A broker source snapshot cannot acquire Agent authority or a different connection at dispatch.
fn human_source_condition(h:&HeaderMap,s:&Value)->Result<()> {
 let source=h.get("x-pocket-human-source");let connection=h.get("x-pocket-human-connection");
 if source.is_none()&&connection.is_none(){return Ok(())}
 if s["kind"]!="human"||s["enabled"]==false||agent::is_source(s)||source.and_then(|v|v.to_str().ok())!=s["id"].as_str()||connection.and_then(|v|v.to_str().ok())!=s["connection"].as_str(){return Err((StatusCode::FORBIDDEN,"chat_human_source_changed".into()))}
 Ok(())
}
/// Optional for legacy clients; the human broker supplies both on every scoped request.
fn dataset_condition(h:&HeaderMap,identity:&Value)->Result<()> {
 let dataset=h.get("x-pocket-dataset");let generation=h.get("x-pocket-generation");
 if dataset.is_none()&&generation.is_none(){return Ok(())}
 if dataset.and_then(|v|v.to_str().ok())!=identity["datasetId"].as_str()||generation.and_then(|v|v.to_str().ok())!=identity["generation"].as_str(){return Err((StatusCode::CONFLICT,"chat_dataset_changed".into()))}
 Ok(())
}
fn public(s: &Value) -> Value {
    json!({"id":s["id"],"label":s["label"],"kind":s["kind"],"connectionId":s["connection"],"contract":s["contract"]==true,"enabled":s["enabled"]!=false,"canSend":if agent::is_source(s){s["allowSend"]==true}else{s["contract"]!=true||s["allowSend"]==true},"transport":s["transport"],"profile":s["profile"],"backendId":s["backendId"]})
}
fn source(id: &str) -> Result<Value> {
    sources_config()?
        .into_iter()
        .find(|s| s["id"] == id)
        .ok_or_else(|| fail("Unknown source"))
}
pub(super) fn conversation(db: &Connection, id: &str) -> Result<Value> {
    let (src, target, title): (String, String, String) = db
        .query_row(
            "SELECT source,target,title FROM chat_conversations WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(fail)?;
    let s = source(&src)?;
    let metadata: Option<String> = db
        .query_row(
            "SELECT payload FROM chat_remote_metadata WHERE conversation=?",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(fail)?;
    let metadata = metadata
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null);
    Ok(
        json!({"conversationKind":metadata["kind"],"unread":metadata["unread"],"id":id,"title":title,"sourceId":src,"target":target,"sourceLabel":s["label"],"kind":s["kind"],"connectionId":s["connection"],"enabled":s["enabled"]!=false,"canSend":s["contract"]!=true||s["allowSend"]==true,"contract":s["contract"]==true}),
    )
}

/// Re-read one user-selected message from a human Messaging conversation before
/// preparing a context-bound reply. Agent sessions and legacy adapters cannot
/// provide the source/destination guarantees required by the proposal flow.
pub(crate) async fn context_message(
    c: &Config,
    local_id: &str,
    message_id: Option<&str>,
    thread_id: Option<&str>,
    source_id: &str,
) -> Result<(Value, Option<Value>)> {
    let db = db(c)?;
    let conv = conversation(&db, local_id)?;
    if conv["sourceId"] != source_id
        || conv["kind"] != "human"
        || conv["contract"] != true
        || conv["enabled"] == false
        || conv["canSend"] == false
    {
        return Err((StatusCode::CONFLICT, "Chat target is unavailable".into()));
    }
    let s = source(source_id)?;
    if s["contract"] != true || s["kind"] != "human" || s["enabled"] == false || s["allowSend"] == false {
        return Err((StatusCode::CONFLICT, "Chat source is not writable".into()));
    }
    let Some(message_id) = message_id else { return Ok((conv, None)); };
    let page = crate::common_chat::messages(
        c,
        &s,
        &conv,
        &crate::common_chat::Page { cursor: None, thread_id: thread_id.map(str::to_owned) },
    ).await?;
    let messages = page["messages"].as_array().ok_or_else(|| fail("Invalid message response"))?;
    let row = messages.iter().find(|m| m["id"] == message_id).cloned()
        .ok_or_else(|| (StatusCode::CONFLICT, "Chat message is no longer available".into()))?;
    if row["contentState"] != "available" || row["isOwn"] == true {
        return Err((StatusCode::CONFLICT, "Chat message cannot be replied to".into()));
    }
    Ok((conv, Some(row)))
}

pub async fn sources(State(c): State<Arc<Config>>, h: HeaderMap) -> Result<Json<Value>> {
    check(&h, &c)?;
    Ok(Json(
        json!({"sources":sources_config()?.iter().map(public).collect::<Vec<_>>()}),
    ))
}

/// Authenticated, exact local conversation -> remote target registration. This
/// renews only a short visible-chat interest, never the reconciliation tail.
pub async fn active_interest(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    check(&h, &c)?;
    let generation = c.live.generation.load(std::sync::atomic::Ordering::SeqCst);
    let client = v["clientId"]
        .as_str()
        .ok_or_else(|| fail("Missing client ID"))?;
    let sequence = v["sequence"]
        .as_u64()
        .ok_or_else(|| fail("Invalid sequence"))?;
    let target = if let Some(id) = v["conversationId"].as_str() {
        let conv = conversation(&db(&c)?, id)?;
        human_source_condition(&h,&source(conv["sourceId"].as_str().ok_or_else(||fail("Missing source"))?)?)?;
        if conv["contract"] != true || conv["enabled"] != true {
            return Err(fail("Not an enabled common Messaging conversation"));
        }
        let thread = v
            .get("threadId")
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 2048)
                    .map(str::to_owned)
                    .ok_or_else(|| fail("Invalid thread identity"))
            })
            .transpose()?;
        Some(crate::active_chat::Target {
            connection: conv["connectionId"]
                .as_str()
                .ok_or_else(|| fail("Missing connection"))?
                .into(),
            conversation: conv["target"]
                .as_str()
                .ok_or_else(|| fail("Missing destination"))?
                .into(),
            thread,
        })
    } else {
        if v.get("conversationId").is_some() || v.get("threadId").is_some() {
            return Err(fail("Invalid inactive interest"));
        }
        None
    };
    let _configuration = c
        .live
        .configuration
        .read()
        .unwrap_or_else(|e| e.into_inner());
    if generation != c.live.generation.load(std::sync::atomic::Ordering::SeqCst) {
        return Err((
            StatusCode::CONFLICT,
            "Configuration changed; refresh and retry".into(),
        ));
    }
    c.live
        .active_chat
        .interest(client, sequence, target)
        .map_err(fail)?;
    Ok(Json(
        json!({"protocol":1,"leaseMs":crate::active_chat::LEASE_MS,"intervalMs":crate::active_chat::INTERVAL_MS}),
    ))
}

pub(super) fn active_failure(
    c: &Config,
    target: &crate::active_chat::Target,
    error: (StatusCode, String),
) -> crate::active_chat::PollError {
    use crate::active_chat::PollError;
    if error.0 == StatusCode::UNAUTHORIZED
        || matches!(
            error.1.as_str(),
            "authentication_required"
                | "switchboard_auth_required"
                | "switchboard_authentication_required"
        )
    {
        return PollError::Paused;
    }
    if error.0 == StatusCode::FORBIDDEN {
        return PollError::TargetPaused;
    }
    let retry = crate::upstream::source_states(c)
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["connectionId"] == target.connection)
        .filter_map(|row| row["nextAllowed"].as_i64())
        .map(|deadline| {
            deadline
                .saturating_sub(chrono::Utc::now().timestamp_millis())
                .max(60_000) as u64
        })
        .max()
        .unwrap_or(60_000);
    PollError::RetryAfter(retry)
}
pub(super) fn active_error(error: crate::active_chat::PollError) -> (StatusCode, String) {
    use crate::active_chat::PollError;
    match error {
        PollError::Paused => (StatusCode::CONFLICT, "source_paused".into()),
        PollError::TargetPaused => (StatusCode::FORBIDDEN, "permission_denied".into()),
        PollError::RetryAfter(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "active_chat_backoff".into(),
        ),
    }
}
pub fn start_active(c: Arc<Config>) {
    let reader: crate::active_chat::Reader = {
        let c = c.clone();
        Arc::new(move |target| {
            let c = c.clone();
            Box::pin(async move {
                crate::common_chat::active_messages(&c, &target)
                    .await
                    .map_err(|error| active_failure(&c, &target, error))
            })
        })
    };
    let gate: crate::active_chat::Gate = {
        let c = c.clone();
        Arc::new(move |target| {
            crate::live::polling(&c)
                && crate::upstream::check_read(&c, &target.connection).is_ok()
                && sources_config().is_ok_and(|sources| {
                    sources.iter().any(|s| {
                        s["contract"] == true
                            && s["enabled"] != false
                            && s["connection"] == target.connection
                    })
                })
        })
    };
    let changed: crate::active_chat::Changed = {
        let c = c.clone();
        Arc::new(move |target| {
            // Only canonical connection identity enters the existing metadata feed.
            if let Ok(store) = pocket_server::live_store::Store::open(&c.db) {
                let _ = store.invalidate("chat", Some(&target.connection), false);
            }
        })
    };
    tokio::spawn(c.live.active_chat.clone().run(reader, gate, changed));
}
pub async fn list(State(c): State<Arc<Config>>, h: HeaderMap) -> Result<Json<Value>> {
    check(&h, &c)?;
    let db = db(&c)?;
    let mut q = db
        .prepare("SELECT id FROM chat_conversations ORDER BY rowid DESC")
        .map_err(fail)?;
    let ids = q
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(fail)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(fail)?;
    Ok(Json(
        json!({"conversations":ids.iter().map(|id|conversation(&db,id)).collect::<Result<Vec<_>>>()?}),
    ))
}

/// Core's human broker authorizes one conversation without loading the mixed directory.
pub async fn human_get(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>)->Result<Json<Value>> {
    check(&h,&c)?;
    let database=db(&c)?;
    if !database.query_row("SELECT EXISTS(SELECT 1 FROM chat_conversations WHERE id=?)",[&id],|row|row.get::<_,bool>(0)).map_err(fail)? {return Err((StatusCode::NOT_FOUND,"chat_conversation_denied".into()))}
    let value=conversation(&database,&id)?;
    if value["kind"]!="human" { return Err((StatusCode::FORBIDDEN,"human_conversation_required".into())); }
    Ok(Json(value))
}
#[derive(serde::Deserialize)]
pub struct HumanPage { before:Option<String> }
/// A bounded cached human index. Discovery and message reads remain separate operations.
pub async fn human_list(State(c):State<Arc<Config>>,h:HeaderMap,Query(page):Query<HumanPage>)->Result<Json<Value>> {
    check(&h,&c)?;
    let before=match page.before {Some(raw)=>raw.parse::<i64>().ok().filter(|n|*n>0).ok_or_else(||fail("Invalid human cursor"))?,None=>i64::MAX};
    let sources=sources_config()?.into_iter().filter(|s|s["kind"]=="human").map(|s|s["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let db=db(&c)?;
    let mut rows=human_index(&db,&sources,before)?;
    let more=rows.len()>50;rows.truncate(50);
    let next=if more {rows.last().map(|(row,_)|row.to_string())}else{None};
    let values=rows.iter().map(|(_,id)|{let row=conversation(&db,id)?;if row["kind"]!="human"{return Err(fail("Source changed"))};Ok(row)}).collect::<Result<Vec<_>>>()?;
    Ok(Json(json!({"conversations":values,"nextCursor":next})))
}
fn human_index(db:&Connection,sources:&[String],before:i64)->Result<Vec<(i64,String)>> {
    if sources.is_empty(){return Ok(vec![])}
    if sources.len()>500{return Err(fail("Too many human sources"))}
    let placeholders=vec!["?";sources.len()].join(",");
    let sql=format!("SELECT rowid,id FROM chat_conversations WHERE rowid<? AND source IN ({placeholders}) ORDER BY rowid DESC LIMIT 51");
    let values=std::iter::once(rusqlite::types::Value::Integer(before)).chain(sources.iter().cloned().map(rusqlite::types::Value::Text));
    let mut q=db.prepare(&sql).map_err(fail)?;
    let rows=q.query_map(rusqlite::params_from_iter(values),|r|Ok((r.get(0)?,r.get(1)?))).map_err(fail)?.collect::<std::result::Result<Vec<_>,_>>().map_err(fail)?;
    Ok(rows)
}

pub async fn create(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    check(&h, &c)?;
    let src = v["sourceId"]
        .as_str()
        .ok_or_else(|| fail("Missing source"))?;
    let s = source(src)?;
    human_source_condition(&h,&s)?;
    let target = v["target"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() < 1024)
        .ok_or_else(|| fail("Missing exact destination"))?;
    if agent::is_source(&s) {
        let opened=agent::open_existing(&c,src,target).await.map_err(agent::chat_error)?;
        return Ok(Json(conversation(&db(&c)?,opened["id"].as_str().unwrap())?));
    }
    if s["contract"] == true {
        return crate::common_chat::create(&c, &s, target).await.map(Json);
    }
    let db = db(&c)?;
    let id = uuid::Uuid::new_v4().to_string();
    db.execute(
        "INSERT OR IGNORE INTO chat_conversations VALUES(?,?,?,?)",
        params![id, src, target, target],
    )
    .map_err(fail)?;
    let id: String = db
        .query_row(
            "SELECT id FROM chat_conversations WHERE source=? AND target=?",
            params![src, target],
            |r| r.get(0),
        )
        .map_err(fail)?;
    Ok(Json(conversation(&db, &id)?))
}
async fn call(c: &Config, s: &Value, operation: &str, args: Value) -> Result<Value> {
    let op = s[operation]
        .as_str()
        .ok_or_else(|| fail(format!("Source has no {operation} operation")))?;
    if crate::admin::switchboard(c).0.is_empty() {
        return Err(fail("Switchboard is not configured"));
    };
    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/connections/{}/websocket/call",
            crate::admin::switchboard(c).0.trim_end_matches('/'),
            s["connection"]
                .as_str()
                .ok_or_else(|| fail("Missing connection"))?
        ))
        .bearer_auth(crate::admin::switchboard(c).1)
        .timeout(std::time::Duration::from_secs(25))
        .json(&json!({"operationId":op,"arguments":args}))
        .send()
        .await
        .map_err(fail)?;
    if !response.status().is_success() {
        return Err(fail("Switchboard operation failed"));
    };
    let envelope: Value = response.json().await.map_err(fail)?;
    envelope
        .get("result")
        .cloned()
        .ok_or_else(|| fail("Invalid Switchboard response"))
}
/// Discover the selected connection's actual write capability instead of
/// assuming every Messaging adapter implements optional reaction updates.
pub async fn reaction_capability(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>)->Result<Json<Value>> {
    check(&h,&c)?;
    let conv=conversation(&db(&c)?,&id)?;
    let selected=source(conv["sourceId"].as_str().ok_or_else(||fail("Missing source"))?)?;
    human_source_condition(&h,&selected)?;
    if agent::is_source(&selected)||selected["contract"]!=true||selected["enabled"]==false||selected["allowSend"]!=true||conv["enabled"]==false{return Ok(Json(json!({"available":false}))) }
    let conn=selected["connection"].as_str().ok_or_else(||fail("Missing connection"))?;
    let descriptor=crate::contracts::request(&c,reqwest::Method::GET,&format!("/api/connections/{}/contracts/v1",crate::contracts::reference(conn)),None).await?;
    let operations=descriptor["operations"].as_array().ok_or_else(||fail("Invalid contract descriptor"))?;
    Ok(Json(json!({"available":operations.iter().any(|op|op["name"]=="messaging.reactions.update"&&op["readOnly"]==false)})))
}

/// Change one reaction on the explicitly selected message. The operation is
/// reserved before dispatch; an interrupted call is never blindly repeated.
pub async fn react(State(c):State<Arc<Config>>,h:HeaderMap,Json(v):Json<Value>)->Result<Json<Value>> {
    check(&h,&c)?;
    if pocket_server::archive::paused(&db(&c)?) {return Err(fail("External writes paused after restore"))}
    let op=v["opId"].as_str().filter(|s|uuid::Uuid::parse_str(s).is_ok()).ok_or_else(||fail("Invalid operation identity"))?;
    let id=v["conversationId"].as_str().filter(|s|!s.is_empty()).ok_or_else(||fail("Missing conversation"))?;
    let message=v["messageId"].as_str().filter(|s|!s.is_empty()&&s.len()<=2048).ok_or_else(||fail("Invalid message identity"))?;
    let emoji=v["emoji"].as_str().filter(|s|!s.is_empty()&&s.chars().count()<=64).ok_or_else(||fail("Invalid reaction"))?;
    let remove=v["remove"].as_bool().ok_or_else(||fail("Missing reaction intent"))?;
    let conv=conversation(&db(&c)?,id)?;
    let selected=source(conv["sourceId"].as_str().ok_or_else(||fail("Missing source"))?)?;
    human_source_condition(&h,&selected)?;
    if agent::is_source(&selected)||selected["contract"]!=true||selected["enabled"]==false||selected["allowSend"]!=true||conv["enabled"]==false {return Err((StatusCode::FORBIDDEN,"Reaction unavailable for this source".into()))}
    let args=json!({"conversationId":conv["target"],"messageId":message,"emoji":emoji,"remove":remove});
    let fingerprint=json!({"localConversation":id,"source":selected["id"],"connection":selected["connection"],"arguments":args}).to_string();
    {
        let _guard=c.live.configuration.read().unwrap_or_else(|e|e.into_inner());
        if !sources_config()?.iter().any(|s|s==&selected){return Err((StatusCode::CONFLICT,"Source configuration changed".into()))}
        let mut db=db(&c)?;let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(fail)?;
        let old:Option<(String,Option<String>)>=tx.query_row("SELECT fingerprint,receipt FROM chat_reaction_writes WHERE op=?",[op],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(fail)?;
        if let Some((prior,receipt))=old {if prior!=fingerprint{return Err((StatusCode::CONFLICT,"Operation identity reused".into()))}return Ok(Json(match receipt{Some(raw)=>serde_json::from_str(&raw).map_err(fail)?,None=>json!({"opId":op,"status":"uncertain"})}))}
        tx.execute("INSERT INTO chat_reaction_writes VALUES(?,?,NULL)",params![op,fingerprint]).map_err(fail)?;tx.commit().map_err(fail)?;
    }
    let mut receipt=match crate::contracts::call(&c,selected["connection"].as_str().unwrap(),"messaging.reactions.update",args,Some(op)).await {
        Ok(v) if matches!(v["status"].as_str(),Some("accepted"|"rejected"|"uncertain"))=>v,
        Err((status,code)) if matches!(status,StatusCode::BAD_REQUEST|StatusCode::FORBIDDEN|StatusCode::NOT_FOUND|StatusCode::NOT_IMPLEMENTED)=>json!({"status":"rejected","code":code}),
        _=>json!({"status":"uncertain"}),
    };
    receipt["opId"]=json!(op);
    db(&c)?.execute("UPDATE chat_reaction_writes SET receipt=? WHERE op=?",params![receipt.to_string(),op]).map_err(fail)?;
    let _=pocket_server::live_store::Store::open(&c.db).and_then(|s|s.invalidate("chat",selected["connection"].as_str(),false));
    Ok(Json(receipt))
}

pub async fn send(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    check(&h, &c)?;
    if pocket_server::archive::paused(&db(&c)?) {
        return Err(fail(
            "External writes paused after restore; review the dataset in the web interface",
        ));
    }
    let op = v["opId"]
        .as_str()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
        .ok_or_else(|| fail("Invalid operation identity"))?
        .to_owned();
    let id = v["conversationId"]
        .as_str()
        .ok_or_else(|| fail("Missing conversation"))?
        .to_owned();
    let text = v["text"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 65536)
        .ok_or_else(|| fail("Invalid message"))?
        .to_owned();
    let conv = conversation(&db(&c)?, &id)?;
    let selected_source = source(conv["sourceId"].as_str().unwrap())?;
    human_source_condition(&h,&selected_source)?;
    if agent::is_source(&selected_source) { return Err((StatusCode::CONFLICT,"use_hermes_agent_run_api".into())); }
    if selected_source["contract"] == true {
        return crate::common_chat::send(&c, &selected_source, &conv, &v, &op, &text)
            .await
            .map(Json);
    }
    if v.get("threadId").is_some() || v.get("replyToId").is_some() {
        return Err(fail("This source does not support thread/reply routing"));
    }
    let conv;
    {
        let mut db = db(&c)?;
        let tx = db.transaction().map_err(fail)?;
        conv = conversation(&tx, &id)?;
        let old: Option<(String, String, String)> = tx
            .query_row(
                "SELECT conversation,text,status FROM chat_writes WHERE op=?",
                [&op],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(fail)?;
        if let Some((old_id, old_text, status)) = old {
            if old_id != id || old_text != text {
                return Err(fail("Operation identity reused with different message"));
            };
            return Ok(Json(json!({"opId":op,"status":status})));
        }
        // Persist before network I/O. A crash or ambiguous response must never trigger a second send.
        tx.execute(
            "INSERT INTO chat_writes VALUES(?,?,?,'uncertain')",
            params![op, id, text],
        )
        .map_err(fail)?;
        tx.commit().map_err(fail)?;
    }
    let s = selected_source;
    let mut args = s["sendArguments"].as_object().cloned().unwrap_or_default();
    args.insert(
        s["targetArgument"]
            .as_str()
            .unwrap_or("conversationId")
            .into(),
        conv["target"].clone(),
    );
    args.insert(
        s["textArgument"].as_str().unwrap_or("text").into(),
        json!(text),
    );
    args.insert("idempotencyKey".into(), json!(op));
    let status = match call(&c, &s, "sendOperation", json!(args)).await {
        Ok(value)
            if value.get("error").is_none()
                && matches!(
                    value["status"].as_str(),
                    Some("accepted" | "accepted_by_api")
                ) =>
        {
            "accepted"
        }
        _ => "uncertain",
    };
    db(&c)?
        .execute(
            "UPDATE chat_writes SET status=? WHERE op=?",
            params![status, op],
        )
        .map_err(fail)?;
    Ok(Json(json!({"opId":op,"status":status})))
}
pub async fn messages(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<crate::common_chat::Page>,
) -> Result<Json<Value>> {
    check(&h, &c)?;
    let conv = conversation(&db(&c)?, &id)?;
    let s = source(conv["sourceId"].as_str().unwrap())?;
    human_source_condition(&h,&s)?;
    // Shared Messaging preserves its own disabled-source conflict before provider I/O.
    if s["enabled"]==false&&s["contract"]!=true{return Err((StatusCode::FORBIDDEN,"chat_source_unavailable".into()))}
    if agent::is_source(&s) { return Err((StatusCode::CONFLICT,"use_hermes_agent_history_api".into())); }
    if s["contract"] == true {
        return crate::common_chat::messages(&c, &s, &conv, &q)
            .await
            .map(Json);
    }
    q.legacy()?;
    let mut args = s["readArguments"].as_object().cloned().unwrap_or_default();
    args.insert(
        s["targetArgument"]
            .as_str()
            .unwrap_or("conversationId")
            .into(),
        conv["target"].clone(),
    );
    args.insert("limit".into(), json!(100));
    let value = call(&c, &s, "readOperation", json!(args)).await?;
    let messages = value
        .pointer(s["messagesPointer"].as_str().unwrap_or("/messages"))
        .and_then(Value::as_array)
        .ok_or_else(|| fail("Invalid message response"))?;
    let mut normalized = Vec::new();
    for message in messages.iter().take(100) {
        let get = |field: &str, default: &str| {
            message
                .get(s[field].as_str().unwrap_or(default))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let id = get("messageIdField", "id");
        let text = get("messageTextField", "text");
        if !id.is_string() || !text.is_string() {
            return Err(fail("Invalid message identity or text"));
        }
        normalized.push(json!({"id":id,"text":text,"author":get("messageAuthorField","author").as_str().unwrap_or("Ontvangen"),"created":get("messageCreatedField","created").as_i64().unwrap_or(0)}));
    }
    Ok(Json(json!({"messages":normalized})))
}

/// Discover existing sessions/channels through a configured, read-only operation.
pub async fn discover(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<crate::common_chat::Page>,
) -> Result<Json<Value>> {
    check(&h, &c)?;
    let s = source(&id)?;
    human_source_condition(&h,&s)?;
    if agent::is_source(&s) {
        q.legacy()?;
        let page=agent::sessions(&c,&id,0,50).await.map_err(agent::chat_error)?;
        let db=db(&c)?;
        let rows=page["sessions"].as_array().unwrap().iter().map(|s|conversation(&db,s["id"].as_str().unwrap())).collect::<Result<Vec<_>>>()?;
        return Ok(Json(json!({"conversations":rows,"agentProtocol":1,"nextOffset":page["nextOffset"]})));
    }
    if s["contract"] == true {
        return crate::common_chat::discover(&c, &s, &q).await.map(Json);
    }
    q.legacy()?;
    if s["listOperation"].is_string() {
        let args = s.get("listArguments").cloned().unwrap_or(json!({}));
        let value = call(&c, &s, "listOperation", args).await?;
        let entries = value
            .pointer(
                s["conversationsPointer"]
                    .as_str()
                    .unwrap_or("/conversations"),
            )
            .and_then(Value::as_array)
            .ok_or_else(|| fail("Invalid conversation discovery response"))?;
        let db = db(&c)?;
        for entry in entries.iter().take(100) {
            let target = entry
                .get(s["conversationIdField"].as_str().unwrap_or("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| fail("Missing destination identity"))?;
            let title = entry
                .get(s["conversationTitleField"].as_str().unwrap_or("title"))
                .and_then(Value::as_str)
                .unwrap_or(target);
            db.execute(
                "INSERT OR IGNORE INTO chat_conversations VALUES(?,?,?,?)",
                params![uuid::Uuid::new_v4().to_string(), id, target, title],
            )
            .map_err(fail)?;
            db.execute(
                "UPDATE chat_conversations SET title=? WHERE source=? AND target=?",
                params![title, id, target],
            )
            .map_err(fail)?;
        }
    }
    let db = db(&c)?;
    let mut q = db
        .prepare("SELECT id FROM chat_conversations WHERE source=? ORDER BY title LIMIT 100")
        .map_err(fail)?;
    let ids = q
        .query_map([id], |r| r.get::<_, String>(0))
        .map_err(fail)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(fail)?;
    Ok(Json(
        json!({"conversations":ids.iter().map(|id|conversation(&db,id)).collect::<Result<Vec<_>>>()?}),
    ))
}

pub async fn threads(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<crate::common_chat::Page>,
) -> Result<Json<Value>> {
    check(&h, &c)?;
    let conv = conversation(&db(&c)?, &id)?;
    let s = source(conv["sourceId"].as_str().unwrap())?;
    human_source_condition(&h,&s)?;
    if s["contract"] != true {
        return Err(fail("This source does not support common threads"));
    }
    crate::common_chat::threads(&c, &s, &conv, &q)
        .await
        .map(Json)
}

pub async fn interrupt(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    check(&h, &c)?;
    let conv = conversation(&db(&c)?, &id)?;
    let s = source(conv["sourceId"].as_str().unwrap())?;
    human_source_condition(&h,&s)?;
    if agent::is_source(&s) { return Err((StatusCode::CONFLICT,"use_hermes_agent_run_action_api".into())); }
    if s["kind"] != "agent" {
        return Err(fail("This conversation is not an agent session"));
    }
    let mut args = s["interruptArguments"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    args.insert(
        s["targetArgument"]
            .as_str()
            .unwrap_or("conversationId")
            .into(),
        conv["target"].clone(),
    );
    Ok(Json(call(&c, &s, "interruptOperation", json!(args)).await?))
}

#[cfg(test)]
mod human_broker_index_tests {
 use super::*;
 #[test]
 fn large_mixed_directory_has_bounded_human_pages_and_stable_cursors(){
  let db=Connection::open_in_memory().unwrap();db.execute_batch("CREATE TABLE chat_conversations(id TEXT PRIMARY KEY,source TEXT,target TEXT,title TEXT)").unwrap();
  for n in 0..5000 {db.execute("INSERT INTO chat_conversations VALUES(?,?,?,?)",params![n.to_string(),if n%10==0{"human"}else{"agent"},"target","title"]).unwrap();}
  let sources=vec!["human".to_owned()];let first=human_index(&db,&sources,i64::MAX).unwrap();assert_eq!(51,first.len());assert!(first.iter().all(|(_,id)|id.parse::<i32>().unwrap()%10==0));
  let next=human_index(&db,&sources,first[49].0).unwrap();assert_eq!(51,next.len());assert!(next.iter().all(|(row,_)|*row<first[49].0));assert!(human_index(&db,&[],i64::MAX).unwrap().is_empty());
 }
 #[test]
 fn stale_or_partial_dataset_conditions_fail_before_chat_dispatch(){let identity=json!({"datasetId":"dataset","generation":"current"});let mut h=HeaderMap::new();assert!(dataset_condition(&h,&identity).is_ok());h.insert("x-pocket-dataset","dataset".parse().unwrap());assert!(dataset_condition(&h,&identity).is_err());h.insert("x-pocket-generation","current".parse().unwrap());assert!(dataset_condition(&h,&identity).is_ok());h.insert("x-pocket-generation","restored".parse().unwrap());assert_eq!(StatusCode::CONFLICT,dataset_condition(&h,&identity).unwrap_err().0);}
 #[test]
 fn source_ids_are_bound_parameters(){let db=Connection::open_in_memory().unwrap();db.execute_batch("CREATE TABLE chat_conversations(id TEXT,source TEXT);INSERT INTO chat_conversations VALUES('one','human')").unwrap();assert!(human_index(&db,&["human') OR 1=1 --".into()],i64::MAX).unwrap().is_empty());}
 #[tokio::test]
 async fn final_handlers_reject_a_changed_human_source_and_live_state_checks_generation(){
  let _serial=SOURCE_TEST_LOCK.lock().await;
  let dir=std::env::temp_dir().join(format!("human-broker-{}",uuid::Uuid::new_v4()));std::fs::create_dir(&dir).unwrap();let file=dir.join("sources.json");
  struct Cleanup{dir:std::path::PathBuf,old:Option<std::ffi::OsString>}
  impl Drop for Cleanup{fn drop(&mut self){match &self.old{Some(v)=>std::env::set_var("POCKET_CHAT_SOURCES",v),None=>std::env::remove_var("POCKET_CHAT_SOURCES")};let _=std::fs::remove_dir_all(&self.dir);}}
  let _cleanup=Cleanup{dir:dir.clone(),old:std::env::var_os("POCKET_CHAT_SOURCES")};std::env::set_var("POCKET_CHAT_SOURCES",&file);
  let config=Arc::new(Config{admin_proxy_key:String::new(),admin_users:vec![],public_url:String::new(),calendar_lock:tokio::sync::Mutex::new(()),live:crate::live::Runtime::new(),db:dir.join("fixture.sqlite").to_string_lossy().into_owned(),key:"fixture".into(),sprint_worker_key:String::new(),switchboard:String::new(),switchboard_token:String::new()});
  let mut h=HeaderMap::new();h.insert("authorization","Bearer fixture".parse().unwrap());h.insert("x-pocket-human-source","people".parse().unwrap());h.insert("x-pocket-human-connection","trusted".parse().unwrap());
  for changed in [json!({"id":"people","connection":"trusted","kind":"human","label":"Disabled","enabled":false}),json!({"id":"people","connection":"other","kind":"human","label":"Changed"}),json!({"id":"people","connection":"trusted","kind":"agent","label":"Agent","transport":"hermes-rest-v1","profile":"pda","backendId":"fixture"})]{
   std::fs::write(&file,json!([changed]).to_string()).unwrap();
   assert_eq!("chat_human_source_changed",create(State(config.clone()),h.clone(),Json(json!({"sourceId":"people","target":"target"}))).await.unwrap_err().1);
   assert_eq!("chat_human_source_changed",discover(State(config.clone()),h.clone(),Path("people".into()),Query(serde_json::from_value(json!({})).unwrap())).await.unwrap_err().1);
  }
  std::fs::write(&file,json!([{"id":"people","connection":"trusted","kind":"human","label":"Disabled legacy reader","enabled":false,"readOperation":"must-not-read"}]).to_string()).unwrap();
  db(&config).unwrap().execute("INSERT INTO chat_conversations VALUES('disabled-legacy','people','target','Disabled')",[]).unwrap();
  let mut legacy_headers=h.clone();legacy_headers.remove("x-pocket-human-source");legacy_headers.remove("x-pocket-human-connection");
  assert_eq!((StatusCode::FORBIDDEN,"chat_source_unavailable".into()),messages(State(config.clone()),legacy_headers,Path("disabled-legacy".into()),Query(serde_json::from_value(json!({})).unwrap())).await.unwrap_err());
  assert_eq!((StatusCode::FORBIDDEN,"chat_human_source_changed".into()),messages(State(config.clone()),h.clone(),Path("disabled-legacy".into()),Query(serde_json::from_value(json!({})).unwrap())).await.unwrap_err());
  let database=pocket_server::open(&config.db).unwrap();let identity=pocket_server::archive::identity(&database).unwrap();
  h.insert("x-pocket-dataset",identity["datasetId"].as_str().unwrap().parse().unwrap());h.insert("x-pocket-generation",identity["generation"].as_str().unwrap().parse().unwrap());
  database.execute("UPDATE dataset_state SET value=? WHERE key='generation'",[uuid::Uuid::new_v4().to_string()]).unwrap();
  assert_eq!(StatusCode::CONFLICT,crate::live::device_state(State(config),h).await.unwrap_err().0);
 }

}
