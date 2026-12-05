pub mod archive;
pub mod apk_release;
pub mod calendar_commands;
pub mod email_store;
pub mod email_settings;
pub mod context_agent_store;
pub mod feedback_plan;
pub mod sprint_run;
pub mod sprint_items;
pub mod sprint_releases;
pub mod live_store;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub op_id: String,
    pub entity_id: String,
    pub base_revision: i64,
    pub kind: String,
    pub payload: Value,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_reason: Option<String>,
}
pub fn open(path: &str) -> Result<Connection, String> {
    let c = Connection::open(path).map_err(|e| e.to_string())?;
    c.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    c.execute_batch("PRAGMA journal_mode=WAL;CREATE TABLE IF NOT EXISTS entities(id TEXT PRIMARY KEY,kind TEXT NOT NULL,payload TEXT NOT NULL,revision INTEGER NOT NULL,deleted INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS changes(seq INTEGER PRIMARY KEY AUTOINCREMENT,entity TEXT NOT NULL,record TEXT NOT NULL);CREATE INDEX IF NOT EXISTS changes_entity ON changes(entity,seq);CREATE TABLE IF NOT EXISTS change_times(seq INTEGER PRIMARY KEY,created_at TEXT NOT NULL);CREATE TABLE IF NOT EXISTS feedback_images(id TEXT PRIMARY KEY,feedback TEXT NOT NULL,name TEXT NOT NULL,mime TEXT NOT NULL,body BLOB NOT NULL,created INTEGER NOT NULL,used INTEGER NOT NULL DEFAULT 0);CREATE TABLE IF NOT EXISTS operations(id TEXT PRIMARY KEY,input TEXT NOT NULL,receipt TEXT NOT NULL);CREATE TABLE IF NOT EXISTS conflicts(id TEXT PRIMARY KEY,entity TEXT NOT NULL,local TEXT NOT NULL,remote TEXT NOT NULL);").map_err(|e|e.to_string())?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS document_checkpoints(entity TEXT NOT NULL,revision INTEGER NOT NULL,reason TEXT NOT NULL,created TEXT NOT NULL,PRIMARY KEY(entity,revision));CREATE TABLE IF NOT EXISTS archive_state(key TEXT PRIMARY KEY,value TEXT NOT NULL);CREATE TABLE IF NOT EXISTS conflict_resolutions(id TEXT PRIMARY KEY,input TEXT NOT NULL,result TEXT NOT NULL);").map_err(|e|e.to_string())?;
    let archived: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM archive_state WHERE key='checkpoints-migrated')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !archived {
        c.execute_batch("BEGIN IMMEDIATE; INSERT OR IGNORE INTO document_checkpoints SELECT entity,json_extract(record,'$.revision'),'legacy',COALESCE(created_at,'1970-01-01T00:00:00Z') FROM changes LEFT JOIN change_times USING(seq) WHERE json_extract(record,'$.kind') IN ('word','sheet'); INSERT OR IGNORE INTO archive_state VALUES('checkpoints-migrated','1'); COMMIT;").map_err(|e|e.to_string())?;
    }
    c.execute_batch(live_store::SCHEMA)
        .map_err(|e| e.to_string())?;
    c.execute_batch(calendar_commands::SCHEMA)
        .map_err(|e| e.to_string())?;
    archive::init(&c)?;
    feedback_plan::init(&c)?;
    sprint_run::init(&c)?;
    sprint_items::init(&c)?;
    sprint_releases::init(&c)?;
    apk_release::init(&c)?;
    c.execute_batch(email_store::SCHEMA)
        .map_err(|e| e.to_string())?;
    email_settings::init(&c)?;
    c.execute_batch(context_agent_store::SCHEMA)
        .map_err(|e| e.to_string())?;
    Ok(c)
}
pub fn exchange(path: &str, cursor: i64, ops: Vec<Change>) -> Result<Value, String> {
    exchange_inner(path, cursor, ops, false)
}
pub fn exchange_client(path: &str, cursor: i64, ops: Vec<Change>) -> Result<Value, String> {
    exchange_inner(path, cursor, ops, true)
}
fn exchange_inner(
    path: &str,
    cursor: i64,
    ops: Vec<Change>,
    client: bool,
) -> Result<Value, String> {
    if cursor < 0 || ops.len() > 100 {
        return Err("invalid batch".into());
    };
    let mut c = open(path)?;
    let tx = c
        .transaction_with_behavior(if ops.is_empty() {
            rusqlite::TransactionBehavior::Deferred
        } else {
            rusqlite::TransactionBehavior::Immediate
        })
        .map_err(|e| e.to_string())?;
    let value = exchange_transaction(&tx, cursor, ops, client)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(value)
}
fn exchange_transaction(
    tx: &rusqlite::Transaction<'_>,
    cursor: i64,
    ops: Vec<Change>,
    client: bool,
) -> Result<Value, String> {
    let maximum: i64 = tx
        .query_row("SELECT COALESCE(MAX(seq),0) FROM changes", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if cursor > maximum {
        return Err("invalid cursor; full synchronization required".into());
    }
    let feedback_changed = ops.iter().any(|op| op.kind == "feedback");
    let chat_only = !ops.is_empty() && ops.iter().all(|op| op.kind == "chat-state");
    let mut receipts = vec![];
    for mut op in ops {
        if op.op_id.is_empty()
            || op.entity_id.is_empty()
            || op.base_revision < 0
            || !matches!(
                op.kind.as_str(),
                "word"
                    | "sheet"
                    | "agenda-item"
                    | "agenda-mark"
                    | "calendar-command"
                    | "calendar-source"
                    | "folder"
                    | "shortcut"
                    | "feedback"
                    | "chat-state"
                    | "agenda-view-set"
                    | "calendar-appearance"
                    | "agenda-document"
                    | "agenda-membership"
            )
        {
            return Err("invalid operation".into());
        };
        if op
            .checkpoint_reason
            .as_ref()
            .is_some_and(|r| !matches!(r.as_str(), "save" | "restore"))
            || op.checkpoint_reason.is_some() && !matches!(op.kind.as_str(), "word" | "sheet")
        {
            return Err("Invalid checkpoint reason".into());
        }
        let input = serde_json::to_string(&op).map_err(|e| e.to_string())?;
        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT input,receipt FROM operations WHERE id=?1",
                [&op.op_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some((original, receipt)) = prior {
            if original != input {
                return Err("operation identity reused with different content".into());
            };
            receipts.push(serde_json::from_str::<Value>(&receipt).map_err(|e| e.to_string())?);
            continue;
        }
        if let Some(guard)=op.payload.get("_agendaDelete").cloned() {
            let document=guard["document"].as_str().filter(|v|v.starts_with("agenda-document:")).ok_or("Invalid agenda deletion guard")?;
            let revision=guard["revision"].as_i64().filter(|v|*v>0).ok_or("Invalid agenda deletion guard")?;
            if !op.deleted || !matches!(op.kind.as_str(),"agenda-item"|"agenda-membership") || guard.as_object().is_none_or(|v|v.len()!=2) {return Err("Invalid agenda deletion guard".into())}
            let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM entities WHERE id=? AND kind='agenda-document' AND revision=? AND deleted=1)",params![document,revision],|r|r.get(0)).map_err(|e|e.to_string())?;
            if !valid {
                let receipt=json!({"opId":op.op_id,"status":"agenda_delete_cancelled"});
                tx.execute("INSERT INTO operations VALUES(?,?,?)",params![op.op_id,input,receipt.to_string()]).map_err(|e|e.to_string())?;
                receipts.push(receipt);
                continue;
            }
            op.payload.as_object_mut().ok_or("Invalid agenda deletion")?.remove("_agendaDelete");
        }
        let existing: Option<(i64, String, bool)> = tx
            .query_row(
                "SELECT revision,payload,deleted FROM entities WHERE id=?1",
                [&op.entity_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let current_kind: Option<String> = tx
            .query_row(
                "SELECT kind FROM entities WHERE id=?1",
                [&op.entity_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if current_kind.is_some_and(|kind| kind != op.kind) {
            return Err("entity kind cannot change".into());
        }
        if op.kind=="calendar-appearance" {
            let key=op.payload["calendarKey"].as_str().filter(|k|!k.is_empty()&&k.len()<=256).ok_or("Invalid calendar identity")?;
            let color=op.payload["color"].as_str().ok_or("Missing calendar color")?;
            if op.entity_id!=format!("calendar-appearance:{key}") || op.payload.as_object().is_none_or(|o|o.len()!=2) || (!color.is_empty()&&!(color.len()==7&&color.starts_with('#')&&color[1..].bytes().all(|b|b.is_ascii_hexdigit()))){return Err("Invalid calendar appearance".into())}
        }
        if op.kind == "agenda-view-set" {
            if uuid::Uuid::parse_str(&op.entity_id).is_err()
                || op.payload["title"]
                    .as_str()
                    .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 100)
                || op.payload["members"].as_array().is_none_or(|a| {
                    a.len() > 500
                        || a.iter()
                            .any(|v| v.as_str().is_none_or(|s| s.is_empty() || s.len() > 128))
                })
            {
                return Err("Invalid calendar set".into());
            }
        }
        if op.kind == "agenda-document" {
            let identity = op.entity_id.strip_prefix("agenda-document:");
            let primary = identity == Some("primary");
            if identity.is_none_or(|id| id != "primary" && uuid::Uuid::parse_str(id).is_err())
                || op.payload.as_object().is_none_or(|v| v.len() != if primary { 1 } else if op.deleted && v.contains_key("seenThrough") { 3 } else { 2 })
                || (op.payload.get("seenThrough").is_some() && (!op.deleted || op.payload["seenThrough"].as_i64().is_none_or(|v|v<0||v>maximum)))
                || op.payload["parent"].as_str().is_none_or(|parent| {
                    !parent.is_empty() && uuid::Uuid::parse_str(parent).is_err()
                })
                || (!primary && op.payload["title"].as_str().is_none_or(|s|s.trim().is_empty() || s.chars().count()>256))
                || (primary && op.deleted)
            {
                return Err("Invalid agenda document location".into());
            }
        }
        if op.kind == "agenda-membership" {
            let event=op.payload["eventId"].as_str().filter(|v|!v.is_empty()&&v.len()<=128);
            let document=op.payload["documentId"].as_str().and_then(|v|v.strip_prefix("agenda-document:"));
            if op.payload.as_object().is_none_or(|v|v.len()!=2)
                || event.is_none_or(|id|op.entity_id!=format!("agenda-membership:{id}"))
                || document.is_none_or(|id|id=="primary"||uuid::Uuid::parse_str(id).is_err())
            {
                return Err("Invalid agenda membership".into());
            }
        }
        if op.kind == "chat-state" {
            if op.payload.to_string().len() > 8192 {
                return Err("Chat state too large".into());
            }
            let field = op.payload["field"].as_str().ok_or("Missing chat field")?;
            let key = op.payload["key"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 4096)
                .ok_or("Invalid chat key")?;
            // URI encoding is the Android/client identity convention. The payload is
            // bounded and cannot change provider destinations or credentials.
            let encoded: String = key
                .as_bytes()
                .iter()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"_-!.~'()*".contains(b) {
                        (*b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect();
            if op.entity_id != format!("chat-state:{field}:{encoded}") || op.deleted {
                return Err("Invalid chat state identity".into());
            }
            match field {
                "pin" if op.payload["value"].is_boolean() => {}
                "read"
                    if op.payload["through"].as_i64().is_some_and(|n| n >= 0)
                        && op.payload["forced"].is_boolean() => {}
                "collection" if op.payload["name"].as_str() == Some(key) && key.len() <= 200 => {}
                "membership"
                    if op.payload["name"]
                        .as_str()
                        .is_some_and(|n| !n.is_empty() && n.len() <= 200)
                        && op.payload["conversationId"]
                            .as_str()
                            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
                        && op.payload["value"].is_boolean()
                        && key
                            == format!(
                                "{}/thread/{}",
                                op.payload["conversationId"].as_str().unwrap_or(""),
                                op.payload["name"].as_str().unwrap_or("")
                            ) => {}
                _ => return Err("Invalid chat preference".into()),
            }
            if matches!(field, "pin" | "read") && uuid::Uuid::parse_str(key).is_err() {
                return Err("Invalid chat conversation".into());
            }
        }
        if client && op.kind == "calendar-source" {
            return Err("Calendar source metadata is server-owned".into());
        }
        if client && op.kind == "calendar-command" {
            calendar_commands::enqueue(&tx, &mut op)?;
        }
        if client
            && op.kind == "agenda-item"
            && (op.payload.get("external").is_some()
                || existing
                    .as_ref()
                    .and_then(|x| serde_json::from_str::<Value>(&x.1).ok())
                    .is_some_and(|p| p.get("external").is_some()))
        {
            return Err(
                "Imported calendar entries are read-only; use a completion annotation".into(),
            );
        }
        if op.kind == "agenda-mark" {
            let event = op.payload["eventId"]
                .as_str()
                .ok_or("Missing annotation target")?;
            if op.entity_id != format!("agenda-mark:{event}") || !op.payload["done"].is_boolean() {
                return Err("Invalid annotation".into());
            }
            let target: Option<String> = tx
                .query_row(
                    "SELECT payload FROM entities WHERE id=? AND kind='agenda-item'",
                    [event],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if !target
                .and_then(|p| serde_json::from_str::<Value>(&p).ok())
                .is_some_and(|p| p.get("external").is_some())
            {
                return Err("Annotation target must be an imported appointment".into());
            }
        }
        if op.kind == "feedback" {
            if op.payload.get("attachments").is_none() {
                if let Some(old) = existing
                    .as_ref()
                    .and_then(|v| serde_json::from_str::<Value>(&v.1).ok())
                    .and_then(|p| p.get("attachments").cloned())
                {
                    op.payload["attachments"] = old;
                }
            }
            if let Some(images) = op.payload.get("attachments") {
                let images = images.as_array().ok_or("Invalid attachments")?;
                if images.len() > 10 {
                    return Err("Maximum 10 attachments".into());
                }
                for image in images {
                    let id = image["id"].as_str().ok_or("Invalid image identity")?;
                    let found: i64 = tx
                        .query_row(
                            "SELECT count(*) FROM feedback_images WHERE id=? AND feedback=?",
                            params![id, op.entity_id],
                            |r| r.get(0),
                        )
                        .map_err(|e| e.to_string())?;
                    if found != 1 {
                        return Err("Image not found for this feedback".into());
                    }
                    tx.execute("UPDATE feedback_images SET used=1 WHERE id=?", [id])
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        if op.kind == "chat-state" && op.payload["field"] == "read" {
            if let Some(old) = existing
                .as_ref()
                .and_then(|v| serde_json::from_str::<Value>(&v.1).ok())
            {
                op.payload["through"] = json!(op.payload["through"]
                    .as_i64()
                    .unwrap_or(0)
                    .max(old["through"].as_i64().unwrap_or(0)));
            }
        }
        let revision = existing.as_ref().map(|x| x.0).unwrap_or(0);
        let receipt = if revision != op.base_revision {
            let id = uuid::Uuid::new_v4().to_string();
            let remote=existing.map(|(v,p,d)|json!({"revision":v,"payload":serde_json::from_str::<Value>(&p).unwrap_or(Value::Null),"deleted":d})).unwrap_or(Value::Null);
            tx.execute(
                "INSERT INTO conflicts VALUES(?1,?2,?3,?4)",
                params![id, op.entity_id, input, remote.to_string()],
            )
            .map_err(|e| e.to_string())?;
            json!({"opId":op.op_id,"status":"conflict","conflictId":id,"revision":revision})
        } else {
            if matches!(op.kind.as_str(), "word" | "sheet")
                && op.checkpoint_reason.is_some()
                && existing
                    .as_ref()
                    .is_some_and(|(_, p, d)| p == &op.payload.to_string() && *d == op.deleted)
            {
                tx.execute(
                    "INSERT OR IGNORE INTO document_checkpoints VALUES(?,?,?,?)",
                    params![
                        op.entity_id,
                        revision,
                        op.checkpoint_reason.as_deref().unwrap(),
                        chrono::Utc::now().to_rfc3339()
                    ],
                )
                .map_err(|e| e.to_string())?;
                let receipt = json!({"opId":op.op_id,"status":"accepted","revision":revision});
                tx.execute(
                    "INSERT INTO operations VALUES(?,?,?)",
                    params![op.op_id, input, receipt.to_string()],
                )
                .map_err(|e| e.to_string())?;
                receipts.push(receipt);
                continue;
            }
            let next = revision + 1;
            tx.execute("INSERT INTO entities VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET payload=excluded.payload,revision=excluded.revision,deleted=excluded.deleted",params![op.entity_id,op.kind,op.payload.to_string(),next,op.deleted]).map_err(|e|e.to_string())?;
            let record = json!({"entityId":op.entity_id,"kind":op.kind,"payload":op.payload,"revision":next,"deleted":op.deleted});
            tx.execute(
                "INSERT INTO changes(entity,record) VALUES(?1,?2)",
                params![op.entity_id, record.to_string()],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO change_times(seq,created_at) VALUES(?,?)",
                params![tx.last_insert_rowid(), chrono::Utc::now().to_rfc3339()],
            )
            .map_err(|e| e.to_string())?;
            if matches!(op.kind.as_str(), "word" | "sheet") && !op.deleted {
                let last:Option<String>=tx.query_row("SELECT created FROM document_checkpoints WHERE entity=? ORDER BY revision DESC LIMIT 1",[&op.entity_id],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
                let due = last
                    .as_deref()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .is_none_or(|t| {
                        chrono::Utc::now().signed_duration_since(t).num_seconds() >= 300
                    });
                if due || op.checkpoint_reason.is_some() {
                    tx.execute(
                        "INSERT OR IGNORE INTO document_checkpoints VALUES(?,?,?,?)",
                        params![
                            op.entity_id,
                            next,
                            op.checkpoint_reason.as_deref().unwrap_or(if revision == 0 {
                                "initial"
                            } else {
                                "periodic"
                            }),
                            chrono::Utc::now().to_rfc3339()
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
            let mut receipt = json!({"opId":op.op_id,"status":"accepted","revision":next});
            if record["kind"] == "calendar-command" {
                receipt["record"] = record;
            }
            receipt
        };
        tx.execute(
            "INSERT INTO operations VALUES(?1,?2,?3)",
            params![op.op_id, input, receipt.to_string()],
        )
        .map_err(|e| e.to_string())?;
        receipts.push(receipt);
    }
    if feedback_changed {
        feedback_plan::reactivate_reopened(tx)?;
    }
    let mut page = vec![];
    let mut next = cursor;
    {
        let mut st = tx
            .prepare("SELECT seq,record FROM changes WHERE seq>?1 ORDER BY seq LIMIT 101")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([cursor], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (seq, raw) = row.map_err(|e| e.to_string())?;
            page.push((
                seq,
                serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())?,
            ));
        }
    }
    let more = page.len() > 100;
    page.truncate(100);
    let changes: Vec<Value> = page
        .into_iter()
        .map(|(seq, mut value)| {
            next = seq;
            value["cursor"] = json!(seq);
            value
        })
        .collect();
    let after: i64 = tx
        .query_row("SELECT COALESCE(MAX(seq),0) FROM changes", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if after > maximum {
        if chat_only {
            live_store::chat(&tx)?;
        } else {
            live_store::office(&tx)?;
        }
    }
    Ok(json!({"receipts":receipts,"changes":changes,"cursor":next,"hasMore":more}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_device_and_projection_writes_commit_without_snapshot_upgrade_failures() {
        let path = std::env::temp_dir().join(format!("office-race-{}.db", uuid::Uuid::new_v4()));
        let path = path.to_str().unwrap().to_owned();
        open(&path).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|worker| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for n in 0..30 {
                        let id = format!("{worker}-{n}");
                        let op = Change {
                            checkpoint_reason: None,
                            op_id: id.clone(),
                            entity_id: id,
                            base_revision: 0,
                            kind: "word".into(),
                            payload: json!({"text":"fixture"}),
                            deleted: false,
                        };
                        let receipt = exchange(&path, 0, vec![op.clone()]).unwrap();
                        assert_eq!(receipt["receipts"][0]["status"], "accepted");
                        exchange(&path, 0, vec![op]).unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let db = open(&path).unwrap();
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM entities", [], |r| r.get(0))
            .unwrap();
        let events: i64 = db
            .query_row("SELECT COUNT(*) FROM live_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 120);
        assert_eq!(events, 120);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn secondary_agenda_membership_has_independent_validated_identity() {
        let path=std::env::temp_dir().join(format!("agenda-membership-{}.db",uuid::Uuid::new_v4()));
        let path=path.to_str().unwrap();let doc=format!("agenda-document:{}",uuid::Uuid::new_v4());let event=uuid::Uuid::new_v4().to_string();
        let mut op=Change{checkpoint_reason:None,op_id:uuid::Uuid::new_v4().to_string(),entity_id:doc.clone(),base_revision:0,kind:"agenda-document".into(),payload:json!({"title":"Werk","parent":""}),deleted:false};
        assert_eq!(exchange(path,0,vec![op.clone()]).unwrap()["receipts"][0]["status"],"accepted");
        op.op_id=uuid::Uuid::new_v4().to_string();op.entity_id=format!("agenda-membership:{event}");op.kind="agenda-membership".into();op.payload=json!({"eventId":event,"documentId":doc});
        assert_eq!(exchange(path,0,vec![op.clone()]).unwrap()["receipts"][0]["status"],"accepted");
        op.op_id=uuid::Uuid::new_v4().to_string();op.entity_id="agenda-membership:other".into();assert!(exchange(path,0,vec![op]).is_err());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn agenda_document_location_is_versioned_and_validated() {
        let path = std::env::temp_dir().join(format!("agenda-location-{}.db", uuid::Uuid::new_v4()));
        let path = path.to_str().unwrap();
        let folder = uuid::Uuid::new_v4().to_string();
        let mut op = Change {
            checkpoint_reason: None,
            op_id: uuid::Uuid::new_v4().to_string(),
            entity_id: "agenda-document:primary".into(),
            base_revision: 0,
            kind: "agenda-document".into(),
            payload: json!({"parent": folder}),
            deleted: false,
        };
        let first = exchange(path, 0, vec![op.clone()]).unwrap();
        assert_eq!(first["receipts"][0]["status"], "accepted");
        assert_eq!(first["changes"][0]["payload"], op.payload);
        op.op_id = uuid::Uuid::new_v4().to_string();
        op.payload = json!({"parent": ""});
        assert_eq!(exchange(path, 0, vec![op.clone()]).unwrap()["receipts"][0]["status"], "conflict");
        op.base_revision = 1;
        op.op_id = uuid::Uuid::new_v4().to_string();
        assert_eq!(exchange(path, 0, vec![op.clone()]).unwrap()["receipts"][0]["status"], "accepted");
        op.op_id = uuid::Uuid::new_v4().to_string();
        op.payload = json!({"parent": "not-a-folder-id"});
        assert!(exchange(path, 0, vec![op.clone()]).is_err());
        op.payload = json!({"parent": "", "unexpected": true});
        assert!(exchange(path, 0, vec![op]).is_err());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn retries_conflicts_and_deletion() {
        let p = std::env::temp_dir().join(format!("pocket-sync-{}.db", uuid::Uuid::new_v4()));
        let p = p.to_str().unwrap();
        let mut op = Change {
            checkpoint_reason: None,
            op_id: "first".into(),
            entity_id: "doc".into(),
            base_revision: 0,
            kind: "word".into(),
            payload: json!({"text":"one"}),
            deleted: false,
        };
        let first = exchange(p, 0, vec![op.clone()]).unwrap();
        assert_eq!(first["receipts"][0]["revision"], 1);
        assert_eq!(
            exchange(p, 0, vec![op.clone()]).unwrap()["changes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        op.op_id = "offline".into();
        op.payload = json!({"text":"other"});
        assert_eq!(
            exchange(p, 1, vec![op.clone()]).unwrap()["receipts"][0]["status"],
            "conflict"
        );
        op.op_id = "delete".into();
        op.base_revision = 1;
        op.deleted = true;
        assert_eq!(
            exchange(p, 1, vec![op.clone()]).unwrap()["changes"][0]["deleted"],
            true
        );
        op.payload = json!({});
        assert!(exchange(p, 0, vec![op]).is_err());
        std::fs::remove_file(p).unwrap();
    }
}

pub fn conflicts(path: &str) -> Result<Value, String> {
    let c = open(path)?;
    let mut st = c
        .prepare("SELECT id,entity,local,remote FROM conflicts WHERE id NOT IN (SELECT id FROM conflict_resolutions) ORDER BY rowid")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut items = vec![];
    for row in rows {
        let (id, entity, local, remote) = row.map_err(|e| e.to_string())?;
        items.push(json!({"id":id,"entityId":entity,"local":serde_json::from_str::<Value>(&local).map_err(|e|e.to_string())?,"remoteAtConflict":serde_json::from_str::<Value>(&remote).map_err(|e|e.to_string())?}));
    }
    Ok(json!(items))
}

/// The immutable sync log is also the document archive. Legacy records have no timestamp.
pub fn document_history(path: &str, id: &str, before: i64) -> Result<Value, String> {
    let c = open(path)?;
    let mut st = c.prepare("SELECT record,created_at FROM changes LEFT JOIN change_times USING(seq) WHERE entity=? AND json_extract(record,'$.kind') IN ('word','sheet') AND json_extract(record,'$.revision')<? ORDER BY seq DESC LIMIT 101").map_err(|e|e.to_string())?;
    let mut versions = st.query_map(params![id,before], |r| {
        let v: Value = serde_json::from_str(&r.get::<_,String>(0)?).unwrap_or(Value::Null);
        Ok(json!({"revision":v["revision"],"kind":v["kind"],"title":v["payload"]["title"],"deleted":v["deleted"],"createdAt":r.get::<_,Option<String>>(1)?}))
    }).map_err(|e|e.to_string())?.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?;
    let more = versions.len() > 100;
    versions.truncate(100);
    Ok(json!({"versions":versions,"hasMore":more}))
}
pub fn document_version(path: &str, id: &str, revision: i64) -> Result<Value, String> {
    let c = open(path)?;
    let raw: String = c.query_row("SELECT record FROM changes WHERE entity=? AND json_extract(record,'$.revision')=? AND json_extract(record,'$.kind') IN ('word','sheet')",params![id,revision],|r|r.get(0)).map_err(|_|"Document version not found".to_string())?;
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}

/// Checkpoints plus the live head; full revision history remains available separately.
pub fn document_checkpoints(path: &str, id: &str, before: i64) -> Result<Value, String> {
    let c = open(path)?;
    let mut q=c.prepare("SELECT record,t.created_at,p.reason FROM changes ch LEFT JOIN change_times t ON t.seq=ch.seq LEFT JOIN document_checkpoints p ON p.entity=ch.entity AND p.revision=json_extract(ch.record,'$.revision') WHERE ch.entity=?1 AND json_extract(record,'$.kind') IN ('word','sheet') AND json_extract(record,'$.revision')<?2 AND (p.revision IS NOT NULL OR json_extract(record,'$.revision')=(SELECT revision FROM entities WHERE id=?1)) ORDER BY ch.seq DESC LIMIT 101").map_err(|e|e.to_string())?;
    let mut rows=q.query_map(params![id,before],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?))).map_err(|e|e.to_string())?.map(|r|{let(raw,time,reason)=r.map_err(|e|e.to_string())?;let v:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;Ok(json!({"revision":v["revision"],"kind":v["kind"],"title":v["payload"]["title"],"deleted":v["deleted"],"createdAt":time,"reason":reason.unwrap_or("current".into())}))}).collect::<Result<Vec<Value>,String>>()?;
    let more = rows.len() > 100;
    rows.truncate(100);
    Ok(json!({"versions":rows,"hasMore":more}))
}

/// Resolve against the reviewed head in one transaction; retries keep their exact outcome.
pub fn resolve_conflict(path: &str, id: &str, request: &Value) -> Result<Value, String> {
    let action = request["action"].as_str().ok_or("Missing choice")?;
    if !matches!(action, "server" | "local" | "copy") {
        return Err("Invalid choice".into());
    }
    let revision = request["revision"]
        .as_i64()
        .ok_or("Missing reviewed revision")?;
    let op = request["opId"]
        .as_str()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
        .ok_or("Missing operation identity")?;
    let mut c = open(path)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    if let Some((input, result)) = tx
        .query_row(
            "SELECT input,result FROM conflict_resolutions WHERE id=?",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?
    {
        if input != request.to_string() {
            return Err("Conflict already resolved with another choice".into());
        }
        return serde_json::from_str(&result).map_err(|e| e.to_string());
    }
    let raw: String = tx
        .query_row("SELECT local FROM conflicts WHERE id=?", [id], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let mut local: Change = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if !matches!(local.kind.as_str(), "word" | "sheet" | "agenda-item")
        || local.payload.get("external").is_some()
    {
        return Err("Use the calendar command review for imported appointments".into());
    }
    let (head, kind, payload): (i64, String, String) = tx
        .query_row(
            "SELECT revision,kind,payload FROM entities WHERE id=?",
            [&local.entity_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| e.to_string())?;
    if head != revision || kind != local.kind {
        return Err("The item changed again; compare the current version first".into());
    }
    if serde_json::from_str::<Value>(&payload)
        .map_err(|e| e.to_string())?
        .get("external")
        .is_some()
    {
        return Err("Imported appointment is read-only".into());
    }
    let result = if action == "server" {
        json!({"status":"resolved","entityId":local.entity_id,"action":action})
    } else {
        local.op_id = op.into();
        local.base_revision = head;
        local.checkpoint_reason = if matches!(local.kind.as_str(), "word" | "sheet") {
            Some("restore".into())
        } else {
            None
        };
        if action == "copy" {
            if local.deleted {
                return Err("A deleted local version cannot be copied".into());
            }
            local.entity_id = uuid::Uuid::new_v4().to_string();
            local.base_revision = 0;
            let title = local.payload["title"]
                .as_str()
                .unwrap_or("Kopie")
                .to_owned();
            local.payload["title"] = json!(format!("{} (bewaarde kopie)", title));
        }
        let entity = local.entity_id.clone();
        let result = exchange_transaction(&tx, 0, vec![local], false)?;
        if result["receipts"][0]["status"] != "accepted" {
            return Err("The item changed again".into());
        }
        json!({"status":"resolved","entityId":entity,"action":action})
    };
    tx.execute(
        "INSERT INTO conflict_resolutions VALUES(?,?,?)",
        params![id, request.to_string(), result.to_string()],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(result)
}
