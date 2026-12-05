//! Durable Email write reservations. A reserved but unconfirmed action is never resent.
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
pub const SCHEMA:&str="CREATE TABLE IF NOT EXISTS email_accounts(id TEXT PRIMARY KEY);CREATE TABLE IF NOT EXISTS email_actions(id TEXT PRIMARY KEY,input TEXT NOT NULL,receipt TEXT);";
pub fn reserve(path: &str, id: &str, input: &Value) -> Result<Option<Value>, String> {
    uuid::Uuid::parse_str(id).map_err(|e| e.to_string())?;
    let mut c = crate::open(path)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let existing: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT input,receipt FROM email_actions WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some((old, receipt)) = existing {
        if old != input.to_string() {
            return Err("Operation identity reused for another email action".into());
        }
        return Ok(Some(match receipt {
            Some(s) => serde_json::from_str(&s).map_err(|e| e.to_string())?,
            None => json!({"opId":id,"status":"uncertain"}),
        }));
    }
    if crate::archive::paused(&tx) {
        return Err("External writes paused after dataset restore".into());
    }
    tx.execute(
        "INSERT INTO email_actions VALUES(?,?,NULL)",
        params![id, input.to_string()],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(None)
}
pub fn complete(path: &str, id: &str, receipt: &Value) -> Result<(), String> {
    let c = crate::open(path)?;
    c.execute(
        "UPDATE email_actions SET receipt=? WHERE id=? AND receipt IS NULL",
        params![receipt.to_string(), id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
