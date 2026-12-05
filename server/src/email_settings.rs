//! Email account preferences, keyed only by the stable Switchboard connection id.
//! A display name is presentation only: bindings, folders, drafts, outbox receipts and
//! caches all keep using the connection id, so a rename never moves any state.
//! New connections are off until enabled (the same opt-in default as Agenda calendars);
//! accounts the server already read before this table existed are migrated as enabled.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
type Result<T> = std::result::Result<T, String>;
pub const SCHEMA:&str="CREATE TABLE IF NOT EXISTS email_account_settings(id TEXT PRIMARY KEY,enabled INTEGER NOT NULL,display_name TEXT NOT NULL DEFAULT '',position INTEGER);CREATE TABLE IF NOT EXISTS email_settings_state(id INTEGER PRIMARY KEY CHECK(id=1),revision INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS email_settings_operations(id TEXT PRIMARY KEY,input TEXT NOT NULL,result TEXT NOT NULL);";
pub const MAX_NAME: usize = 64;
/// Prefix of the stale-revision error; the HTTP layer maps it to 409.
pub const STALE: &str = "Email-instellingen gewijzigd";
fn err(e: impl ToString) -> String {
    e.to_string()
}
/// One-time migration: every account read before settings existed stays visible.
/// Also re-run after restoring a snapshot that predates these tables.
pub fn migrate(c: &Connection) -> Result<()> {
    c.execute("INSERT OR IGNORE INTO email_account_settings(id,enabled,display_name,position) SELECT id,1,'',NULL FROM email_accounts WHERE NOT EXISTS(SELECT 1 FROM email_settings_state)",[]).map_err(err)?;
    c.execute("INSERT OR IGNORE INTO email_settings_state VALUES(1,0)", [])
        .map_err(err)?;
    Ok(())
}
pub fn init(c: &Connection) -> Result<()> {
    c.execute_batch(SCHEMA).map_err(err)?;
    let ready: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM email_settings_state)",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    if !ready {
        c.execute_batch("BEGIN IMMEDIATE").map_err(err)?;
        let result = migrate(c);
        c.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })
            .map_err(err)?;
        result?;
    }
    Ok(())
}
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    pub id: String,
    pub enabled: bool,
    pub display_name: String,
    pub position: Option<i64>,
}
impl Setting {
    fn json(&self) -> Value {
        json!({"id":self.id,"enabled":self.enabled,"displayName":self.display_name,"position":self.position})
    }
}
pub fn all(c: &Connection) -> Result<Vec<Setting>> {
    let mut q = c
        .prepare("SELECT id,enabled,display_name,position FROM email_account_settings ORDER BY id")
        .map_err(err)?;
    let rows = q
        .query_map([], |r| {
            Ok(Setting {
                id: r.get(0)?,
                enabled: r.get(1)?,
                display_name: r.get(2)?,
                position: r.get(3)?,
            })
        })
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}
pub fn revision(c: &Connection) -> Result<i64> {
    c.query_row("SELECT revision FROM email_settings_state WHERE id=1", [], |r| r.get(0))
        .map_err(err)
}
pub fn read(c: &Connection) -> Result<Value> {
    Ok(json!({"revision":revision(c)?,"accounts":all(c)?.iter().map(Setting::json).collect::<Vec<_>>()}))
}
/// Unknown connections are disabled (opt-in, like calendars).
pub fn enabled(c: &Connection, id: &str) -> Result<bool> {
    Ok(c
        .query_row(
            "SELECT enabled FROM email_account_settings WHERE id=?",
            [id],
            |r| r.get::<_, bool>(0),
        )
        .optional()
        .map_err(err)?
        .unwrap_or(false))
}
/// Trimmed, single-line, at most [MAX_NAME] characters; empty means "use the connection name".
pub fn clean_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.chars().count() > MAX_NAME {
        return Err(format!("Naam is te lang (maximaal {MAX_NAME} tekens)"));
    }
    if name.chars().any(char::is_control) {
        return Err("Naam mag geen regeleinden of stuurtekens bevatten".into());
    }
    Ok(name.to_owned())
}
fn parse(entry: &Value) -> Result<Setting> {
    let id = entry["id"].as_str().unwrap_or("");
    if id.is_empty() || id.len() > 2048 {
        return Err("Ongeldige account-ID".into());
    }
    let enabled = entry["enabled"]
        .as_bool()
        .ok_or("Kies of het account synchroniseert")?;
    let display_name = match &entry["displayName"] {
        Value::Null => String::new(),
        Value::String(s) => clean_name(s)?,
        _ => return Err("Ongeldige naam".into()),
    };
    let position = match &entry["position"] {
        Value::Null => None,
        v => Some(
            v.as_i64()
                .filter(|n| (0..=9999).contains(n))
                .ok_or("Ongeldige volgorde")?,
        ),
    };
    Ok(Setting {
        id: id.to_owned(),
        enabled,
        display_name,
        position,
    })
}
/// Upserts the given accounts (others stay as they are) under an expected revision and
/// an idempotent operation id, like the feedback planning. Returns
/// `{revision,accounts,enabledChanged}`; `enabledChanged` tells the caller to rebind polling.
pub fn save(path: &str, input: &Value) -> Result<Value> {
    let op = input["opId"].as_str().ok_or("Missing operation identity")?;
    uuid::Uuid::parse_str(op).map_err(err)?;
    let expected = input["revision"]
        .as_i64()
        .filter(|v| *v >= 0)
        .ok_or("Missing settings revision")?;
    let empty = vec![];
    let entries = match input.get("accounts") {
        Some(value) => value.as_array().ok_or("Invalid accounts")?,
        None => &empty,
    };
    let removed = match input.get("remove") {
        Some(value) => value.as_array().ok_or("Invalid removed accounts")?,
        None => &empty,
    };
    let removed = removed.iter().map(|v| v.as_str().filter(|s| !s.is_empty() && s.len() <= 2048).ok_or("Ongeldige account-ID")).collect::<std::result::Result<HashSet<_>, _>>()?;
    if entries.len() + removed.len() > 200 {
        return Err("Te veel accounts".into());
    }
    let parsed = entries.iter().map(parse).collect::<Result<Vec<_>>>()?;
    let mut seen = HashSet::new();
    if parsed.iter().any(|s| !seen.insert(s.id.clone())) {
        return Err("Account staat dubbel in de lijst".into());
    }
    if parsed.iter().any(|s| removed.contains(s.id.as_str())) {
        return Err("Account kan niet tegelijk worden bewaard en verwijderd".into());
    }
    let mut c = crate::open(path)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)?;
    if let Some((old, result)) = tx
        .query_row(
            "SELECT input,result FROM email_settings_operations WHERE id=?",
            [op],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(err)?
    {
        if old != input.to_string() {
            return Err("Operation identity reused for another settings change".into());
        }
        return serde_json::from_str(&result).map_err(err);
    }
    let current = revision(&tx)?;
    if current != expected {
        return Err(format!("{STALE} in een ander venster. Laad de actuele instellingen en probeer opnieuw; je wijziging is niet toegepast."));
    }
    let mut merged: HashMap<String, Setting> =
        all(&tx)?.into_iter().map(|s| (s.id.clone(), s)).collect();
    let before: HashSet<String> = merged
        .values()
        .filter(|s| s.enabled)
        .map(|s| s.id.clone())
        .collect();
    for id in &removed {
        merged.remove(*id);
        tx.execute("DELETE FROM email_account_settings WHERE id=?", [id]).map_err(err)?;
    }
    for s in parsed {
        merged.insert(s.id.clone(), s);
    }
    let mut names = HashSet::new();
    for s in merged.values() {
        if !s.display_name.is_empty() && !names.insert(s.display_name.to_lowercase()) {
            return Err(format!("De naam ‘{}’ is al in gebruik", s.display_name));
        }
    }
    for s in merged.values() {
        tx.execute("INSERT INTO email_account_settings VALUES(?,?,?,?) ON CONFLICT(id) DO UPDATE SET enabled=excluded.enabled,display_name=excluded.display_name,position=excluded.position",params![s.id,s.enabled,s.display_name,s.position]).map_err(err)?;
    }
    let after: HashSet<String> = merged
        .values()
        .filter(|s| s.enabled)
        .map(|s| s.id.clone())
        .collect();
    tx.execute(
        "UPDATE email_settings_state SET revision=revision+1 WHERE id=1",
        [],
    )
    .map_err(err)?;
    let mut result = read(&tx)?;
    result["enabledChanged"] = json!(before != after);
    tx.execute(
        "INSERT INTO email_settings_operations VALUES(?,?,?)",
        params![op, input.to_string(), result.to_string()],
    )
    .map_err(err)?;
    tx.commit().map_err(err)?;
    Ok(result)
}
/// Device view of a Switchboard discovery: only enabled accounts, each with `displayName`
/// (the chosen name, else the connection name) next to the untouched original `name`,
/// ordered by position, then display name. Everything else passes through unchanged.
pub fn device_view(settings: &[Setting], discovery: &Value) -> Value {
    let by_id: HashMap<&str, &Setting> = settings.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut rows: Vec<Value> = discovery["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let s = by_id.get(row["id"].as_str()?)?;
            if !s.enabled {
                return None;
            }
            let mut row = row.clone();
            let original = row["name"].as_str().unwrap_or("").to_owned();
            let shown = if s.display_name.is_empty() {
                if original.is_empty() {
                    s.id.clone()
                } else {
                    original
                }
            } else {
                s.display_name.clone()
            };
            row["displayName"] = json!(shown);
            row["position"] = json!(s.position);
            Some(row)
        })
        .collect();
    rows.sort_by(|a, b| {
        let key = |v: &Value| {
            (
                v["position"].as_i64().unwrap_or(i64::MAX),
                v["displayName"].as_str().unwrap_or("").to_lowercase(),
            )
        };
        key(a).cmp(&key(b))
    });
    let mut out = discovery.clone();
    out["connections"] = json!(rows);
    out
}
/// Web UI listing: every discovered email connection plus saved settings for connections
/// Switchboard no longer reports (`available:false`), so nothing silently disappears.
pub fn admin_view(settings: &[Setting], discovery: &Value, revision: i64) -> Value {
    let by_id: HashMap<&str, &Setting> = settings.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut listed = HashSet::new();
    let mut rows = vec![];
    for row in discovery["connections"].as_array().into_iter().flatten() {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        listed.insert(id.to_owned());
        let s = by_id.get(id);
        rows.push(json!({"id":id,"name":row["name"],"provider":row["provider"].as_str().or(row["adapter"].as_str()).or(row["service"].as_str()),"available":true,"configured":s.is_some(),"enabled":s.is_some_and(|s|s.enabled),"displayName":s.map(|s|s.display_name.as_str()).unwrap_or(""),"position":s.and_then(|s|s.position)}));
    }
    for s in settings.iter().filter(|s| !listed.contains(&s.id)) {
        rows.push(json!({"id":s.id,"name":Value::Null,"provider":Value::Null,"available":false,"configured":true,"enabled":s.enabled,"displayName":s.display_name,"position":s.position}));
    }
    json!({"revision":revision,"accounts":rows})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp() -> String {
        std::env::temp_dir()
            .join(format!("email-settings-{}.sqlite", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into()
    }
    fn save_op(path: &str, revision: i64, accounts: Value) -> Result<Value> {
        save(
            path,
            &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":revision,"accounts":accounts}),
        )
    }
    #[test]
    fn names_are_trimmed_bounded_and_single_line() {
        assert_eq!(clean_name("  Werk  ").unwrap(), "Werk");
        assert_eq!(clean_name("   ").unwrap(), "");
        assert!(clean_name(&"x".repeat(MAX_NAME)).is_ok());
        assert!(clean_name(&"x".repeat(MAX_NAME + 1)).is_err());
        assert!(clean_name("a\nb").is_err());
    }
    #[test]
    fn unknown_connections_are_disabled_and_seen_accounts_migrate_enabled() {
        let path = temp();
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE email_accounts(id TEXT PRIMARY KEY);INSERT INTO email_accounts VALUES('seen');").unwrap();
        }
        let c = crate::open(&path).unwrap();
        assert!(enabled(&c, "seen").unwrap());
        assert!(!enabled(&c, "new-connection").unwrap());
        // The migration runs once: an account read later is not auto-enabled.
        c.execute("INSERT INTO email_accounts VALUES('later')", []).unwrap();
        drop(c);
        let c = crate::open(&path).unwrap();
        assert!(!enabled(&c, "later").unwrap());
    }
    #[test]
    fn save_is_revisioned_idempotent_and_names_unique() {
        let path = temp();
        crate::open(&path).unwrap();
        let input = json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":0,"accounts":[{"id":"outlook-mail-example","enabled":true,"displayName":"  Werk "}]});
        let first = save(&path, &input).unwrap();
        assert_eq!(first["revision"], 1);
        assert_eq!(first["enabledChanged"], true);
        assert_eq!(first["accounts"][0]["displayName"], "Werk");
        // Replay returns the stored result and changes nothing.
        assert_eq!(save(&path, &input).unwrap(), first);
        // Reusing an opId for other content is refused.
        let mut other = input.clone();
        other["accounts"][0]["displayName"] = json!("Prive");
        assert!(save(&path, &other).is_err());
        // A stale revision is refused.
        assert!(save_op(&path, 0, json!([])).unwrap_err().starts_with(STALE));
        // Names are unique, case-insensitively, across accounts.
        assert!(save_op(&path, 1, json!([{"id":"b","enabled":true,"displayName":"werk"}])).is_err());
        let renamed = save_op(&path, 1, json!([{"id":"outlook-mail-example","enabled":true,"displayName":"Example Company"}])).unwrap();
        assert_eq!(renamed["enabledChanged"], false);
        assert_eq!(renamed["revision"], 2);
        // Untouched accounts survive a partial save.
        save_op(&path, 2, json!([{"id":"b","enabled":false,"displayName":""}])).unwrap();
        let c = crate::open(&path).unwrap();
        assert_eq!(all(&c).unwrap().len(), 2);
        assert!(save_op(&path, 3, json!([{"id":"b","enabled":"yes"}])).is_err());
        assert!(save_op(&path, 3, json!([{"id":"b","enabled":true},{"id":"b","enabled":false}])).is_err());
    }
    #[test]
    fn device_view_hides_disabled_orders_and_falls_back_to_the_connection_name() {
        let settings = vec![
            Setting { id: "a".into(), enabled: true, display_name: "".into(), position: Some(2) },
            Setting { id: "b".into(), enabled: true, display_name: "Werk".into(), position: Some(1) },
            Setting { id: "c".into(), enabled: false, display_name: "Uit".into(), position: None },
        ];
        let discovery = json!({"connections":[
            {"id":"a","name":"gmail-example","operations":["email.messages.list"]},
            {"id":"b","name":"outlook-mail-example"},
            {"id":"c","name":"off"},
            {"id":"d","name":"brand-new"}
        ]});
        let view = device_view(&settings, &discovery);
        let rows = view["connections"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "b");
        assert_eq!(rows[0]["displayName"], "Werk");
        assert_eq!(rows[0]["name"], "outlook-mail-example");
        assert_eq!(rows[1]["displayName"], "gmail-example");
        assert_eq!(rows[1]["operations"][0], "email.messages.list");
        let admin = admin_view(&settings[..1], &discovery, 7);
        assert_eq!(admin["revision"], 7);
        assert_eq!(admin["accounts"].as_array().unwrap().len(), 4);
        assert_eq!(admin["accounts"][3]["enabled"], false);
        assert_eq!(admin["accounts"][3]["configured"], false);
        let gone = admin_view(&settings, &json!({"connections":[]}), 0);
        assert_eq!(gone["accounts"][1]["available"], false);
    }
}
