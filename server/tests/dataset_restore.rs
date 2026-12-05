use pocket_server::{archive, exchange_client, Change};
use serde_json::json;
#[test]
fn portable_backup_preserves_history_receipts_and_identity_without_credentials() {
    let a = std::env::temp_dir().join(format!("dataset-a-{}.db", uuid::Uuid::new_v4()));
    let b = std::env::temp_dir().join(format!("dataset-b-{}.db", uuid::Uuid::new_v4()));
    let a = a.to_str().unwrap();
    let b = b.to_str().unwrap();
    let op = Change {
        op_id: uuid::Uuid::new_v4().to_string(),
        entity_id: "doc".into(),
        base_revision: 0,
        kind: "word".into(),
        payload: json!({"title":"Document","body":{"text":"Contents","styles":[]}}),
        deleted: false,
        checkpoint_reason: None,
    };
    let first = exchange_client(a, 0, vec![op.clone()]).unwrap();
    let c = pocket_server::open(a).unwrap();
    c.execute_batch("CREATE TABLE settings(key TEXT,value TEXT);INSERT INTO settings VALUES('switchboardToken','secret-not-exported');CREATE TABLE calendars(id TEXT PRIMARY KEY,config TEXT NOT NULL,last_run TEXT,last_error TEXT,running INTEGER NOT NULL DEFAULT 0);INSERT INTO calendars VALUES('source','{\"provider\":\"contract\",\"connection\":\"fixture\",\"calendarId\":\"cal\",\"allowWrite\":true,\"token\":\"secret-calendar-token\"}',NULL,NULL,0);").unwrap();
    let command = json!({"sourceId":"source","action":"create","status":"pending","event":{"title":"Pending fixture"}});
    c.execute(
        "INSERT INTO entities VALUES('command','calendar-command',?,1,0)",
        [command.to_string()],
    )
    .unwrap();
    c.execute("INSERT INTO calendar_commands VALUES('command','source','fixture','cal','calendar.events.create','{}','pending',0,NULL,0,0)",[]).unwrap();
    let snapshot = archive::export(a).unwrap();
    assert!(!snapshot.to_string().contains("secret-"));
    let id = snapshot["identity"]["datasetId"].as_str().unwrap();
    archive::review(&snapshot).unwrap();
    let target = pocket_server::open(b).unwrap();
    target.execute_batch("CREATE TABLE calendars(id TEXT PRIMARY KEY,config TEXT NOT NULL,last_run TEXT,last_error TEXT,running INTEGER NOT NULL DEFAULT 0)").unwrap();
    drop(target);
    let result = archive::restore(b, &snapshot, id).unwrap();
    assert_eq!(result["datasetId"], id);
    assert_ne!(result["generation"], snapshot["identity"]["generation"]);
    assert_eq!(result["externalWritesPaused"], true);
    assert_eq!(
        exchange_client(b, 0, vec![op.clone()]).unwrap()["receipts"],
        first["receipts"]
    );
    let restored = pocket_server::open(b).unwrap();
    let cfg: String = restored
        .query_row("SELECT config FROM calendars", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&cfg).unwrap()["allowWrite"],
        false
    );
    let state: String = restored
        .query_row(
            "SELECT state FROM calendar_commands WHERE id='command'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "uncertain");
    let projection: String = restored
        .query_row("SELECT payload FROM entities WHERE id='command'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&projection).unwrap()["status"],
        "uncertain"
    );
    let mut corrupt = snapshot.clone();
    corrupt["tables"]["entities"]["rows"][0][2] = json!("changed");
    assert!(archive::review(&corrupt).is_err());
    let foreign = std::env::temp_dir().join(format!("foreign-{}.db", uuid::Uuid::new_v4()));
    let foreign = foreign.to_str().unwrap();
    exchange_client(foreign, 0, vec![op]).unwrap();
    assert!(archive::restore(foreign, &snapshot, id).is_err());
    for p in [a, b, foreign] {
        std::fs::remove_file(p).unwrap()
    }
}
