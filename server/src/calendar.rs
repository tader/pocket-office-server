//! Bounded calendar projections through Switchboard. Provider writes live in calendar_writer.
use crate::{
    admin::{db, error, switchboard},
    Config,
};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use rusqlite::params;
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc};
type Result<T> = std::result::Result<T, (axum::http::StatusCode, String)>;
pub async fn list(State(c): State<Arc<Config>>) -> Result<Json<Value>> {
    let db = db(&c)?;
    let mut s = db
        .prepare("SELECT id,config,last_run,last_error,running FROM calendars ORDER BY rowid")
        .map_err(error)?;
    let entries=s.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"config":serde_json::from_str::<Value>(&r.get::<_,String>(1)?).unwrap_or(Value::Null),"lastRun":r.get::<_,Option<String>>(2)?,"lastError":r.get::<_,Option<String>>(3)?,"running":r.get::<_,bool>(4)?}))).map_err(error)?.collect::<std::result::Result<Vec<_>,_>>().map_err(error)?;
    Ok(Json(json!({"calendars":entries})))
}
pub async fn save(State(c): State<Arc<Config>>, Json(v): Json<Value>) -> Result<Json<Value>> {
    let _configuration = c
        .live
        .configuration
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let id = v["id"].as_str().unwrap_or("");
    let id = if id.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        uuid::Uuid::parse_str(id).map_err(error)?.to_string()
    };
    let cfg = &v["config"];
    if !matches!(
        cfg["provider"].as_str(),
        Some("google" | "outlook" | "contract")
    ) || cfg["connection"]
        .as_str()
        .filter(|s| !s.is_empty())
        .is_none()
        || cfg["calendarId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .is_none()
    {
        return Err(error("Choose a provider, connection and calendar"));
    };
    if cfg.get("allowWrite").is_some_and(|v| !v.is_boolean())
        || cfg["allowWrite"] == true && cfg["contract"] != true
    {
        return Err(error("Writing requires a common-contract calendar"));
    }
    cfg["timezone"]
        .as_str()
        .unwrap_or("Europe/Amsterdam")
        .parse::<chrono_tz::Tz>()
        .map_err(error)?;
    let db = db(&c)?;
    let old: Option<String> = db
        .query_row("SELECT config FROM calendars WHERE id=?", [&id], |r| {
            r.get(0)
        })
        .ok();
    if let Some(old) = old {
        let old: Value = serde_json::from_str(&old).map_err(error)?;
        if old["connection"] != cfg["connection"]
            || old["calendarId"] != cfg["calendarId"]
            || old["provider"] != cfg["provider"]
        {
            return Err(error(
                "Create a new calendar connection to change its identity",
            ));
        }
    }
    db.execute("INSERT INTO calendars(id,config) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET config=excluded.config",params![id,cfg.to_string()]).map_err(error)?;
    publish_source(&c, &id, cfg, false)?;
    crate::upstream::changed(&c);
    Ok(Json(json!({"id":id,"saved":true})))
}
pub fn start(c: Arc<Config>) {
    tokio::spawn(async move {
        if let Ok(db) = db(&c) {
            let _ = db.execute("UPDATE calendars SET running=0", []);
        }
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            if let Ok(db) = db(&c) {
                let _ = db.execute(
                    "DELETE FROM feedback_images WHERE used=0 AND created<unixepoch()-86400",
                    [],
                );
            }

            if !crate::live::polling(&c) {
                continue;
            }
            let ids = if let Ok(db) = db(&c) {
                let mut s = db
                    .prepare("SELECT id,config,last_run FROM calendars")
                    .unwrap();
                s.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .unwrap()
                .filter_map(|r| r.ok())
                .filter_map(|(id, cfg, last)| {
                    let cfg: Value = serde_json::from_str(&cfg).ok()?;
                    let due = last
                        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                        .is_none_or(|last| {
                            Utc::now().signed_duration_since(last).num_seconds() >= 900
                        });
                    (cfg["enabled"] == true && cfg["contract"] != true && due).then_some(id)
                })
                .collect::<Vec<_>>()
            } else {
                vec![]
            };
            for id in ids {
                let _ = execute_auto(
                    &c,
                    &id,
                    c.live.generation.load(std::sync::atomic::Ordering::SeqCst),
                )
                .await;
            }
        }
    });
}
pub async fn run(State(c): State<Arc<Config>>, Path(id): Path<String>) -> Result<Json<Value>> {
    Ok(Json(execute(&c, &id).await?))
}
pub async fn delete(State(c): State<Arc<Config>>, Path(id): Path<String>) -> Result<Json<Value>> {
    let _lock = c
        .calendar_lock
        .try_lock()
        .map_err(|_| error("An import is running; try again after it finishes"))?;
    let db = db(&c)?;
    let _configuration = c
        .live
        .configuration
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let raw: String = db
        .query_row("SELECT config FROM calendars WHERE id=?", [&id], |r| {
            r.get(0)
        })
        .map_err(error)?;
    let mut cfg: Value = serde_json::from_str(&raw).map_err(error)?;
    publish_source(&c, &id, &cfg, true)?;
    cfg["enabled"] = json!(false);
    db.execute(
        "UPDATE calendars SET config=? WHERE id=?",
        params![cfg.to_string(), id],
    )
    .map_err(error)?;
    let mut stmt=db.prepare("SELECT e.id,e.payload,e.revision FROM calendar_links l JOIN entities e ON e.id=l.entity WHERE l.source=? AND e.deleted=0").map_err(error)?;
    let records = stmt
        .query_map([&id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(error)?;
    drop(stmt);
    for (entity, payload, revision) in records {
        pocket_server::exchange(
            &c.db,
            0,
            vec![pocket_server::Change {
                checkpoint_reason: None,
                op_id: uuid::Uuid::new_v4().to_string(),
                entity_id: entity,
                kind: "agenda-item".into(),
                payload: serde_json::from_str(&payload).map_err(error)?,
                base_revision: revision,
                deleted: true,
            }],
        )
        .map_err(error)?;
    }
    db.execute("DELETE FROM calendars WHERE id=?", [&id])
        .map_err(error)?;
    db.execute("DELETE FROM calendar_links WHERE source=?", [&id])
        .map_err(error)?;
    crate::upstream::changed(&c);
    Ok(Json(json!({"deleted":true})))
}
pub(crate) async fn execute(c: &Config, id: &str) -> Result<Value> {
    execute_inner(
        c,
        id,
        Some(ImportGuard {
            revision: c.live.generation.load(std::sync::atomic::Ordering::SeqCst),
            activity: false,
        }),
    )
    .await
}
pub(crate) async fn execute_auto(c: &Config, id: &str, generation: u64) -> Result<Value> {
    execute_inner(
        c,
        id,
        Some(ImportGuard {
            revision: generation,
            activity: true,
        }),
    )
    .await
}
#[derive(Clone, Copy)]
struct ImportGuard {
    revision: u64,
    activity: bool,
}
struct Running {
    path: String,
    id: String,
}
impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(db) = pocket_server::open(&self.path) {
            let _ = db.execute("UPDATE calendars SET running=0 WHERE id=?", [&self.id]);
        }
    }
}
fn current(c: &Config, expected: Option<ImportGuard>, connection: &str) -> Result<()> {
    if expected.is_some_and(|g| {
        g.revision != c.live.generation.load(std::sync::atomic::Ordering::SeqCst)
            || (g.activity
                && (!crate::live::polling(c) || !crate::upstream::can_read(c, connection)))
    }) {
        return Err(error("Import cancelled after activity or source change"));
    }
    Ok(())
}
async fn execute_inner(c: &Config, id: &str, expected: Option<ImportGuard>) -> Result<Value> {
    let _lock = c
        .calendar_lock
        .try_lock()
        .map_err(|_| error("Another calendar import is running"))?;
    let config: String = db(c)?
        .query_row("SELECT config FROM calendars WHERE id=?", [id], |r| {
            r.get(0)
        })
        .map_err(error)?;
    let cfg: Value = serde_json::from_str(&config).map_err(error)?;
    db(c)?
        .execute(
            "UPDATE calendars SET running=1,last_error=NULL WHERE id=?",
            [id],
        )
        .map_err(error)?;
    let _running = Running {
        path: c.db.clone(),
        id: id.into(),
    };
    current(c, expected, cfg["connection"].as_str().unwrap_or(""))?;
    let result = pull(c, id, &cfg, expected).await;
    db(c)?
        .execute(
            "UPDATE calendars SET running=0,last_run=?,last_error=? WHERE id=?",
            params![
                Utc::now().to_rfc3339(),
                result.as_ref().err().map(|e| e.1.clone()),
                id
            ],
        )
        .map_err(error)?;
    result
}
async fn upstream(c: &Config, connection: &str, url: &str) -> Result<Value> {
    let (base, token) = switchboard(c);
    if base.is_empty() || token.is_empty() {
        return Err(error("Configure Switchboard first"));
    };
    let response=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().map_err(error)?.post(format!("{}/api/call",base.trim_end_matches('/'))).bearer_auth(token).json(&json!({"connection":connection,"method":"GET","url":url,"headers":{"Prefer":"outlook.timezone=\"UTC\""}})).timeout(std::time::Duration::from_secs(30)).send().await.map_err(|_|error("Switchboard unavailable"))?;
    if !response.status().is_success() {
        return Err(error(format!("Switchboard returned {}", response.status())));
    };
    let envelope: Value = response
        .json()
        .await
        .map_err(|_| error("Invalid Switchboard response"))?;
    let status = envelope["status"].as_u64().unwrap_or(500);
    if !(200..300).contains(&status) {
        return Err(error(format!("Calendar provider returned {status}. Check connection and read permissions in Switchboard.")));
    };
    serde_json::from_str(
        envelope["body"]
            .as_str()
            .ok_or_else(|| error("Invalid calendar response"))?,
    )
    .map_err(|_| error("Invalid calendar JSON"))
}
fn date_time(v: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v)
        .map(|v| v.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(v, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|v| v.and_utc())
        })
}
fn event_payload(source: &str, provider: &str, event: &Value, tz: chrono_tz::Tz) -> Option<Value> {
    let start = &event["start"];
    let end = &event["end"];
    let all = if provider == "google" {
        start["date"].is_string()
    } else {
        event["isAllDay"] == true
    };
    let s = start["dateTime"].as_str().and_then(date_time);
    let date = if all && start["date"].is_string() {
        start["date"].as_str()?.to_string()
    } else {
        s?.with_timezone(&tz).format("%Y-%m-%d").to_string()
    };
    let time = if all {
        String::new()
    } else {
        s?.with_timezone(&tz).format("%H:%M").to_string()
    };
    let duration = end["dateTime"]
        .as_str()
        .and_then(date_time)
        .zip(s)
        .map(|(e, s)| (e - s).num_minutes().max(0))
        .unwrap_or(0);
    Some(
        json!({"title":if provider=="google"{event["summary"].as_str().unwrap_or("(zonder titel)")}else{event["subject"].as_str().unwrap_or("(zonder titel)")},"date":date,"time":time,"duration":duration,"done":false,"task":false,"external":{"sourceId":source,"eventId":event["id"],"start":start,"end":end,"readOnly":true}}),
    )
}
/// Graph sometimes returns the equivalent OData key syntax in nextLink. Keep every
/// query byte (including opaque cursors), but use the original calendar path so
/// Switchboard's resource boundary recognizes the same calendar. Never rewrite a
/// different calendar/account/host into the configured resource.
fn outlook_next(link: &str, original: &reqwest::Url, calendar: &str) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(link).map_err(|_| error("Invalid Outlook pagination URL"))?;
    if u.scheme() != "https"
        || u.host_str() != Some("graph.microsoft.com")
        || u.port_or_known_default() != Some(443)
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
    {
        return Err(error("Invalid Outlook pagination origin"));
    }
    let path = percent_encoding::percent_decode_str(u.path())
        .decode_utf8()
        .map_err(|_| error("Invalid Outlook pagination path"))?;
    let expected = percent_encoding::percent_decode_str(original.path())
        .decode_utf8()
        .map_err(|_| error("Invalid configured calendar path"))?;
    let alias = format!(
        "/v1.0/me/calendars('{}')/calendarView",
        calendar.replace('\'', "''")
    );
    if u.path() == original.path() {
        return Ok(u);
    }
    if path != expected && path != alias {
        return Err(error(
            "Outlook pagination points outside the configured calendar",
        ));
    }
    let mut normalized = original.clone();
    normalized.set_query(u.query());
    Ok(normalized)
}
async fn pull(c: &Config, id: &str, cfg: &Value, expected: Option<ImportGuard>) -> Result<Value> {
    if cfg["contract"] == true {
        return pull_contract(c, id, cfg, expected).await;
    }
    let provider = cfg["provider"]
        .as_str()
        .ok_or_else(|| error("Missing provider"))?;
    let connection = cfg["connection"]
        .as_str()
        .ok_or_else(|| error("Missing connection"))?;
    let calendar = cfg["calendarId"].as_str().unwrap_or("primary");
    let low = Utc::now() - Duration::days(30);
    let high = Utc::now() + Duration::days(365);
    let mut url = reqwest::Url::parse(if provider == "google" {
        "https://www.googleapis.com/calendar/v3/calendars/"
    } else {
        "https://graph.microsoft.com/v1.0/me/calendars/"
    })
    .unwrap();
    url.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .push(calendar)
        .push(if provider == "google" {
            "events"
        } else {
            "calendarView"
        });
    if provider == "google" {
        url.query_pairs_mut().extend_pairs([
            ("singleEvents", "true"),
            ("showDeleted", "true"),
            ("maxResults", "1000"),
            ("fields", "items(id,summary,start,end,status),nextPageToken"),
            ("timeMin", &low.to_rfc3339()),
            ("timeMax", &high.to_rfc3339()),
        ]);
    } else {
        url.query_pairs_mut().extend_pairs([
            ("startDateTime", low.to_rfc3339().as_str()),
            ("endDateTime", high.to_rfc3339().as_str()),
            ("$top", "250"),
            ("$select", "id,subject,start,end,isAllDay,isCancelled"),
        ]);
    }
    let mut events = Vec::new();
    let mut next = Some(url.clone());
    for _ in 0..20 {
        let Some(current) = next.take() else { break };
        let result = upstream(c, connection, current.as_str()).await?;
        let entries = result[if provider == "google" {
            "items"
        } else {
            "value"
        }]
        .as_array()
        .ok_or_else(|| error("Calendar list missing"))?;
        events.extend(entries.iter().cloned());
        if provider == "google" {
            if let Some(token) = result["nextPageToken"].as_str() {
                let mut u = url.clone();
                u.query_pairs_mut().append_pair("pageToken", token);
                next = Some(u);
            }
        } else if let Some(link) = result["@odata.nextLink"].as_str() {
            next = Some(outlook_next(link, &url, calendar)?)
        }
    }
    if next.is_some() {
        return Err(error(
            "Calendar exceeds import page limit; nothing was changed",
        ));
    }
    apply(c, id, cfg, events, low, high, false, expected)
}
fn apply(
    c: &Config,
    id: &str,
    cfg: &Value,
    events: Vec<Value>,
    low: DateTime<Utc>,
    high: DateTime<Utc>,
    canonical: bool,
    expected: Option<ImportGuard>,
) -> Result<Value> {
    let provider = cfg["provider"].as_str().unwrap_or("contract");
    let tz: chrono_tz::Tz = cfg["timezone"]
        .as_str()
        .unwrap_or("Europe/Amsterdam")
        .parse()
        .map_err(error)?;
    let db = db(c)?;
    let mut seen = HashSet::new();
    let mut changes = 0;
    for event in events {
        let _configuration = c
            .live
            .configuration
            .read()
            .unwrap_or_else(|e| e.into_inner());
        current(c, expected, cfg["connection"].as_str().unwrap_or(""))?;
        let Some(external_id) = event["id"].as_str() else {
            continue;
        };
        seen.insert(external_id.to_string());
        let cancelled = event["status"] == "cancelled" || event["isCancelled"] == true;
        let known: Option<String> = db
            .query_row(
                "SELECT entity FROM calendar_links WHERE source=? AND external_id=?",
                params![id, external_id],
                |r| r.get(0),
            )
            .ok();
        if cancelled && known.is_none() {
            continue;
        };
        let entity = known.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        db.execute(
            "INSERT OR IGNORE INTO calendar_links VALUES(?,?,?)",
            params![id, external_id, entity],
        )
        .map_err(error)?;
        let old: Option<(String, i64, bool)> = db
            .query_row(
                "SELECT payload,revision,deleted FROM entities WHERE id=?",
                [&entity],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let payload = if cancelled {
            old.as_ref().and_then(|v| serde_json::from_str(&v.0).ok())
        } else {
            if canonical {
                contract_payload(id, &event, tz)
            } else {
                event_payload(id, provider, &event, tz)
            }
        };
        let Some(payload) = payload else { continue };
        if old
            .as_ref()
            .is_some_and(|v| v.0 == payload.to_string() && v.2 == cancelled)
        {
            continue;
        };
        pocket_server::exchange(
            &c.db,
            0,
            vec![pocket_server::Change {
                checkpoint_reason: None,
                op_id: uuid::Uuid::new_v4().to_string(),
                entity_id: entity,
                base_revision: old.map(|v| v.1).unwrap_or(0),
                kind: "agenda-item".into(),
                payload,
                deleted: cancelled,
            }],
        )
        .map_err(error)?;
        changes += 1;
    }
    // Missing entries are removed only after a complete, successful bounded-window enumeration.
    let mut stmt=db.prepare("SELECT l.external_id,e.id,e.payload,e.revision FROM calendar_links l JOIN entities e ON e.id=l.entity WHERE l.source=? AND e.deleted=0").map_err(error)?;
    let old = stmt
        .query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(error)?;
    drop(stmt);
    for (external, entity, payload, rev) in old {
        let _configuration = c
            .live
            .configuration
            .read()
            .unwrap_or_else(|e| e.into_inner());
        current(c, expected, cfg["connection"].as_str().unwrap_or(""))?;
        let p: Value = serde_json::from_str(&payload).map_err(error)?;
        let date = p["date"].as_str().unwrap_or("");
        if !seen.contains(&external)
            && date
                >= low
                    .with_timezone(&tz)
                    .format("%Y-%m-%d")
                    .to_string()
                    .as_str()
            && date
                <= high
                    .with_timezone(&tz)
                    .format("%Y-%m-%d")
                    .to_string()
                    .as_str()
        {
            pocket_server::exchange(
                &c.db,
                0,
                vec![pocket_server::Change {
                    checkpoint_reason: None,
                    op_id: uuid::Uuid::new_v4().to_string(),
                    entity_id: entity,
                    base_revision: rev,
                    kind: "agenda-item".into(),
                    payload: p,
                    deleted: true,
                }],
            )
            .map_err(error)?;
            changes += 1;
        }
    }
    Ok(json!({"changed":changes,"readOnly":true,"windowDays":{"past":30,"future":365}}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outlook_pagination_preserves_cursor_and_calendar_boundary() {
        let calendar = "a+b/='c";
        let mut original =
            reqwest::Url::parse("https://graph.microsoft.com/v1.0/me/calendars/").unwrap();
        original
            .path_segments_mut()
            .unwrap()
            .pop_if_empty()
            .push(calendar)
            .push("calendarView");
        let query =
            "$skiptoken=opaque%2B%2F%3D%26%2520&$top=250&startDateTime=2026-11-03T00%3A00%3A00Z";
        let mut alias = reqwest::Url::parse("https://graph.microsoft.com/v1.0/me/").unwrap();
        alias
            .path_segments_mut()
            .unwrap()
            .pop_if_empty()
            .push(&format!("calendars('{}')", calendar.replace('\'', "''")))
            .push("calendarView");
        alias.set_query(Some(query));
        let normalized = outlook_next(alias.as_str(), &original, calendar).unwrap();
        assert_eq!(normalized.path(), original.path());
        assert_eq!(normalized.query(), Some(query));
        assert_eq!(
            outlook_next(normalized.as_str(), &original, calendar).unwrap(),
            normalized
        );
        for url in [
            "http://graph.microsoft.com/v1.0/me/calendarView",
            "https://graph.microsoft.com:444/v1.0/me/calendarView",
            "https://example.invalid/v1.0/me/calendarView",
            "https://graph.microsoft.com/v1.0/me/calendars('other')/calendarView",
            "https://graph.microsoft.com/v1.0/users/other/calendarView",
            "https://user@graph.microsoft.com/v1.0/me/calendarView",
        ] {
            assert!(outlook_next(url, &original, calendar).is_err(), "{url}");
        }
    }
    #[test]
    fn mapping() {
        let tz = "Europe/Amsterdam".parse().unwrap();
        let p=event_payload("a","google",&json!({"id":"e","summary":"Meeting","start":{"dateTime":"2026-01-12T09:00:00Z"},"end":{"dateTime":"2026-01-12T10:00:00Z"}}),tz).unwrap();
        assert_eq!(p["time"], "10:00");
        assert_eq!(p["duration"], 60);
        let p = event_payload(
            "a",
            "google",
            &json!({"id":"e","start":{"date":"2026-01-12"},"end":{"date":"2026-01-13"}}),
            tz,
        )
        .unwrap();
        assert_eq!(p["date"], "2026-01-12");
        assert_eq!(p["time"], "");
    }
}

#[derive(serde::Deserialize)]
pub struct Discovery {
    provider: String,
}
pub async fn discover(
    State(c): State<Arc<Config>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<Discovery>,
) -> Result<Json<Value>> {
    let google = q.provider == "google";
    if !google && q.provider != "outlook" {
        return Err(error("Invalid provider"));
    }
    let initial = if google {
        "https://www.googleapis.com/calendar/v3/users/me/calendarList?maxResults=250&showHidden=true"
    } else {
        "https://graph.microsoft.com/v1.0/me/calendars?$top=100"
    };
    let original = reqwest::Url::parse(initial).map_err(error)?;
    let mut url = original.clone();
    let mut out = vec![];
    for _ in 0..20 {
        let v = upstream(&c, &id, url.as_str()).await?;
        let rows = v[if google { "items" } else { "value" }]
            .as_array()
            .ok_or_else(|| error("Invalid calendar list"))?;
        for r in rows {
            out.push(json!({"id":r["id"],"name":if google{r["summary"].clone()}else{r["name"].clone()},"primary":r["primary"]==true||r["isDefaultCalendar"]==true,"timeZone":r["timeZone"]}));
        }
        if google {
            if let Some(token) = v["nextPageToken"].as_str() {
                url = original.clone();
                url.query_pairs_mut().append_pair("pageToken", token);
            } else {
                return Ok(Json(json!({"calendars":out})));
            }
        } else if let Some(link) = v["@odata.nextLink"].as_str() {
            let next = reqwest::Url::parse(link).map_err(error)?;
            if next.origin() != original.origin()
                || next.path() != original.path()
                || !next.username().is_empty()
                || next.password().is_some()
                || next.fragment().is_some()
            {
                return Err(error("Invalid calendar pagination"));
            }
            url = next;
        } else {
            return Ok(Json(json!({"calendars":out})));
        }
    }
    Err(error("Too many calendar pages"))
}

pub(crate) fn contract_payload(source: &str, event: &Value, tz: chrono_tz::Tz) -> Option<Value> {
    let start = &event["start"];
    let end = &event["end"];
    let all = start["date"].is_string();
    let time = start["dateTime"].as_str().and_then(date_time);
    let date = if all {
        start["date"]
            .as_str()?
            .parse::<chrono::NaiveDate>()
            .ok()?
            .to_string()
    } else {
        time?.with_timezone(&tz).format("%Y-%m-%d").to_string()
    };
    let clock = if all {
        String::new()
    } else {
        time?.with_timezone(&tz).format("%H:%M").to_string()
    };
    let duration = end["dateTime"]
        .as_str()
        .and_then(date_time)
        .zip(time)
        .map(|(e, s)| (e - s).num_minutes().max(0))
        .unwrap_or(0);
    Some(
        json!({"title":event["title"].as_str()?,"date":date,"time":clock,"duration":duration,"done":false,"task":false,"external":{"sourceId":source,"eventId":event["id"],"calendarId":event["calendarId"],"version":event["version"],"start":start,"end":end,"description":event["description"],"location":event["location"],"readOnly":true}}),
    )
}
async fn pull_contract(
    c: &Config,
    id: &str,
    cfg: &Value,
    expected: Option<ImportGuard>,
) -> Result<Value> {
    let connection = cfg["connection"]
        .as_str()
        .ok_or_else(|| error("Missing connection"))?;
    let calendar = cfg["calendarId"]
        .as_str()
        .ok_or_else(|| error("Missing calendar"))?;
    let tz: chrono_tz::Tz = cfg["timezone"]
        .as_str()
        .unwrap_or("Europe/Amsterdam")
        .parse()
        .map_err(error)?;
    let low = Utc::now() - Duration::days(30);
    let high = Utc::now() + Duration::days(365);
    let mut cursor = None;
    let mut seen = HashSet::new();
    let mut events = Vec::new();
    for _ in 0..100 {
        let mut args = json!({"calendarId":calendar,"timeMin":low.to_rfc3339(),"timeMax":high.to_rfc3339(),"limit":100});
        if let Some(token) = cursor.take() {
            args["cursor"] = json!(token);
        }
        let result =
            crate::contracts::call(c, connection, "calendar.events.list", args, None).await?;
        let entries = result["items"]
            .as_array()
            .ok_or_else(|| error("Invalid calendar page"))?;
        for event in entries {
            if event["calendarId"] != calendar
                || event["id"].as_str().is_none_or(|v| v.is_empty())
                || contract_payload(id, event, tz).is_none()
            {
                return Err(error("Invalid calendar projection; nothing was changed"));
            }
        }
        events.extend(entries.iter().cloned());
        if let Some(next) = result["nextCursor"].as_str() {
            if next.len() > 65536 || !seen.insert(next.to_string()) {
                return Err(error("Invalid calendar continuation"));
            }
            cursor = Some(next.to_string());
        } else {
            if result["coverage"]["complete"] != true {
                return Err(error(
                    "Calendar snapshot is incomplete; nothing was changed",
                ));
            }
            return apply(c, id, cfg, events, low, high, true, expected);
        }
    }
    Err(error("Calendar exceeds page limit; nothing was changed"))
}

pub(crate) fn publish_source(c: &Config, id: &str, cfg: &Value, deleted: bool) -> Result<()> {
    let entity = format!("calendar-source:{id}");
    let db = db(c)?;
    let payload = json!({"sourceId":id,"label":cfg["label"],"timezone":cfg["timezone"],"canWrite":cfg["contract"]==true&&cfg["allowWrite"]==true});
    let old: Option<(String, i64, bool)> = db
        .query_row(
            "SELECT payload,revision,deleted FROM entities WHERE id=?",
            [&entity],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    if old
        .as_ref()
        .is_some_and(|v| v.0 == payload.to_string() && v.2 == deleted)
    {
        return Ok(());
    }
    pocket_server::exchange(
        &c.db,
        0,
        vec![pocket_server::Change {
            checkpoint_reason: None,
            op_id: uuid::Uuid::new_v4().to_string(),
            entity_id: entity,
            base_revision: old.map(|v| v.1).unwrap_or(0),
            kind: "calendar-source".into(),
            payload,
            deleted,
        }],
    )
    .map_err(error)?;
    Ok(())
}
/// Project one confirmed upstream resource without treating it as a complete window.
pub(crate) fn project_one(
    c: &Config,
    source: &str,
    cfg: &Value,
    event: &Value,
    deleted: bool,
) -> Result<()> {
    let external = event["id"]
        .as_str()
        .ok_or_else(|| error("Missing upstream identity"))?;
    let db = db(c)?;
    let entity: Option<String> = db
        .query_row(
            "SELECT entity FROM calendar_links WHERE source=? AND external_id=?",
            params![source, external],
            |r| r.get(0),
        )
        .ok();
    if deleted && entity.is_none() {
        return Ok(());
    }
    let entity = entity.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let old: Option<(String, i64, bool)> = db
        .query_row(
            "SELECT payload,revision,deleted FROM entities WHERE id=?",
            [&entity],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let payload = if deleted {
        old.as_ref()
            .and_then(|v| serde_json::from_str(&v.0).ok())
            .ok_or_else(|| error("Missing projection"))?
    } else {
        if event["calendarId"] != cfg["calendarId"] {
            return Err(error("Upstream calendar mismatch"));
        }
        contract_payload(
            source,
            event,
            cfg["timezone"]
                .as_str()
                .unwrap_or("Europe/Amsterdam")
                .parse()
                .map_err(error)?,
        )
        .ok_or_else(|| error("Invalid calendar projection"))?
    };
    db.execute(
        "INSERT OR IGNORE INTO calendar_links VALUES(?,?,?)",
        params![source, external, entity],
    )
    .map_err(error)?;
    if old
        .as_ref()
        .is_some_and(|v| v.0 == payload.to_string() && v.2 == deleted)
    {
        return Ok(());
    }
    let result = pocket_server::exchange(
        &c.db,
        0,
        vec![pocket_server::Change {
            checkpoint_reason: None,
            op_id: uuid::Uuid::new_v4().to_string(),
            entity_id: entity,
            base_revision: old.map(|v| v.1).unwrap_or(0),
            kind: "agenda-item".into(),
            payload,
            deleted,
        }],
    )
    .map_err(error)?;
    if result["receipts"][0]["status"] != "accepted" {
        return Err(error("Projection changed concurrently"));
    }
    Ok(())
}
