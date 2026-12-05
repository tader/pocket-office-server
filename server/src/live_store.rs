//! Durable metadata feed and bounded foreground activity. No document/message bodies.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS live_refresh(connection TEXT PRIMARY KEY,requested INTEGER NOT NULL,pending INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS live_clients(id TEXT PRIMARY KEY,active_until INTEGER NOT NULL,poll_until INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS live_events(seq INTEGER PRIMARY KEY AUTOINCREMENT,source TEXT UNIQUE,payload TEXT NOT NULL,created INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS live_retention(id INTEGER PRIMARY KEY CHECK(id=1),through_seq INTEGER NOT NULL);INSERT OR IGNORE INTO live_retention VALUES(1,0);CREATE TABLE IF NOT EXISTS upstream_live(id INTEGER PRIMARY KEY CHECK(id=1),binding TEXT NOT NULL,subscription TEXT NOT NULL,cursor TEXT NOT NULL);CREATE TABLE IF NOT EXISTS upstream_dirty(connection TEXT PRIMARY KEY,updated INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS upstream_sources(connection TEXT PRIMARY KEY,status TEXT NOT NULL,next_retry INTEGER NOT NULL DEFAULT 0);CREATE TABLE IF NOT EXISTS upstream_control(binding TEXT PRIMARY KEY,status TEXT NOT NULL,next_retry INTEGER NOT NULL DEFAULT 0);";
pub struct Store {
    pub db: Connection,
}
fn err(e: impl ToString) -> String {
    e.to_string()
}
/// Called inside the same transaction as an office change.
pub fn office(db: &Connection) -> Result<(), String> {
    append(
        db,
        None,
        &json!({"type":"invalidated","resource":"office"}),
        chrono::Utc::now().timestamp_millis(),
    )
    .map(|_| ())
}
/// Called inside the transaction that creates or renames a conversation.
pub fn chat(db: &Connection) -> Result<(), String> {
    append(
        db,
        None,
        &json!({"type":"invalidated","resource":"chat"}),
        chrono::Utc::now().timestamp_millis(),
    )
    .map(|_| ())
}
fn append(
    db: &Connection,
    source: Option<&str>,
    payload: &Value,
    now: i64,
) -> Result<bool, String> {
    if !matches!(
        payload["type"].as_str(),
        Some("invalidated" | "resync.required")
    ) || !matches!(
        payload["resource"].as_str(),
        Some("office" | "agenda" | "chat" | "email" | "source")
    ) || payload.as_object().is_none_or(|p| {
        p.keys()
            .any(|k| !matches!(k.as_str(), "type" | "resource" | "connection"))
    }) {
        return Err("invalid change metadata".into());
    }
    if payload
        .get("connection")
        .is_some_and(|v| v.as_str().is_none_or(|s| s.is_empty() || s.len() > 2048))
    {
        return Err("invalid connection identity".into());
    }
    db.execute(
        "INSERT OR IGNORE INTO live_events(source,payload,created) VALUES(?,?,?)",
        params![source, payload.to_string(), now],
    )
    .map(|n| n > 0)
    .map_err(err)
}
impl Store {
    pub fn open(path: &str) -> Result<Self, String> {
        Ok(Self {
            db: crate::open(path)?,
        })
    }
    pub fn activity(&mut self, id: &str, active: bool, now: i64) -> Result<Value, String> {
        uuid::Uuid::parse_str(id).map_err(|_| "Invalid client identity")?;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        let previous: Option<(i64, i64)> = tx
            .query_row(
                "SELECT active_until,poll_until FROM live_clients WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(err)?;
        let (until, poll) = if active {
            (now + 90000, now + 990000)
        } else {
            (0, previous.map(|(_, p)| p.min(now + 900000)).unwrap_or(0))
        };
        tx.execute(
            "DELETE FROM live_clients WHERE poll_until<?",
            [now - 86400000],
        )
        .map_err(err)?;
        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM live_clients", [], |r| r.get(0))
            .map_err(err)?;
        if count >= 1024 && previous.is_none() {
            return Err("Too many activity clients".into());
        }
        tx.execute("INSERT INTO live_clients VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET active_until=excluded.active_until,poll_until=excluded.poll_until",params![id,until,poll]).map_err(err)?;
        tx.commit().map_err(err)?;
        self.activity_state(now)
    }
    pub fn activity_state(&self, now: i64) -> Result<Value, String> {
        let (active,poll):(i64,i64)=self.db.query_row("SELECT COALESCE(MAX(active_until),0),COALESCE(MAX(poll_until),0) FROM live_clients",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(err)?;
        Ok(json!({"active":active>now,"polling":poll>now,"activeUntil":active,"pollUntil":poll}))
    }
    pub fn clear_activity(&self) -> Result<(), String> {
        self.db
            .execute("UPDATE live_clients SET active_until=0,poll_until=0", [])
            .map(|_| ())
            .map_err(err)
    }
    pub fn cursor(&self) -> Result<i64, String> {
        self.db.query_row("SELECT COALESCE(MAX(seq),(SELECT through_seq FROM live_retention WHERE id=1)) FROM live_events",[],|r|r.get(0)).map_err(err)
    }
    pub fn events(&self, cursor: i64) -> Result<Value, String> {
        // Retention checks and the page must see one snapshot, even if pruning
        // commits concurrently on another connection in WAL mode.
        let _snapshot = self.db.unchecked_transaction().map_err(err)?;
        let low: i64 = self
            .db
            .query_row(
                "SELECT through_seq FROM live_retention WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(err)?;
        if cursor < low || cursor > self.cursor()? {
            return Err("invalid_cursor".into());
        }
        let mut q = self
            .db
            .prepare("SELECT seq,payload FROM live_events WHERE seq>? ORDER BY seq LIMIT 100")
            .map_err(err)?;
        let rows = q
            .query_map([cursor], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        let next = rows.last().map(|r| r.0).unwrap_or(cursor);
        let changes = rows
            .into_iter()
            .map(|(seq, p)| {
                serde_json::from_str::<Value>(&p).map(|mut p| {
                    p["cursor"] = json!(seq);
                    p
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        Ok(json!({"cursor":next,"changes":changes,"hasMore":next<self.cursor()?}))
    }
    pub fn prune(&mut self, now: i64) -> Result<(), String> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        let count: i64 = tx
            .query_row("SELECT COALESCE(MAX(seq),0) FROM live_events", [], |r| {
                r.get(0)
            })
            .map_err(err)?;
        let cutoff: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq),0) FROM live_events WHERE created<? OR seq<=?",
                params![now - 7 * 86400000, count - 100000],
                |r| r.get(0),
            )
            .map_err(err)?;
        let bytes_cutoff: i64 = tx.query_row("SELECT COALESCE(MAX(seq),0) FROM (SELECT seq,SUM(length(CAST(payload AS BLOB))) OVER (ORDER BY seq DESC) AS bytes FROM live_events) WHERE bytes>134217728", [], |r| r.get(0)).map_err(err)?;
        let cutoff = cutoff.max(bytes_cutoff);
        tx.execute(
            "UPDATE live_retention SET through_seq=MAX(through_seq,?) WHERE id=1",
            [cutoff],
        )
        .map_err(err)?;
        tx.execute("DELETE FROM live_events WHERE seq<=?", [cutoff])
            .map_err(err)?;
        tx.commit().map_err(err)
    }
    pub fn invalidate(
        &self,
        resource: &str,
        connection: Option<&str>,
        resync: bool,
    ) -> Result<(), String> {
        let mut v =
            json!({"type":if resync {"resync.required"}else{"invalidated"},"resource":resource});
        if let Some(c) = connection {
            v["connection"] = json!(c);
        }
        append(&self.db, None, &v, chrono::Utc::now().timestamp_millis()).map(|_| ())
    }
    pub fn subscription(&self, binding: &str) -> Result<Option<(String, String)>, String> {
        self.db
            .query_row(
                "SELECT subscription,cursor FROM upstream_live WHERE id=1 AND binding=?",
                [binding],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(err)
    }
    pub fn bind(&self, binding: &str, id: &str, cursor: &str) -> Result<(), String> {
        self.db.execute("INSERT INTO upstream_live VALUES(1,?,?,?) ON CONFLICT(id) DO UPDATE SET binding=excluded.binding,subscription=excluded.subscription,cursor=excluded.cursor",params![binding,id,cursor]).map(|_|()).map_err(err)
    }
    pub fn receive(
        &mut self,
        binding: &str,
        subscription: &str,
        cursor: &str,
        connection: Option<&str>,
        category: Option<&str>,
        now: i64,
    ) -> Result<bool, String> {
        self.receive_typed(
            binding,
            subscription,
            cursor,
            connection,
            category,
            false,
            now,
        )
    }
    pub fn receive_typed(
        &mut self,
        binding: &str,
        subscription: &str,
        cursor: &str,
        connection: Option<&str>,
        category: Option<&str>,
        resync: bool,
        now: i64,
    ) -> Result<bool, String> {
        let incoming: i64 = cursor.parse().map_err(|_| "invalid upstream cursor")?;
        if incoming < 0 || subscription.len() > 256 {
            return Err("invalid upstream cursor".into());
        }
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        let current:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM upstream_live WHERE id=1 AND binding=? AND subscription=?)",params![binding,subscription],|r|r.get(0)).map_err(err)?;
        if !current {
            return Err("stale upstream subscription".into());
        }
        let previous: String = tx
            .query_row("SELECT cursor FROM upstream_live WHERE id=1", [], |r| {
                r.get(0)
            })
            .map_err(err)?;
        if incoming < previous.parse::<i64>().map_err(err)? {
            return Ok(false);
        }
        let mut changed = false;
        if let Some(category) = category {
            let resource = match category {
                "calendar" => "agenda",
                "messaging" => "chat",
                "email" => "email",
                _ => return Err("invalid category".into()),
            };
            let mut metadata = json!({"type":if resync {"resync.required"}else{"invalidated"},"resource":resource});
            if let Some(c) = connection {
                metadata["connection"] = json!(c);
            }
            changed = append(
                &tx,
                Some(&format!("{subscription}:{cursor}")),
                &metadata,
                now,
            )?;
            if changed && category == "calendar" {
                if let Some(c) = connection {
                    tx.execute("INSERT INTO upstream_dirty VALUES(?,?) ON CONFLICT(connection) DO UPDATE SET updated=MAX(upstream_dirty.updated+1,excluded.updated)", params![c,now]).map_err(err)?;
                }
            }
        }
        tx.execute("UPDATE upstream_live SET cursor=? WHERE id=1", [cursor])
            .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(changed)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn store() -> Store {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        Store { db }
    }
    #[test]
    fn concurrent_activity_receive_and_refresh_keep_the_feed_connected() {
        let path = std::env::temp_dir().join(format!("live-race-{}.sqlite", uuid::Uuid::new_v4()));
        let path = path.to_str().unwrap().to_owned();
        Store::open(&path)
            .unwrap()
            .bind("binding", "subscription", "0")
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let threads: Vec<_> = (0..3)
            .map(|worker| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let mut s = Store::open(&path).unwrap();
                    let client = uuid::Uuid::new_v4().to_string();
                    barrier.wait();
                    for i in 1..=100 {
                        match worker {
                            0 => {
                                s.receive_typed(
                                    "binding",
                                    "subscription",
                                    &i.to_string(),
                                    Some("a"),
                                    Some("messaging"),
                                    false,
                                    i,
                                )
                                .unwrap();
                            }
                            1 => {
                                s.activity(&client, i % 2 == 0, i).unwrap();
                            }
                            _ => {
                                s.invalidate("chat", Some("a"), false).unwrap();
                            }
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let s = Store::open(&path).unwrap();
        let count: i64 =
            s.db.query_row("SELECT COUNT(*) FROM live_events", [], |r| r.get(0))
                .unwrap();
        assert_eq!(count, 200);
        let cursor: String =
            s.db.query_row("SELECT cursor FROM upstream_live", [], |r| r.get(0))
                .unwrap();
        assert_eq!(cursor, "100");
        drop(s);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn foreground_leases_expire_and_inactive_never_extend_grace() {
        let mut s = store();
        let a = uuid::Uuid::new_v4().to_string();
        let b = uuid::Uuid::new_v4().to_string();
        assert_eq!(s.activity(&a, false, 1000).unwrap()["polling"], false);
        s.activity(&a, true, 1000).unwrap();
        assert_eq!(s.activity_state(91001).unwrap()["active"], false);
        assert_eq!(s.activity_state(991001).unwrap()["polling"], false);
        s.activity(&a, false, 2000).unwrap();
        let until = s.activity_state(3000).unwrap()["pollUntil"].clone();
        s.activity(&a, false, 4000).unwrap();
        assert_eq!(s.activity_state(4000).unwrap()["pollUntil"], until);
        s.activity(&b, true, 5000).unwrap();
        s.activity(&a, false, 6000).unwrap();
        assert_eq!(s.activity_state(6000).unwrap()["active"], true);
        s.clear_activity().unwrap();
        assert_eq!(s.activity_state(6000).unwrap()["polling"], false);
    }
    #[test]
    fn upstream_cursor_and_metadata_commit_together_and_retries_deduplicate() {
        let mut s = store();
        s.bind("binding", "sub", "0").unwrap();
        assert!(s
            .receive("binding", "sub", "1", Some("c"), Some("calendar"), 1)
            .unwrap());
        assert!(!s
            .receive("binding", "sub", "1", Some("c"), Some("calendar"), 1)
            .unwrap());
        assert!(s
            .receive("binding", "sub", "2", Some("c"), Some("invalid"), 2)
            .is_err());
        assert_eq!(s.subscription("binding").unwrap().unwrap().1, "1");
        assert_eq!(s.events(0).unwrap()["changes"].as_array().unwrap().len(), 1);
        assert!(s.receive("other", "sub", "3", None, None, 3).is_err());
        s.receive("binding", "sub", "2", Some("c"), Some("calendar"), 1)
            .unwrap();
        let generation: i64 =
            s.db.query_row(
                "SELECT updated FROM upstream_dirty WHERE connection='c'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(generation, 2);
        assert!(!s
            .receive("binding", "sub", "1", Some("c"), Some("calendar"), 2)
            .unwrap());
        assert_eq!(s.subscription("binding").unwrap().unwrap().1, "2");
    }
    #[test]
    fn replay_gaps_and_future_cursors_require_resync() {
        let mut s = store();
        append(
            &s.db,
            None,
            &json!({"type":"invalidated","resource":"office"}),
            1,
        )
        .unwrap();
        assert_eq!(s.events(0).unwrap()["cursor"], 1);
        assert!(s.events(2).is_err());
        s.prune(8 * 86400000).unwrap();
        assert!(s.events(0).is_err());
        assert_eq!(s.events(1).unwrap()["changes"], json!([]));
        assert_eq!(s.cursor().unwrap(), 1);
    }
    #[test]
    fn metadata_cannot_store_bodies() {
        let s = store();
        assert!(append(
            &s.db,
            None,
            &json!({"type":"invalidated","resource":"chat","text":"private"}),
            1
        )
        .is_err());
        assert_eq!(s.cursor().unwrap(), 0);
        assert!(append(
            &s.db,
            None,
            &json!({"type":"invalidated","resource":"chat","connection":{"text":"private"}}),
            1
        )
        .is_err());
    }
}
