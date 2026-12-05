//! Common Messaging routing; stable local identities and durable send receipts.
use crate::{
    chat::{conversation, db, fail, Result},
    contracts, Config,
};
use axum::http::StatusCode;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

#[derive(Default, Deserialize)]
pub struct Page {
    pub(crate) cursor: Option<String>,
    #[serde(rename = "threadId")]
    pub(crate) thread_id: Option<String>,
}
impl Page {
    fn arguments(&self, threads: bool) -> Result<Value> {
        let mut args = json!({});
        if let Some(s) = &self.cursor {
            bounded(s, 65536)?;
            args["cursor"] = json!(s);
        }
        if let Some(s) = &self.thread_id {
            if !threads {
                return Err(fail("Thread not valid for conversation discovery"));
            }
            bounded(s, 2048)?;
            args["threadId"] = json!(s);
        }
        Ok(args)
    }
    pub fn legacy(&self) -> Result<()> {
        if self.cursor.is_some() || self.thread_id.is_some() {
            Err(fail(
                "This source does not support pagination or thread routing",
            ))
        } else {
            Ok(())
        }
    }
}
fn bounded(s: &str, max: usize) -> Result<()> {
    if s.is_empty() || s.len() > max {
        Err(fail("Invalid destination or continuation"))
    } else {
        Ok(())
    }
}
fn enabled(s: &Value) -> Result<()> {
    if s["enabled"] == false {
        Err((StatusCode::CONFLICT, "Source is disabled".into()))
    } else {
        Ok(())
    }
}
fn connection(s: &Value) -> &str {
    s["connection"].as_str().unwrap()
}
fn revision(c: &Config) -> u64 {
    c.live.generation.load(Ordering::SeqCst)
}
fn current(c: &Config, rev: u64) -> Result<()> {
    if revision(c) != rev {
        Err((
            StatusCode::CONFLICT,
            "Configuration changed; refresh and retry".into(),
        ))
    } else {
        Ok(())
    }
}
fn source_current(s: &Value) -> Result<()> {
    if crate::chat::sources_config()?.iter().any(|v| v == s) {
        Ok(())
    } else {
        Err((
            StatusCode::CONFLICT,
            "Source configuration changed; refresh and retry".into(),
        ))
    }
}
fn title<'a>(v: &'a Value) -> Result<(&'a str, &'a str)> {
    let id = v["id"]
        .as_str()
        .ok_or_else(|| fail("Invalid conversation identity"))?;
    bounded(id, 2048)?;
    let title = v["title"]
        .as_str()
        .filter(|s| s.len() <= 65536)
        .ok_or_else(|| fail("Invalid conversation title"))?;
    Ok((id, title))
}
fn page(v: &Value) -> Result<&Vec<Value>> {
    if !v["coverage"]["complete"].is_boolean() {
        return Err(fail("Missing coverage"));
    }
    if let Some(token) = v.get("nextCursor") {
        bounded(
            token.as_str().ok_or_else(|| fail("Invalid continuation"))?,
            65536,
        )?;
    }
    v["items"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .ok_or_else(|| fail("Invalid Messaging page"))
}
pub async fn create(c: &Config, s: &Value, target: &str) -> Result<Value> {
    enabled(s)?;
    crate::upstream::check_read(c, connection(s))?;
    bounded(target, 2048)?;
    let rev = revision(c);
    let value = contracts::call(
        c,
        connection(s),
        "messaging.conversations.get",
        json!({"id":target}),
        None,
    )
    .await?;
    let (id, label) = title(&value)?;
    if id != target {
        return Err(fail("Destination mismatch"));
    }
    let _config = c
        .live
        .configuration
        .read()
        .unwrap_or_else(|e| e.into_inner());
    current(c, rev)?;
    source_current(s)?;
    let mut storage = db(c)?;
    let db = storage
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(fail)?;
    let changed = db.execute("INSERT INTO chat_conversations VALUES(?,?,?,?) ON CONFLICT(source,target) DO UPDATE SET title=excluded.title WHERE chat_conversations.title<>excluded.title",params![uuid::Uuid::new_v4().to_string(),s["id"].as_str().unwrap(),id,label]).map_err(fail)?;
    let local: String = db
        .query_row(
            "SELECT id FROM chat_conversations WHERE source=? AND target=?",
            params![s["id"].as_str().unwrap(), id],
            |r| r.get(0),
        )
        .map_err(fail)?;
    if changed > 0 {
        pocket_server::live_store::chat(&db).map_err(fail)?;
    }
    db.execute(
        "INSERT OR REPLACE INTO chat_remote_metadata VALUES(?,?)",
        params![
            local,
            json!({"kind":value["kind"],"unread":value["unread"]}).to_string()
        ],
    )
    .map_err(fail)?;
    let result = conversation(&db, &local)?;
    db.commit().map_err(fail)?;
    Ok(result)
}
pub async fn discover(c: &Config, s: &Value, q: &Page) -> Result<Value> {
    enabled(s)?;
    crate::upstream::check_read(c, connection(s))?;
    let rev = revision(c);
    let data = contracts::call(
        c,
        connection(s),
        "messaging.conversations.list",
        q.arguments(false)?,
        None,
    )
    .await?;
    let rows = page(&data)?;
    // Validate the entire page before changing local identities or titles.
    for row in rows {
        title(row)?;
    }
    let _config = c
        .live
        .configuration
        .read()
        .unwrap_or_else(|e| e.into_inner());
    current(c, rev)?;
    source_current(s)?;
    let mut db = db(c)?;
    let tx = db.transaction().map_err(fail)?;
    let mut normalized = Vec::new();
    let mut changed = 0;
    for row in rows {
        let (target, label) = title(row)?;
        changed += tx.execute("INSERT INTO chat_conversations VALUES(?,?,?,?) ON CONFLICT(source,target) DO UPDATE SET title=excluded.title WHERE chat_conversations.title<>excluded.title",params![uuid::Uuid::new_v4().to_string(),s["id"].as_str().unwrap(),target,label]).map_err(fail)?;
        let id: String = tx
            .query_row(
                "SELECT id FROM chat_conversations WHERE source=? AND target=?",
                params![s["id"].as_str().unwrap(), target],
                |r| r.get(0),
            )
            .map_err(fail)?;
        tx.execute(
            "INSERT OR REPLACE INTO chat_remote_metadata VALUES(?,?)",
            params![
                id,
                json!({"kind":row["kind"],"unread":row["unread"]}).to_string()
            ],
        )
        .map_err(fail)?;
        let mut item = conversation(&tx, &id)?;
        item["unread"] = row["unread"].clone();
        item["conversationKind"] = row["kind"].clone();
        item["updatedAt"] = row["updatedAt"].clone();
        normalized.push(item);
    }
    if changed > 0 {
        pocket_server::live_store::chat(&tx).map_err(fail)?;
    }
    tx.commit().map_err(fail)?;
    Ok(
        json!({"conversations":normalized,"nextCursor":data["nextCursor"],"coverage":data["coverage"]}),
    )
}
pub async fn messages(c: &Config, s: &Value, conv: &Value, q: &Page) -> Result<Value> {
    enabled(s)?;
    crate::upstream::check_read(c, connection(s))?;
    if q.cursor.is_none() && c.live.active_chat.supports(connection(s)) {
        let target = crate::active_chat::Target {
            connection: connection(s).into(),
            conversation: conv["target"]
                .as_str()
                .ok_or_else(|| fail("Missing destination"))?
                .into(),
            thread: q.thread_id.clone(),
        };
        let rev = revision(c);
        let result = c
            .live
            .active_chat
            .read_shared(&target, || async {
                messages_uncached(c, s, conv, q)
                    .await
                    .map_err(|error| crate::chat::active_failure(c, &target, error))
            })
            .await
            .map_err(crate::chat::active_error)?;
        current(c, rev)?;
        source_current(s)?;
        crate::upstream::check_read(c, connection(s))?;
        return Ok(result);
    }
    messages_uncached(c, s, conv, q).await
}
pub(super) async fn active_messages(
    c: &Config,
    target: &crate::active_chat::Target,
) -> Result<Value> {
    let source = crate::chat::sources_config()?
        .into_iter()
        .find(|s| {
            s["contract"] == true && s["enabled"] != false && s["connection"] == target.connection
        })
        .ok_or_else(|| fail("Source is disabled or unavailable"))?;
    let conv = json!({"target":target.conversation});
    let q = Page {
        cursor: None,
        thread_id: target.thread.clone(),
    };
    messages_uncached(c, &source, &conv, &q).await
}
fn author_label(row: &Value) -> &str {
    row["authorDisplayName"].as_str().map(str::trim).filter(|s| !s.is_empty())
        .or_else(|| row["authorId"].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("Onbekend")
}

async fn messages_uncached(c: &Config, s: &Value, conv: &Value, q: &Page) -> Result<Value> {
    enabled(s)?;
    crate::upstream::check_read(c, connection(s))?;
    let rev = revision(c);
    let mut args = q.arguments(true)?;
    args["conversationId"] = conv["target"].clone();
    // Omit limit: adapters choose a default within their declared constraints.
    let data = contracts::call(c, connection(s), "messaging.messages.list", args, None).await?;
    current(c, rev)?;
    source_current(s)?;
    let mut normalized = Vec::new();
    for row in page(&data)? {
        let id = row["id"]
            .as_str()
            .ok_or_else(|| fail("Missing message identity"))?;
        bounded(id, 2048)?;
        if row["conversationId"] != conv["target"] {
            return Err(fail("Message destination mismatch"));
        }
        let state = row["contentState"]
            .as_str()
            .filter(|v| matches!(*v, "available" | "unavailable" | "restricted" | "deleted"))
            .ok_or_else(|| fail("Invalid content state"))?;
        let text = if state == "available" {
            row["text"].as_str().unwrap_or("")
        } else {
            ""
        };
        let created = row["createdAt"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis())
            .unwrap_or(0);
        normalized.push(json!({"id":id,"text":text,"author":author_label(row),"authorId":row["authorId"],"authorDisplayName":row["authorDisplayName"],"created":created,"createdAt":row["createdAt"],"contentState":state,"contentType":row["contentType"],"isOwn":row["isOwn"],"threadId":row["threadId"],"replyToId":row["replyToId"],"reactions":row["reactions"]}));
    }
    Ok(json!({"messages":normalized,"nextCursor":data["nextCursor"],"coverage":data["coverage"]}))
}
pub async fn threads(c: &Config, s: &Value, conv: &Value, q: &Page) -> Result<Value> {
    enabled(s)?;
    crate::upstream::check_read(c, connection(s))?;
    let rev = revision(c);
    let mut args = q.arguments(false)?;
    args["conversationId"] = conv["target"].clone();
    let data = contracts::call(c, connection(s), "messaging.threads.list", args, None).await?;
    current(c, rev)?;
    source_current(s)?;
    for row in page(&data)? {
        bounded(
            row["id"]
                .as_str()
                .ok_or_else(|| fail("Missing thread identity"))?,
            2048,
        )?;
        if row["conversationId"] != conv["target"] {
            return Err(fail("Thread destination mismatch"));
        }
    }
    Ok(json!({"threads":data["items"],"nextCursor":data["nextCursor"],"coverage":data["coverage"]}))
}

pub async fn send(
    c: &Config,
    s: &Value,
    conv: &Value,
    v: &Value,
    op: &str,
    text: &str,
) -> Result<Value> {
    let mut args = json!({"conversationId":conv["target"],"text":text});
    for f in ["threadId", "replyToId"] {
        if let Some(value) = v.get(f) {
            let value = value
                .as_str()
                .ok_or_else(|| fail("Invalid thread/reply identity"))?;
            bounded(value, 2048)?;
            args[f] = json!(value);
        }
    }
    let fingerprint = serde_json::to_string(&args).map_err(fail)?;
    let existing: bool = {
        let db = db(c)?;
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_writes WHERE op=?)",
            [op],
            |r| r.get(0),
        )
        .map_err(fail)?
    };
    if !existing {
        crate::upstream::check_read(c, connection(s))?;
    }

    {
        let _config = c
            .live
            .configuration
            .read()
            .unwrap_or_else(|e| e.into_inner());
        source_current(s)?;
        let mut db = db(c)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(fail)?;
        let old: Option<(String, String, String)> = tx
            .query_row(
                "SELECT conversation,text,status FROM chat_writes WHERE op=?",
                [op],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(fail)?;
        if let Some((id, old_text, status)) = old {
            let saved: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT args,receipt FROM chat_contract_writes WHERE op=?",
                    [op],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(fail)?;
            if id != conv["id"].as_str().unwrap()
                || old_text != text
                || saved.as_ref().is_some_and(|(a, _)| *a != fingerprint)
                || saved.is_none() && (v.get("threadId").is_some() || v.get("replyToId").is_some())
            {
                return Err(fail(
                    "Operation identity reused with different destination, text or thread",
                ));
            }
            if let Some((_, Some(receipt))) = saved {
                return serde_json::from_str(&receipt).map_err(fail);
            }
            return Ok(json!({"opId":op,"status":status}));
        }
        enabled(s)?;
        if s["allowSend"] != true {
            return Err((
                StatusCode::FORBIDDEN,
                "Sending is disabled for this source".into(),
            ));
        }
        tx.execute(
            "INSERT INTO chat_writes VALUES(?,?,?,'uncertain')",
            params![op, conv["id"].as_str().unwrap(), text],
        )
        .map_err(fail)?;
        tx.execute(
            "INSERT INTO chat_contract_writes VALUES(?,?,NULL)",
            params![op, fingerprint],
        )
        .map_err(fail)?;
        tx.commit().map_err(fail)?;
    }
    // The reservation precedes any provider call. Unknown outcomes are never resent.
    let mut receipt =
        match contracts::call(c, connection(s), "messaging.messages.send", args, Some(op)).await {
            Ok(v)
                if matches!(
                    v["status"].as_str(),
                    Some("accepted" | "rejected" | "uncertain")
                ) =>
            {
                v
            }
            _ => json!({"status":"uncertain"}),
        };
    receipt["opId"] = json!(op);
    let mut db = db(c)?;
    let tx = db.transaction().map_err(fail)?;
    tx.execute(
        "UPDATE chat_writes SET status=? WHERE op=?",
        params![receipt["status"].as_str().unwrap(), op],
    )
    .map_err(fail)?;
    tx.execute(
        "UPDATE chat_contract_writes SET receipt=? WHERE op=?",
        params![receipt.to_string(), op],
    )
    .map_err(fail)?;
    tx.commit().map_err(fail)?;
    let _ = pocket_server::live_store::Store::open(&c.db)
        .and_then(|store| store.invalidate("chat", Some(connection(s)), false));
    Ok(receipt)
}

#[cfg(test)]
mod author_tests {
    use super::*;
    #[test]
    fn labels_prefer_names_without_changing_identity() {
        let row = json!({"authorId":"123@lid","authorDisplayName":" Saved contact "});
        assert_eq!(author_label(&row), "Saved contact");
        assert_eq!(row["authorId"], "123@lid");
        assert_eq!(author_label(&json!({"authorId":"U044","authorDisplayName":null})), "U044");
        assert_eq!(author_label(&json!({"authorId":"123@lid","authorDisplayName":"  "})), "123@lid");
        assert_eq!(author_label(&json!({})), "Onbekend");
    }
}
