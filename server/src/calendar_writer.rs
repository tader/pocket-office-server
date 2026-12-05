//! Executes durable calendar commands. Never retries a write with an unknown outcome.
use crate::{admin, calendar, contracts, Config};
use pocket_server::calendar_commands::transition;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
type Result<T> = std::result::Result<T, String>;
fn err(e: impl ToString) -> String {
    e.to_string()
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
struct Command {
    id: String,
    source: String,
    connection: String,
    calendar: String,
    operation: String,
    args: Value,
    state: String,
    receipt: Value,
    updated: i64,
}
fn cfg(c: &Config, cmd: &Command) -> Result<Value> {
    let db = admin::db(c).map_err(|e| e.1)?;
    let raw: Option<String> = db
        .query_row(
            "SELECT config FROM calendars WHERE id=?",
            [&cmd.source],
            |r| r.get(0),
        )
        .optional()
        .map_err(err)?;
    let cfg: Value = serde_json::from_str(raw.as_deref().ok_or("source_removed")?).map_err(err)?;
    if cfg["connection"] != cmd.connection
        || cfg["calendarId"] != cmd.calendar
        || cfg["contract"] != true
    {
        return Err("source_changed".into());
    }
    Ok(cfg)
}
fn retry(c: &Config, cmd: &Command, delay: i64) -> Result<()> {
    admin::db(c)
        .map_err(|e| e.1)?
        .execute(
            "UPDATE calendar_commands SET next_retry=? WHERE id=? AND state=?",
            params![now() + delay, cmd.id, cmd.state],
        )
        .map_err(err)?;
    Ok(())
}
fn outcome(c: &Config, cmd: &Command, to: &str, code: &str) -> Result<()> {
    transition(
        &c.db,
        &cmd.id,
        &cmd.state,
        to,
        Some(&json!({"status":"rejected","code":code})),
    )?;
    Ok(())
}
fn can_work(c: &Config, generation: u64, connection: &str) -> bool {
    generation == c.live.generation.load(Ordering::SeqCst)
        && crate::live::polling(c)
        && crate::upstream::can_read(c, connection)
}
async fn pending(c: &Config, cmd: &Command) -> Result<()> {
    let generation = c.live.generation.load(Ordering::SeqCst);
    let _config = match cfg(c, cmd) {
        Ok(v) if v["allowWrite"] == true => v,
        Ok(_) => return outcome(c, cmd, "rejected", "write_permission_revoked"),
        Err(e) if matches!(e.as_str(), "source_removed" | "source_changed") => {
            return outcome(c, cmd, "rejected", "write_permission_revoked")
        }
        Err(_) => return retry(c, cmd, 60000),
    };
    // A readable calendar can still be attached through a read-only connection.
    let (base, token) = admin::switchboard(c);
    let reference =
        percent_encoding::utf8_percent_encode(&cmd.connection, percent_encoding::NON_ALPHANUMERIC);
    let description = contracts::request_at(
        &base,
        &token,
        reqwest::Method::GET,
        &format!("/api/connections/{reference}/contracts/v1"),
        None,
    )
    .await;
    if !can_work(c, generation, &cmd.connection) {
        return Ok(());
    }
    match description {
        Ok(v) => {
            let Some(ops) = v["operations"].as_array() else {
                return retry(c, cmd, 60000);
            };
            if !ops
                .iter()
                .any(|op| op["name"] == cmd.operation && op["readOnly"] == false)
            {
                return outcome(c, cmd, "rejected", "operation_not_available");
            }
        }
        Err(e) => {
            crate::upstream::source_failure(c, &cmd.connection, &e);
            if matches!(e.status.as_u16(), 403 | 404 | 501) {
                return outcome(c, cmd, "rejected", "operation_not_available");
            }
            return retry(c, cmd, 60000);
        }
    }
    // Provider calendar permissions supplement the explicit local opt-in.
    let mut cursor = None;
    let mut tokens = std::collections::HashSet::new();
    let mut writable = None;
    for _ in 0..100 {
        if !can_work(c, generation, &cmd.connection) {
            return Ok(());
        }
        let mut args = json!({});
        if let Some(token) = cursor.take() {
            args["cursor"] = json!(token);
        }
        let result =
            contracts::call(c, &cmd.connection, "calendar.calendars.list", args, None).await;
        if !can_work(c, generation, &cmd.connection) {
            return Ok(());
        }
        let page = match result {
            Ok(v) => v,
            Err((status, _)) if matches!(status.as_u16(), 403 | 404 | 501) => {
                return outcome(c, cmd, "rejected", "calendar_unavailable")
            }
            Err(_) => return retry(c, cmd, 60000),
        };
        let Some(rows) = page["items"].as_array() else {
            return retry(c, cmd, 60000);
        };
        for row in rows {
            if row["id"] == cmd.calendar {
                writable = Some(row["canWrite"] == true);
            }
        }
        if writable.is_some() {
            break;
        }
        if let Some(token) = page["nextCursor"].as_str() {
            if token.len() > 65536 || !tokens.insert(token.to_owned()) {
                return retry(c, cmd, 60000);
            }
            cursor = Some(token.to_owned());
        } else {
            if page["coverage"]["complete"] == true {
                writable = Some(false);
            }
            break;
        }
    }
    match writable {
        Some(true) => {}
        Some(false) => return outcome(c, cmd, "rejected", "calendar_read_only"),
        None => return retry(c, cmd, 60000),
    }
    if !can_work(c, generation, &cmd.connection) {
        return Ok(());
    }
    if cmd.operation != "calendar.events.create" {
        // The opaque version is also sent to the actual conditional provider write.
        let result = contracts::call(
            c,
            &cmd.connection,
            "calendar.events.get",
            json!({"calendarId":cmd.calendar,"id":cmd.args["id"]}),
            None,
        )
        .await;
        if !can_work(c, generation, &cmd.connection) {
            return Ok(());
        }
        let value = match result {
            Ok(v) => v,
            Err((status, _)) if status == axum::http::StatusCode::NOT_FOUND => {
                return outcome(c, cmd, "conflict", "not_found")
            }
            Err((status, _)) if matches!(status.as_u16(), 403 | 501) => {
                return outcome(c, cmd, "rejected", "resource_unavailable")
            }
            Err(_) => return retry(c, cmd, 60000),
        };
        if value["id"] != cmd.args["id"] || value["calendarId"] != cmd.calendar {
            return retry(c, cmd, 60000);
        }
        if value["version"] != cmd.args["version"] {
            transition(
                &c.db,
                &cmd.id,
                "pending",
                "conflict",
                Some(&json!({"status":"rejected","code":"version_changed","remote":value})),
            )?;
            return Ok(());
        }
    }
    let (base, token) = {
        let _configuration = c
            .live
            .configuration
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if generation != c.live.generation.load(Ordering::SeqCst)
            || !crate::live::polling(c)
            || !crate::upstream::can_read(c, &cmd.connection)
        {
            return Ok(());
        }
        if cfg(c, cmd)?["allowWrite"] != true {
            return outcome(c, cmd, "rejected", "write_permission_revoked");
        }
        let settings = admin::switchboard(c);
        if !transition(&c.db, &cmd.id, "pending", "sending", None)? {
            return Ok(());
        }
        settings
    };
    let body = json!({"operation":cmd.operation,"arguments":cmd.args,"idempotencyKey":cmd.id});
    let reference =
        percent_encoding::utf8_percent_encode(&cmd.connection, percent_encoding::NON_ALPHANUMERIC);
    let result = contracts::request_at(
        &base,
        &token,
        reqwest::Method::POST,
        &format!("/api/connections/{reference}/contracts/v1/call"),
        Some(&body),
    )
    .await;
    if let Err(ref e) = result {
        if generation == c.live.generation.load(Ordering::SeqCst) {
            crate::upstream::source_failure(c, &cmd.connection, e);
        }
    }
    let receipt = match result {
        Ok(v)
            if matches!(
                v["status"].as_str(),
                Some("accepted" | "rejected" | "uncertain")
            ) =>
        {
            v
        }
        _ => json!({"status":"uncertain","code":"outcome_unknown"}),
    };
    if receipt["code"] == "authentication_required"
        && generation == c.live.generation.load(Ordering::SeqCst)
    {
        crate::upstream::source_failure(
            c,
            &cmd.connection,
            &contracts::Failure {
                status: axum::http::StatusCode::CONFLICT,
                code: "authentication_required",
                retry_ms: 60000,
            },
        );
    }
    let state = if receipt["status"] == "rejected"
        && matches!(
            receipt["code"].as_str(),
            Some("conflict" | "version_changed")
        ) {
        "conflict"
    } else {
        receipt["status"].as_str().unwrap()
    };
    transition(&c.db, &cmd.id, "sending", state, Some(&receipt))?;
    // An accepted operation awaits a fresh provider read before its overlay disappears.
    Ok(())
}
fn matches(expected: &Value, actual: &Value) -> bool {
    expected.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| {
            if matches!(key.as_str(), "start" | "end") && value["dateTime"].is_string() {
                let date = |v: &Value| {
                    v["dateTime"]
                        .as_str()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|v| v.timestamp_millis())
                };
                let a = date(value);
                a.is_some() && a == date(&actual[key])
            } else {
                actual.get(key) == Some(value)
            }
        })
    })
}
async fn confirm(c: &Config, cmd: &Command) -> Result<()> {
    let generation = c.live.generation.load(Ordering::SeqCst);
    let config = match cfg(c, cmd) {
        Ok(v) => v,
        Err(_) => return retry(c, cmd, 60000),
    };
    let id = cmd.receipt["resourceId"]
        .as_str()
        .or_else(|| cmd.args["id"].as_str());
    let Some(id) = id else {
        return retry(c, cmd, 60000);
    };
    let value = contracts::call(
        c,
        &cmd.connection,
        "calendar.events.get",
        json!({"calendarId":cmd.calendar,"id":id}),
        None,
    )
    .await;
    let _configuration = c
        .live
        .configuration
        .read()
        .unwrap_or_else(|e| e.into_inner());
    if !can_work(c, generation, &cmd.connection) {
        return Ok(());
    }
    match value {
        Err((status, _))
            if status == axum::http::StatusCode::NOT_FOUND
                && cmd.operation == "calendar.events.delete" =>
        {
            calendar::project_one(c, &cmd.source, &config, &json!({"id":id}), true)
                .map_err(|e| e.1)?;
            transition(&c.db, &cmd.id, "accepted", "confirmed", None)?;
        }
        Ok(event) if event["id"] == id && event["calendarId"] == cmd.calendar => {
            calendar::project_one(c, &cmd.source, &config, &event, false).map_err(|e| e.1)?;
            if cmd.operation == "calendar.events.delete" {
                retry(c, cmd, 30000)?;
            } else {
                let version = cmd.receipt["version"].as_str();
                let expected = if cmd.operation == "calendar.events.create" {
                    &cmd.args["event"]
                } else {
                    &cmd.args["changes"]
                };
                let same = version
                    .map(|v| event["version"] == v)
                    .unwrap_or_else(|| matches(expected, &event));
                if same {
                    transition(&c.db, &cmd.id, "accepted", "confirmed", None)?;
                } else if now() - cmd.updated > 60000 {
                    transition(
                        &c.db,
                        &cmd.id,
                        "accepted",
                        "conflict",
                        Some(
                            &json!({"status":"rejected","code":"changed_after_acceptance","acceptedReceipt":cmd.receipt,"remote":event}),
                        ),
                    )?;
                } else {
                    retry(c, cmd, 10000)?;
                }
            }
        }
        Err((status, _))
            if status == axum::http::StatusCode::NOT_FOUND && now() - cmd.updated > 60000 =>
        {
            outcome(c, cmd, "conflict", "deleted_after_acceptance")?;
        }
        _ => retry(c, cmd, 60000)?,
    }
    Ok(())
}
pub fn start(c: Arc<Config>) {
    tokio::spawn(async move {
        // Recovery never repeats a write interrupted after its durable reservation.
        if let Ok(db) = admin::db(&c) {
            let ids = db
                .prepare("SELECT id FROM calendar_commands WHERE state='sending'")
                .and_then(|mut q| {
                    q.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<std::result::Result<Vec<_>, _>>()
                })
                .unwrap_or_default();
            for id in ids {
                let _ = transition(
                    &c.db,
                    &id,
                    "sending",
                    "uncertain",
                    Some(&json!({"status":"uncertain","code":"server_restarted_during_write"})),
                );
            }
            let sources = db
                .prepare("SELECT id,config FROM calendars")
                .and_then(|mut q| {
                    q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                        .collect::<std::result::Result<Vec<_>, _>>()
                })
                .unwrap_or_default();
            for (id, raw) in sources {
                if let Ok(cfg) = serde_json::from_str(&raw) {
                    let _ = calendar::publish_source(&c, &id, &cfg, false);
                }
            }
        }
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            let control = crate::upstream::control_state(&c);
            let network_allowed = !admin::db(&c)
                .is_ok_and(|db| pocket_server::archive::paused(&db))
                && crate::live::polling(&c)
                && !matches!(
                    control["status"].as_str(),
                    Some("auth_required" | "not_configured")
                )
                && control["nextAllowed"].as_i64().unwrap_or(0) <= now();
            let Ok(_lock) = c.calendar_lock.try_lock() else {
                continue;
            };
            let command = (|| -> Result<Option<Command>> {
                let db = admin::db(&c).map_err(|e| e.1)?;
                let mut q=db.prepare("SELECT id,source,connection,calendar,operation,args,state,receipt,updated FROM calendar_commands WHERE state IN ('pending','accepted') AND next_retry<=? ORDER BY CASE state WHEN 'accepted' THEN 0 ELSE 1 END,created").map_err(err)?;
                let rows = q
                    .query_map([now()], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, Option<String>>(7)?,
                            r.get::<_, i64>(8)?,
                        ))
                    })
                    .map_err(err)?;
                for row in rows {
                    let (
                        id,
                        source,
                        connection,
                        calendar,
                        operation,
                        args,
                        state,
                        receipt,
                        updated,
                    ) = row.map_err(err)?;
                    let command = Command {
                        id,
                        source,
                        connection,
                        calendar,
                        operation,
                        args: serde_json::from_str(&args).map_err(err)?,
                        state,
                        receipt: receipt
                            .and_then(|v| serde_json::from_str(&v).ok())
                            .unwrap_or(Value::Null),
                        updated,
                    };
                    let local_invalid = command.state == "pending"
                        && match cfg(&c, &command) {
                            Ok(v) => v["allowWrite"] != true,
                            Err(e) => matches!(e.as_str(), "source_removed" | "source_changed"),
                        };
                    if !local_invalid
                        && (!network_allowed || !crate::upstream::can_read(&c, &command.connection))
                    {
                        continue;
                    }
                    return Ok(Some(command));
                }
                Ok(None)
            })();
            if let Ok(Some(cmd)) = command {
                let result = if cmd.state == "pending" {
                    pending(&c, &cmd).await
                } else {
                    confirm(&c, &cmd).await
                };
                if result.is_err() {
                    let _ = retry(&c, &cmd, 60000);
                }
            }
        }
    });
}
