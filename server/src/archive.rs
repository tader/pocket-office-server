//! Portable dataset snapshots. Credentials and runtime leases are deliberately excluded.
use rusqlite::{
    params,
    types::{Value as Sql, ValueRef},
    Connection,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
type Result<T> = std::result::Result<T, String>;
const TABLES: &[&str] = &[
    "entities",
    "feedback_planning",
    "feedback_plan_operations",
    "sprint_runs",
    "sprint_run_operations",
    "sprint_run_comments",
    "changes",
    "change_times",
    "operations",
    "conflicts",
    "conflict_resolutions",
    "document_checkpoints",
    "feedback_images",
    "calendars",
    "calendar_links",
    "calendar_commands",
    "chat_conversations",
    "chat_writes",
    "chat_remote_metadata",
    "chat_contract_writes",
    "chat_reaction_writes",
    "email_accounts",
    "email_actions",
    "email_account_settings",
    "email_settings_state",
    "email_settings_operations",
    "agent_profiles",
    "agent_sessions",
    "agent_runs",
    "agent_actions",
    "agent_events",
    "context_agent_sessions",
    "context_agent_proposals",
];
fn err(e: impl ToString) -> String {
    e.to_string()
}
pub fn init(c: &Connection) -> Result<()> {
    c.execute_batch(include_str!("agent_chat.sql")).map_err(err)?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS chat_reaction_writes(op TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,receipt TEXT)").map_err(err)?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS dataset_state(key TEXT PRIMARY KEY,value TEXT NOT NULL)",
    )
    .map_err(err)?;
    for key in ["id", "generation"] {
        c.execute(
            "INSERT OR IGNORE INTO dataset_state VALUES(?,?)",
            params![key, uuid::Uuid::new_v4().to_string()],
        )
        .map_err(err)?;
    }
    Ok(())
}
fn state(c: &Connection, key: &str) -> Result<String> {
    c.query_row("SELECT value FROM dataset_state WHERE key=?", [key], |r| {
        r.get(0)
    })
    .map_err(err)
}
pub fn paused(c: &Connection) -> bool {
    state(c, "external-writes-paused").is_ok_and(|v| v == "1")
}
pub fn identity(c: &Connection) -> Result<Value> {
    init(c)?;
    Ok(
        json!({"datasetId":state(c,"id")?,"generation":state(c,"generation")?,"externalWritesPaused":paused(c)}),
    )
}
fn columns(c: &Connection, table: &str) -> Result<Vec<String>> {
    let mut q = c
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(err)?;
    let result = q
        .query_map([], |r| r.get(1))
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(result)
}
fn hash(tables: &Value) -> String {
    format!("{:x}", Sha256::digest(tables.to_string().as_bytes()))
}
pub fn export(path: &str) -> Result<Value> {
    let mut c = crate::open(path)?;
    init(&c)?;
    let tx = c.transaction().map_err(err)?;
    let mut tables = json!({});
    for &table in TABLES {
        let cols = columns(&tx, table)?;
        if cols.is_empty() {
            continue;
        }
        let mut q = tx.prepare(&format!("SELECT * FROM {table}")).map_err(err)?;
        let mut rows = q.query([]).map_err(err)?;
        let mut result = vec![];
        while let Some(r) = rows.next().map_err(err)? {
            let mut row = vec![];
            for n in 0..cols.len() {
                row.push(match r.get_ref(n).map_err(err)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(i) => json!(i),
                    ValueRef::Real(f) => json!(f),
                    ValueRef::Text(s) => json!(std::str::from_utf8(s).map_err(err)?),
                    ValueRef::Blob(b) => json!({"blob":b}),
                })
            }
            // Calendar bindings keep stable IDs but never restore write permissions or arbitrary settings.
            if table == "calendars" {
                if let Some(n) = cols.iter().position(|s| s == "config") {
                    let original: Value =
                        serde_json::from_str(row[n].as_str().ok_or("Invalid calendar")?)
                            .map_err(err)?;
                    let mut safe = json!({});
                    for key in [
                        "provider",
                        "contract",
                        "connection",
                        "calendarId",
                        "label",
                        "timezone",
                        "enabled",
                    ] {
                        if let Some(v) = original.get(key) {
                            safe[key] = v.clone()
                        }
                    }
                    safe["allowWrite"] = json!(false);
                    row[n] = json!(safe.to_string());
                }
            }
            result.push(row);
        }
        tables[table] = json!({"columns":cols,"rows":result});
    }
    let identity = identity(&tx)?;
    let value = json!({"format":"pocket-dataset","version":1,"identity":identity,"createdAt":chrono::Utc::now().to_rfc3339(),"checksum":hash(&tables),"tables":tables});
    tx.commit().map_err(err)?;
    Ok(value)
}
pub fn review(v: &Value) -> Result<Value> {
    if v["format"] != "pocket-dataset"
        || v["version"] != 1
        || !v["tables"].is_object()
        || v["checksum"] != hash(&v["tables"])
    {
        return Err("Invalid or damaged dataset snapshot".into());
    }
    for k in ["datasetId", "generation"] {
        uuid::Uuid::parse_str(
            v["identity"][k]
                .as_str()
                .ok_or("Missing dataset identity")?,
        )
        .map_err(err)?;
    }
    if v["tables"]
        .as_object()
        .unwrap()
        .keys()
        .any(|k| !TABLES.contains(&k.as_str()))
    {
        return Err("Unknown dataset table".into());
    }
    let counts = v["tables"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, t)| {
            (
                k.clone(),
                json!(t["rows"].as_array().map_or(0, |r| r.len())),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    Ok(
        json!({"identity":v["identity"],"createdAt":v["createdAt"],"counts":counts,"externalWritesWillBePaused":true}),
    )
}
/// Caller holds the process lifetime lock; never restore over a running service.
pub fn restore(path: &str, v: &Value, expected: &str) -> Result<Value> {
    review(v)?;
    if v["identity"]["datasetId"] != expected {
        return Err("Snapshot does not match the reviewed dataset".into());
    }
    let mut c = crate::open(path)?;
    init(&c)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)?;
    let existing: i64 = tx
        .query_row("SELECT count(*) FROM entities", [], |r| r.get(0))
        .map_err(err)?;
    if existing > 0 && state(&tx, "id")? != expected {
        return Err("Cannot merge independent datasets".into());
    }
    let agent_existing:i64=tx.query_row("SELECT count(*) FROM agent_actions",[],|r|r.get(0)).map_err(err)?;
    if agent_existing>0 && state(&tx,"id")?!=expected {return Err("Cannot merge independent agent dispatch ledgers".into());}
    for &table in TABLES {
        let cols = columns(&tx, table)?;
        // External action identities cannot be rolled back with an older Office
        // snapshot. Merge these immutable routing/receipt rows monotonically;
        // event payloads remain recoverable bounded snapshots, not a new dispatch.
        let agent_ledger=matches!(table,"agent_profiles"|"agent_sessions"|"agent_runs"|"agent_actions"|"context_agent_sessions"|"context_agent_proposals"|"sprint_runs"|"sprint_run_operations"|"sprint_run_comments"|"chat_reaction_writes");
        if let Some(data) = v["tables"].get(table) {
            let supplied: Vec<String> =
                serde_json::from_value(data["columns"].clone()).map_err(err)?;
            if cols != supplied || cols.is_empty() {
                return Err(format!("Incompatible schema: {table}"));
            }
            if !agent_ledger {tx.execute(&format!("DELETE FROM {table}"), []).map_err(err)?;}
            let sql = format!(
                "INSERT {} INTO {table} VALUES({})",if agent_ledger{"OR IGNORE"}else{""},
                vec!["?"; cols.len()].join(",")
            );
            let mut insert = tx.prepare(&sql).map_err(err)?;
            for row in data["rows"].as_array().ok_or("Missing rows")? {
                let row = row
                    .as_array()
                    .filter(|r| r.len() == cols.len())
                    .ok_or("Invalid row")?;
                let values = row
                    .iter()
                    .map(|v| -> Result<Sql> {
                        Ok(if v.is_null() {
                            Sql::Null
                        } else if let Some(s) = v.as_str() {
                            Sql::Text(s.into())
                        } else if let Some(n) = v.as_i64() {
                            Sql::Integer(n)
                        } else if let Some(n) = v.as_f64() {
                            Sql::Real(n)
                        } else if let Some(b) = v.get("blob") {
                            Sql::Blob(serde_json::from_value(b.clone()).map_err(err)?)
                        } else {
                            return Err("Invalid cell".into());
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                insert
                    .execute(rusqlite::params_from_iter(values))
                    .map_err(err)?;
            }
        } else if !cols.is_empty() && !agent_ledger {
            tx.execute(&format!("DELETE FROM {table}"), [])
                .map_err(err)?;
        }
    }
    // A restored worker must never resume an uncertain external build or release.
    tx.execute("UPDATE sprint_runs SET state='failed',revision=revision+1,payload=json_set(payload,'$.recoveryReason','dataset_restored') WHERE state NOT IN ('done','failed')",[]).map_err(err)?;
    tx.execute("DELETE FROM sprint_worker_lease",[]).map_err(err)?;
    for (key, value) in [
        ("id", expected.to_owned()),
        ("generation", uuid::Uuid::new_v4().to_string()),
        ("external-writes-paused", "1".into()),
    ] {
        tx.execute(
            "INSERT OR REPLACE INTO dataset_state VALUES(?,?)",
            params![key, value],
        )
        .map_err(err)?;
    }
    // No pending operation may be replayed at a provider after rolling the clock back.
    let commands = columns(&tx, "calendar_commands")?;
    if !commands.is_empty() {
        let mut q = tx
            .prepare(
                "SELECT id FROM calendar_commands WHERE state IN ('pending','sending','accepted')",
            )
            .map_err(err)?;
        let ids = q
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(err)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(err)?;
        drop(q);
        for id in ids {
            let outcome = json!({"status":"uncertain","code":"dataset_restored"});
            tx.execute(
                "UPDATE calendar_commands SET state='uncertain',receipt=?,next_retry=0 WHERE id=?",
                params![outcome.to_string(), id],
            )
            .map_err(err)?;
            let (raw, rev): (String, i64) = tx
                .query_row(
                    "SELECT payload,revision FROM entities WHERE id=?",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(err)?;
            let mut payload: Value = serde_json::from_str(&raw).map_err(err)?;
            payload["status"] = json!("uncertain");
            payload["outcome"] = outcome;
            tx.execute(
                "UPDATE entities SET payload=?,revision=revision+1 WHERE id=?",
                params![payload.to_string(), id],
            )
            .map_err(err)?;
            tx.execute("INSERT INTO changes(entity,record) VALUES(?,?)",params![id,json!({"entityId":id,"kind":"calendar-command","revision":rev+1,"payload":payload,"deleted":false}).to_string()]).map_err(err)?;
            tx.execute(
                "INSERT INTO change_times VALUES(?,?)",
                params![tx.last_insert_rowid(), chrono::Utc::now().to_rfc3339()],
            )
            .map_err(err)?;
        }
    }
    if !columns(&tx, "chat_writes")?.is_empty() {
        tx.execute("UPDATE chat_writes SET status='uncertain' WHERE status NOT IN ('accepted','rejected','uncertain')",[]).map_err(err)?;
    }
    if !columns(&tx, "agent_actions")?.is_empty() {
        tx.execute("UPDATE agent_actions SET status='uncertain',receipt=json_set(receipt,'$.status','uncertain','$.error','dataset_restored') WHERE status='dispatching'", []).map_err(err)?;
        tx.execute("UPDATE agent_runs SET after_seq=-1,upstream_revision=0,revision=revision+1,value=json_set(value,'$.gap',json('true'),'$.controls',json('[]'),'$.streamState',CASE WHEN json_extract(value,'$.payloadRetired')=1 THEN 'retired' ELSE 'paused' END),next_poll=CASE WHEN json_extract(value,'$.payloadRetired')=1 THEN 9223372036854775807 ELSE 0 END",[]).map_err(err)?;
    }
    if !columns(&tx, "calendars")?.is_empty() {
        tx.execute(
            "UPDATE calendars SET config=json_set(config,'$.allowWrite',json('false')),running=0",
            [],
        )
        .map_err(err)?;
    }
    for table in [
        "live_clients",
        "upstream_live",
        "upstream_sources",
        "upstream_control",
        "upstream_dirty",
    ] {
        if !columns(&tx, table)?.is_empty() {
            tx.execute(&format!("DELETE FROM {table}"), [])
                .map_err(err)?;
        }
    }
    crate::feedback_plan::init(&tx)?;
    // A snapshot from before Email settings existed: keep its read accounts visible.
    crate::email_settings::migrate(&tx)?;
    let result = identity(&tx)?;
    tx.commit().map_err(err)?;
    Ok(result)
}
