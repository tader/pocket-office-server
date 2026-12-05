use pocket_server::{conflicts, exchange_client, resolve_conflict, Change};
use serde_json::{json, Value};
fn put(path: &str, id: &str, rev: i64, text: &str) -> Value {
    exchange_client(
        path,
        0,
        vec![Change {
            op_id: uuid::Uuid::new_v4().to_string(),
            entity_id: id.into(),
            base_revision: rev,
            kind: "word".into(),
            payload: json!({"title":"Draft","body":{"text":text}}),
            deleted: false,
            checkpoint_reason: None,
        }],
    )
    .unwrap()
}
#[test]
fn choices_are_atomic_reviewed_and_retryable() {
    for choice in ["server", "local", "copy"] {
        let p = std::env::temp_dir().join(format!("resolve-{}.sqlite", uuid::Uuid::new_v4()));
        let p = p.to_str().unwrap();
        put(p, "doc", 0, "remote");
        let result = put(p, "doc", 0, "local");
        let id = result["receipts"][0]["conflictId"].as_str().unwrap();
        let req = json!({"action":choice,"revision":1,"opId":uuid::Uuid::new_v4().to_string()});
        let mut stale = req.clone();
        stale["revision"] = json!(0);
        assert!(resolve_conflict(p, id, &stale).is_err());
        let resolved = resolve_conflict(p, id, &req).unwrap();
        assert_eq!(resolve_conflict(p, id, &req).unwrap(), resolved);
        assert_eq!(conflicts(p).unwrap(), json!([]));
        assert!(resolve_conflict(
            p,
            id,
            &json!({"action":"server","revision":1,"opId":uuid::Uuid::new_v4().to_string()})
        )
        .is_err());
        let c = pocket_server::open(p).unwrap();
        let (payload, rev): (String, i64) = c
            .query_row(
                "SELECT payload,revision FROM entities WHERE id=?",
                [resolved["entityId"].as_str().unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap()["body"]["text"],
            if choice == "server" {
                "remote"
            } else {
                "local"
            }
        );
        assert_eq!(rev, if choice == "local" { 2 } else { 1 });
        std::fs::remove_file(p).unwrap();
    }
}
