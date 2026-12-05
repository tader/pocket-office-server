//! Calendar write intents. Client commands are immutable; the server owns their outcome.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
pub const SCHEMA:&str="CREATE TABLE IF NOT EXISTS calendar_commands(id TEXT PRIMARY KEY,source TEXT NOT NULL,connection TEXT NOT NULL,calendar TEXT NOT NULL,operation TEXT NOT NULL,args TEXT NOT NULL,state TEXT NOT NULL,next_retry INTEGER NOT NULL DEFAULT 0,receipt TEXT,created INTEGER NOT NULL,updated INTEGER NOT NULL);CREATE INDEX IF NOT EXISTS calendar_commands_due ON calendar_commands(state,next_retry);";
type Result<T> = std::result::Result<T, String>;
fn err(e: impl ToString) -> String {
    e.to_string()
}
fn text<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= max)
        .ok_or_else(|| format!("Invalid command field: {key}"))
}
fn keys(v: &Value, allowed: &[&str]) -> Result<()> {
    if v.as_object()
        .is_none_or(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        Err("Unsupported calendar command field".into())
    } else {
        Ok(())
    }
}
fn time(v: &Value) -> Result<(bool, i64)> {
    if let Some(date) = v["date"].as_str() {
        keys(v, &["date"])?;
        let date = date.parse::<chrono::NaiveDate>().map_err(err)?;
        return Ok((
            true,
            date.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp(),
        ));
    }
    keys(v, &["dateTime", "timeZone"])?;
    text(v, "timeZone", 2048)?
        .parse::<chrono_tz::Tz>()
        .map_err(err)?;
    let date = chrono::DateTime::parse_from_rfc3339(text(v, "dateTime", 2048)?).map_err(err)?;
    Ok((false, date.timestamp()))
}
pub fn event(v: &Value, partial: bool) -> Result<()> {
    keys(v, &["title", "start", "end", "description", "location"])?;
    if v.as_object().unwrap().is_empty() {
        return Err("Empty calendar changes".into());
    }
    for (field, max) in [
        ("title", 65536),
        ("description", 262144),
        ("location", 65536),
    ] {
        if let Some(s) = v.get(field) {
            if s.as_str().is_none_or(|s| s.len() > max) {
                return Err(format!("Invalid event {field}"));
            }
        }
    }
    if !partial && !v["title"].is_string() {
        return Err("Missing title".into());
    }
    let start = v.get("start").map(time).transpose()?;
    let end = v.get("end").map(time).transpose()?;
    if !partial && (start.is_none() || end.is_none()) {
        return Err("Missing event times".into());
    }
    if let (Some((all, s)), Some((other, e))) = (start, end) {
        if all != other || e <= s {
            return Err("Event must end after it starts".into());
        }
    }
    Ok(())
}
/// Called inside the same transaction as the accepted Office change/receipt.
pub fn enqueue(db: &Connection, op: &mut crate::Change) -> Result<()> {
    if op.deleted || op.base_revision != 0 || uuid::Uuid::parse_str(&op.entity_id).is_err() {
        return Err("Calendar commands are immutable and need a UUID".into());
    }
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM entities WHERE id=?)",
            [&op.entity_id],
            |r| r.get(0),
        )
        .map_err(err)?;
    if exists {
        return Err("Calendar command identity already exists".into());
    }
    let p = &op.payload;
    keys(
        p,
        &[
            "sourceId", "action", "target", "version", "event", "changes", "status", "resolves", "targetDigest",
        ],
    )?;
    if p.get("status").is_some_and(|v| v != "pending") {
        return Err("Clients cannot set command outcomes".into());
    }
    let source = text(p, "sourceId", 128)?;
    // Validate intent shape even if permissions changed while the client was offline.
    let action = text(p, "action", 16)?;
    match action {
        "create" => {
            if p.get("target").is_some() || p.get("version").is_some() || p.get("changes").is_some()
            {
                return Err("Invalid create command".into());
            }
            event(&p["event"], false)?;
        }
        "update" | "delete" => {
            text(p, "target", 128)?;
            text(p, "version", 2048)?;
            if p.get("event").is_some() || action == "delete" && p.get("changes").is_some() {
                return Err("Invalid update/delete command".into());
            }
            if action == "update" {
                event(&p["changes"], true)?;
            }
        }
        _ => return Err("Invalid calendar action".into()),
    }
    if let Some(old) = p.get("resolves") {
        let old = old
            .as_str()
            .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            .ok_or("Invalid resolution reference")?;
        let prior: Option<String> = db
            .query_row(
                "SELECT payload FROM entities WHERE id=? AND kind='calendar-command'",
                [old],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        let prior: Value =
            serde_json::from_str(prior.as_deref().ok_or("Unknown resolution reference")?)
                .map_err(err)?;
        if prior["sourceId"] != p["sourceId"]
            || prior["target"] != p["target"]
            || !matches!(prior["status"].as_str(), Some("conflict" | "rejected"))
        {
            return Err("Invalid resolution scope".into());
        }
        let active:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM entities WHERE kind='calendar-command' AND deleted=0 AND json_extract(payload,'$.resolves')=? AND json_extract(payload,'$.status') IN ('pending','sending','accepted','uncertain','confirmed'))",[old],|r|r.get(0)).map_err(err)?;
        if active {
            return reject_enqueue(db, op, "resolution_already_pending_or_confirmed");
        }
    }
    let raw: Option<String> = db
        .query_row("SELECT config FROM calendars WHERE id=?", [source], |r| {
            r.get(0)
        })
        .optional()
        .map_err(err)?;
    let Some(raw) = raw else {
        return reject_enqueue(db, op, "source_removed");
    };
    let cfg: Value = serde_json::from_str(&raw).map_err(err)?;
    if cfg["contract"] != true || cfg["allowWrite"] != true {
        return reject_enqueue(db, op, "write_permission_revoked");
    }
    let connection = text(&cfg, "connection", 128)?;
    let calendar = text(&cfg, "calendarId", 2048)?;
    if let Some(expected) = p.get("targetDigest") {
        let expected = expected.as_str().filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("Invalid target digest")?;
        let actual = format!("{:x}", Sha256::digest(json!([source,calendar,cfg["connection"],cfg["provider"]]).to_string().as_bytes()));
        if expected != actual { return reject_enqueue(db, op, "proposal_target_changed"); }
    }
    let action = text(p, "action", 16)?;
    let mut args = json!({"calendarId":calendar});
    match action {
        "create" => {
            if p.get("target").is_some() || p.get("version").is_some() || p.get("changes").is_some()
            {
                return Err("Invalid create command".into());
            }
            event(&p["event"], false)?;
            args["event"] = p["event"].clone();
        }
        "update" | "delete" => {
            if p.get("event").is_some() || action == "delete" && p.get("changes").is_some() {
                return Err("Invalid update/delete command".into());
            }
            let target = text(p, "target", 128)?;
            let version = text(p, "version", 2048)?;
            let raw: String = db
                .query_row(
                    "SELECT payload FROM entities WHERE id=? AND kind='agenda-item'",
                    [target],
                    |r| r.get(0),
                )
                .optional()
                .map_err(err)?
                .ok_or("Unknown calendar projection")?;
            let old: Value = serde_json::from_str(&raw).map_err(err)?;
            if old["external"]["sourceId"] != source || old["external"]["calendarId"] != calendar {
                return Err("Calendar target does not belong to this source".into());
            }
            args["id"] = json!(text(&old["external"], "eventId", 2048)?);
            args["version"] = json!(version);
            if action == "update" {
                event(&p["changes"], true)?;
                args["changes"] = p["changes"].clone();
            }
        }
        _ => return Err("Invalid calendar action".into()),
    }
    let operation = format!("calendar.events.{action}");
    let now = chrono::Utc::now().timestamp_millis();
    db.execute("INSERT INTO calendar_commands(id,source,connection,calendar,operation,args,state,created,updated) VALUES(?,?,?,?,?,?,'pending',?,?)",params![op.entity_id,source,connection,calendar,operation,args.to_string(),now,now]).map_err(err)?;
    op.payload["status"] = json!("pending");
    Ok(())
}

fn reject_enqueue(db: &Connection, op: &mut crate::Change, code: &str) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    let receipt = json!({"status":"rejected","code":code});
    db.execute("INSERT INTO calendar_commands(id,source,connection,calendar,operation,args,state,receipt,created,updated) VALUES(?,?,'','','','{}','rejected',?,?,?)",params![op.entity_id,op.payload["sourceId"].as_str().unwrap(),receipt.to_string(),now,now]).map_err(err)?;
    op.payload["status"] = json!("rejected");
    op.payload["outcome"] = receipt;
    Ok(())
}

/// CAS both the execution ledger and its synchronized outcome in one SQLite transaction.
pub fn transition(
    path: &str,
    id: &str,
    from: &str,
    to: &str,
    receipt: Option<&Value>,
) -> Result<bool> {
    let valid = matches!(
        (from, to),
        ("pending", "sending" | "rejected" | "conflict")
            | (
                "sending",
                "accepted" | "rejected" | "conflict" | "uncertain"
            )
            | ("accepted", "confirmed" | "conflict")
    );
    if !valid {
        return Err("Invalid calendar command transition".into());
    }
    let mut db = crate::open(path)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)?;
    let now = chrono::Utc::now().timestamp_millis();
    if tx.execute("UPDATE calendar_commands SET state=?,receipt=COALESCE(?,receipt),next_retry=0,updated=? WHERE id=? AND state=?",params![to,receipt.map(Value::to_string),now,id,from]).map_err(err)?==0{return Ok(false)}
    let (raw, revision): (String, i64) = tx
        .query_row(
            "SELECT payload,revision FROM entities WHERE id=? AND kind='calendar-command'",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(err)?;
    let mut payload: Value = serde_json::from_str(&raw).map_err(err)?;
    payload["status"] = json!(to);
    if let Some(receipt) = receipt {
        payload["outcome"] = receipt.clone();
    }
    tx.execute(
        "UPDATE entities SET payload=?,revision=revision+1 WHERE id=?",
        params![payload.to_string(), id],
    )
    .map_err(err)?;
    let record = json!({"entityId":id,"kind":"calendar-command","payload":payload,"revision":revision+1,"deleted":false});
    tx.execute(
        "INSERT INTO changes(entity,record) VALUES(?,?)",
        params![id, record.to_string()],
    )
    .map_err(err)?;
    tx.execute(
        "INSERT INTO change_times VALUES(?,?)",
        params![tx.last_insert_rowid(), chrono::Utc::now().to_rfc3339()],
    )
    .map_err(err)?;
    crate::live_store::office(&tx)?;
    tx.commit().map_err(err)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_calendar_ranges_and_patch_shape() {
        let all = json!({"title":"Day","start":{"date":"2026-11-04"},"end":{"date":"2026-11-05"}});
        assert!(event(&all, false).is_ok());
        let mut bad = all.clone();
        bad["end"]["date"] = json!("2026-11-04");
        assert!(event(&bad, false).is_err());
        bad = all.clone();
        bad["start"]["date"] = json!("2026-02-30");
        assert!(event(&bad, false).is_err());
        assert!(event(&json!({"title":"Edit"}), true).is_ok());
        assert!(event(&json!({}), true).is_err());
        assert!(event(&json!({"attendees":["not supported"]}), true).is_err());
        assert!(event(
            &json!({"start":{"dateTime":"2026-11-04T09:00:00Z","timeZone":"invalid"}}),
            true
        )
        .is_err());
    }
    #[test]
    fn intent_and_outcome_are_atomic_and_immutable() {
        let path =
            std::env::temp_dir().join(format!("calendar-command-{}.sqlite", uuid::Uuid::new_v4()));
        let path = path.to_str().unwrap();
        let source = uuid::Uuid::new_v4().to_string();
        let db = crate::open(path).unwrap();
        db.execute_batch("CREATE TABLE calendars(id TEXT PRIMARY KEY,config TEXT NOT NULL)")
            .unwrap();
        db.execute("INSERT INTO calendars VALUES(?,?)",params![source,json!({"connection":"fixture","calendarId":"cal","contract":true,"allowWrite":true}).to_string()]).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let op = crate::Change {
            checkpoint_reason: None,
            op_id: uuid::Uuid::new_v4().to_string(),
            entity_id: id.clone(),
            base_revision: 0,
            kind: "calendar-command".into(),
            payload: json!({"sourceId":source,"action":"create","event":{"title":"Day","start":{"date":"2026-11-04"},"end":{"date":"2026-11-05"}}}),
            deleted: false,
        };
        let mut poison = op.clone();
        poison.entity_id = uuid::Uuid::new_v4().to_string();
        poison.op_id = uuid::Uuid::new_v4().to_string();
        poison.payload["status"] = json!("confirmed");
        assert!(crate::exchange_client(path, 0, vec![op.clone(), poison]).is_err());
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM calendar_commands", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let receipt =
            crate::exchange_client(path, 0, vec![op.clone()]).unwrap()["receipts"].clone();
        assert_eq!(
            crate::exchange_client(path, 0, vec![op.clone()]).unwrap()["receipts"],
            receipt
        );
        assert!(transition(path, &id, "pending", "sending", None).unwrap());
        assert!(!transition(path, &id, "pending", "sending", None).unwrap());
        let result = json!({"status":"uncertain","code":"fixture"});
        assert!(transition(path, &id, "sending", "uncertain", Some(&result)).unwrap());
        assert!(transition(path, &id, "uncertain", "sending", None).is_err());
        let (raw, rev): (String, i64) = db
            .query_row(
                "SELECT payload,revision FROM entities WHERE id=?",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(rev, 3);
        assert_eq!(
            serde_json::from_str::<Value>(&raw).unwrap()["outcome"],
            result
        );
        assert_eq!(
            db.query_row(
                "SELECT state FROM calendar_commands WHERE id=?",
                [&id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "uncertain"
        );
        let mut edit = op;
        edit.op_id = uuid::Uuid::new_v4().to_string();
        edit.base_revision = 3;
        assert!(crate::exchange_client(path, 0, vec![edit]).is_err());
        drop(db);
        let _ = std::fs::remove_file(path);
    }
}
