use pocket_server::{exchange_client, Change};
use serde_json::{json, Value};
fn op(field: &str, key: &str, payload: Value, revision: i64) -> Change {
    let mut p = payload;
    p["field"] = json!(field);
    p["key"] = json!(key);
    Change {
        checkpoint_reason: None,
        op_id: uuid::Uuid::new_v4().to_string(),
        entity_id: format!("chat-state:{field}:{key}"),
        kind: "chat-state".into(),
        base_revision: revision,
        payload: p,
        deleted: false,
    }
}
#[test]
fn chat_preferences_are_idempotent_isolated_and_conflict_checked() {
    let path = std::env::temp_dir().join(format!("chat-state-{}.sqlite", uuid::Uuid::new_v4()));
    let path = path.to_str().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let pin = op("pin", &id, json!({"value":true}), 0);
    let first = exchange_client(path, 0, vec![pin.clone()]).unwrap();
    assert_eq!(first["receipts"][0]["status"], "accepted");
    assert_eq!(
        exchange_client(path, 0, vec![pin.clone()]).unwrap()["receipts"],
        first["receipts"]
    );
    let conflict =
        exchange_client(path, 0, vec![op("pin", &id, json!({"value":false}), 0)]).unwrap();
    assert_eq!(conflict["receipts"][0]["status"], "conflict");
    let read = exchange_client(
        path,
        0,
        vec![op("read", &id, json!({"through":100,"forced":false}), 0)],
    )
    .unwrap();
    assert_eq!(read["receipts"][0]["status"], "accepted");
    let older = exchange_client(
        path,
        read["cursor"].as_i64().unwrap(),
        vec![op("read", &id, json!({"through":50,"forced":true}), 1)],
    )
    .unwrap();
    assert_eq!(older["changes"][0]["payload"]["through"], 100);
    assert_eq!(older["changes"][0]["payload"]["forced"], true);
    assert!(exchange_client(
        path,
        0,
        vec![op("credentials", &id, json!({"token":"bad"}), 0)]
    )
    .is_err());
    let mut bad = op("pin", &id, json!({"value":true}), 1);
    bad.entity_id = "word-document".into();
    assert!(exchange_client(path, 0, vec![bad]).is_err());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn collections_and_membership_roundtrip_independently_across_cursors() {
    let path =
        std::env::temp_dir().join(format!("chat-collections-{}.sqlite", uuid::Uuid::new_v4()));
    let path = path.to_str().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let name = "Werk & privé";
    let mut collection = op("collection", name, json!({"name":name}), 0);
    collection.entity_id = "chat-state:collection:Werk%20%26%20priv%C3%A9".into();
    let key = format!("{id}/thread/{name}");
    let mut membership = op(
        "membership",
        &key,
        json!({"conversationId":id,"name":name,"value":true}),
        0,
    );
    membership.entity_id = format!("chat-state:membership:{id}%2Fthread%2FWerk%20%26%20priv%C3%A9");
    let first = exchange_client(path, 0, vec![collection, membership.clone()]).unwrap();
    assert_eq!(first["receipts"][1]["status"], "accepted");
    let cursor = first["cursor"].as_i64().unwrap();
    let other = exchange_client(path, 0, vec![]).unwrap();
    assert_eq!(other["changes"].as_array().unwrap().len(), 2);
    membership.op_id = uuid::Uuid::new_v4().to_string();
    membership.base_revision = 1;
    membership.payload["value"] = json!(false);
    let removed = exchange_client(path, cursor, vec![membership]).unwrap();
    assert_eq!(removed["changes"][0]["payload"]["value"], false);
    assert_eq!(
        exchange_client(path, cursor, vec![]).unwrap()["changes"],
        removed["changes"]
    );
    std::fs::remove_file(path).unwrap();
}
