use pocket_server::{document_checkpoints, document_history, exchange_client, Change};
use serde_json::json;
fn change(id: &str, revision: i64, text: &str, reason: Option<&str>) -> Change {
    Change {
        op_id: uuid::Uuid::new_v4().to_string(),
        entity_id: id.into(),
        base_revision: revision,
        kind: "word".into(),
        payload: json!({"title":"Draft","body":{"text":text,"styles":[]}}),
        deleted: false,
        checkpoint_reason: reason.map(str::to_owned),
    }
}
#[test]
fn frequent_sync_preserves_current_but_only_meaningful_checkpoints() {
    let path = std::env::temp_dir().join(format!("checkpoint-{}.db", uuid::Uuid::new_v4()));
    let path = path.to_str().unwrap();
    let id = "doc";
    for rev in 0..10 {
        exchange_client(path, 0, vec![change(id, rev, &format!("Text {rev}"), None)]).unwrap();
    }
    let all = document_history(path, id, i64::MAX).unwrap();
    assert_eq!(all["versions"].as_array().unwrap().len(), 10);
    let points = document_checkpoints(path, id, i64::MAX).unwrap();
    assert_eq!(points["versions"].as_array().unwrap().len(), 2);
    assert_eq!(points["versions"][0]["revision"], 10);
    let save = change(id, 10, "Text 9", Some("save"));
    let first = exchange_client(path, 0, vec![save.clone()]).unwrap();
    assert_eq!(first["receipts"][0]["revision"], 10);
    assert_eq!(
        exchange_client(path, 0, vec![save]).unwrap()["receipts"],
        first["receipts"]
    );
    assert_eq!(
        document_history(path, id, i64::MAX).unwrap()["versions"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
    exchange_client(path, 0, vec![change(id, 10, "New text", None)]).unwrap();
    let points = document_checkpoints(path, id, i64::MAX).unwrap();
    assert_eq!(points["versions"].as_array().unwrap().len(), 3);
    assert_eq!(points["versions"][1]["reason"], "save");
    assert_eq!(
        document_checkpoints(path, id, 10).unwrap()["versions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let conflict =
        exchange_client(path, 0, vec![change(id, 1, "Stale text", Some("save"))]).unwrap();
    assert_eq!(conflict["receipts"][0]["status"], "conflict");
    std::fs::remove_file(path).unwrap();
}
#[test]
fn five_minute_checkpoint_is_distinct_from_frequent_current_heads() {
    let path = std::env::temp_dir().join(format!("five-minute-{}.db", uuid::Uuid::new_v4()));
    let path = path.to_str().unwrap();
    exchange_client(path, 0, vec![change("doc", 0, "first", None)]).unwrap();
    let c = pocket_server::open(path).unwrap();
    c.execute(
        "UPDATE document_checkpoints SET created=?",
        [(chrono::Utc::now() - chrono::Duration::seconds(301)).to_rfc3339()],
    )
    .unwrap();
    exchange_client(path, 0, vec![change("doc", 1, "five minute text", None)]).unwrap();
    exchange_client(path, 0, vec![change("doc", 2, "current", None)]).unwrap();
    let versions = document_checkpoints(path, "doc", i64::MAX).unwrap();
    assert_eq!(versions["versions"].as_array().unwrap().len(), 3);
    assert_eq!(versions["versions"][1]["reason"], "periodic");
    std::fs::remove_file(path).unwrap();
}
#[test]
fn sets_validate_and_sync_between_clients() {
    let path = std::env::temp_dir().join(format!("sets-{}.db", uuid::Uuid::new_v4()));
    let path = path.to_str().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let op = Change {
        op_id: uuid::Uuid::new_v4().to_string(),
        entity_id: id.clone(),
        base_revision: 0,
        kind: "agenda-view-set".into(),
        payload: json!({"title":"Family","members":["local","source-a"]}),
        deleted: false,
        checkpoint_reason: None,
    };
    let r = exchange_client(path, 0, vec![op.clone()]).unwrap();
    assert_eq!(r["receipts"][0]["status"], "accepted");
    assert_eq!(
        exchange_client(path, 0, vec![]).unwrap()["changes"][0]["payload"],
        op.payload
    );
    let mut deleted = op;
    deleted.op_id = uuid::Uuid::new_v4().to_string();
    deleted.base_revision = 1;
    deleted.deleted = true;
    assert_eq!(
        exchange_client(path, 0, vec![deleted]).unwrap()["receipts"][0]["status"],
        "accepted"
    );
    std::fs::remove_file(path).unwrap();
}
