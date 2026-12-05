use pocket_server::{archive, exchange_client, feedback_plan as board, Change};
use serde_json::{json, Value};
fn fixture() -> String {
    std::env::temp_dir()
        .join(format!("feedback-plan-{}.db", uuid::Uuid::new_v4()))
        .to_str()
        .unwrap()
        .to_owned()
}
fn note(path: &str, id: &str, rev: i64, deleted: bool) -> Value {
    exchange_client(path,0,vec![Change{op_id:uuid::Uuid::new_v4().to_string(),entity_id:id.into(),base_revision:rev,kind:"feedback".into(),payload:json!({"text":format!("Feedback {id}"),"status":"open","context":{"app":"Agenda"},"image":"original-image"}),deleted,checkpoint_reason:None}]).unwrap()
}
fn save(path: &str, rev: i64, plan: Value) -> Result<Value, String> {
    board::save(
        path,
        &json!({"revision":rev,"opId":uuid::Uuid::new_v4().to_string(),"plan":plan}),
    )
}
#[test]
fn new_notes_top_backlog_reordering_does_not_revise_feedback_and_retry_is_exact() {
    let path = fixture();
    for id in ["a", "b", "c"] {
        note(&path, id, 0, false);
    }
    let initial = board::read(&path).unwrap();
    assert_eq!(initial["plan"]["inbox"], json!([]));
    assert_eq!(initial["plan"]["backlog"], json!(["c", "b", "a"]));
    let sprint = uuid::Uuid::new_v4().to_string();
    let plan = json!({"inbox":["c"],"sprints":[{"id":sprint,"name":"Sprint Alpha","items":["b"]}],"backlog":["a"]});
    let op = json!({"revision":0,"opId":uuid::Uuid::new_v4().to_string(),"plan":plan});
    let first = board::save(&path, &op).unwrap();
    assert_eq!(board::save(&path, &op).unwrap(), first);
    note(&path, "new", 0, false);
    assert_eq!(
        board::read(&path).unwrap()["plan"]["backlog"],
        json!(["new", "c", "a"])
    );
    assert!(save(&path, 0, plan.clone()).is_err());
    let mut reused = op.clone();
    reused["plan"]["backlog"] = json!([]);
    assert!(board::save(&path, &reused).is_err());
    let c = pocket_server::open(&path).unwrap();
    let rev: i64 = c
        .query_row("SELECT revision FROM entities WHERE id='b'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rev, 1);
    let manifest = board::sprint(&path, "sprint alpha").unwrap();
    assert_eq!(manifest["items"][0]["id"], "b");
    assert_eq!(manifest["items"][0]["text"], "Feedback b");
    assert_eq!(manifest["items"][0]["hasLegacyImage"], true);
    assert!(!manifest.to_string().contains("original-image"));
    assert_eq!(board::sprints(&path).unwrap()["sprints"][0]["open"], 1);
    note(&path, "b", 1, true);
    assert_eq!(board::sprint(&path, &sprint).unwrap()["items"], json!([]));
    assert_eq!(board::read(&path).unwrap()["plan"]["backlog"], json!(["new", "c", "a"]));
    std::fs::remove_file(path).unwrap();
}
#[test]
fn validate_assignments_names_and_unknown_feedback() {
    let path = fixture();
    note(&path, "a", 0, false);
    let id = uuid::Uuid::new_v4().to_string();
    assert!(save(
        &path,
        0,
        json!({"inbox":["a"],"sprints":[],"backlog":["a"]})
    )
    .is_err());
    assert!(save(
        &path,
        0,
        json!({"inbox":[],"sprints":[],"backlog":["missing"]})
    )
    .is_err());
    assert!(save(&path,0,json!({"inbox":["a"],"sprints":[{"id":id,"name":"X","items":[]},{"id":uuid::Uuid::new_v4().to_string(),"name":"x","items":[]}],"backlog":[]})).is_err());
    assert_eq!(board::read(&path).unwrap()["revision"], 0);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn sprint_number_survives_renaming_and_old_numeric_sprints_are_numbered() {
    let path = fixture();
    let id = uuid::Uuid::new_v4().to_string();
    let plan = json!({"inbox":[],"sprints":[{"id":id,"name":"4","items":[]}],"backlog":[]});
    let saved = save(&path, 0, plan).unwrap();
    assert_eq!(saved["plan"]["sprints"][0]["number"], "4");
    let mut renamed = saved["plan"].clone();
    renamed["sprints"][0]["name"] = json!("Release");
    let updated = save(&path, 1, renamed).unwrap();
    assert_eq!(updated["plan"]["sprints"][0]["number"], "4");
    std::fs::remove_file(path).unwrap();
}
#[test]
fn feedback_arriving_during_planning_is_prepended_without_losing_existing_order() {
    let path = fixture();
    note(&path, "old", 0, false);
    let snapshot = board::read(&path).unwrap();
    note(&path, "new", 0, false);
    let saved = save(&path, snapshot["revision"].as_i64().unwrap(), snapshot["plan"].clone()).unwrap();
    assert_eq!(saved["plan"]["backlog"], json!(["new", "old"]));
    std::fs::remove_file(path).unwrap();
}
#[test]
fn dataset_restore_preserves_plan_priority_sprint_ids_and_operation_receipts() {
    let path = fixture();
    note(&path, "a", 0, false);
    note(&path, "b", 0, false);
    let id = uuid::Uuid::new_v4().to_string();
    let op = json!({"revision":0,"opId":uuid::Uuid::new_v4().to_string(),"plan":{"inbox":[],"sprints":[{"id":id,"name":"Sprint 7","items":["b","a"]}],"backlog":[]}});
    let result = board::save(&path, &op).unwrap();
    let snapshot = archive::export(&path).unwrap();
    let target = fixture();
    archive::restore(
        &target,
        &snapshot,
        snapshot["identity"]["datasetId"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(board::save(&target, &op).unwrap(), result);
    assert_eq!(board::sprint(&target, &id).unwrap()["items"][0]["id"], "b");
    for p in [path, target] {
        std::fs::remove_file(p).unwrap()
    }
}

#[test]
fn older_snapshots_without_planning_keep_notes_in_backlog() {
    use sha2::{Digest, Sha256};
    let path = fixture();
    note(&path, "old-feedback", 0, false);
    let mut snapshot = archive::export(&path).unwrap();
    snapshot["tables"]
        .as_object_mut()
        .unwrap()
        .remove("feedback_planning");
    snapshot["tables"]
        .as_object_mut()
        .unwrap()
        .remove("feedback_plan_operations");
    snapshot["checksum"] = json!(format!(
        "{:x}",
        Sha256::digest(snapshot["tables"].to_string().as_bytes())
    ));
    let target = fixture();
    archive::restore(
        &target,
        &snapshot,
        snapshot["identity"]["datasetId"].as_str().unwrap(),
    )
    .unwrap();
    let plan = board::read(&target).unwrap();
    assert_eq!(plan["revision"], 0);
    assert_eq!(plan["plan"]["backlog"], json!(["old-feedback"]));
    assert_eq!(plan["plan"]["sprints"], json!([]));
    for p in [path, target] {
        std::fs::remove_file(p).unwrap()
    }
}

#[test]
fn explicit_archive_is_guarded_retryable_restorable_and_reopens_with_feedback() {
    let path = fixture();
    note(&path, "a", 0, false);
    let id = uuid::Uuid::new_v4().to_string();
    save(
        &path,
        0,
        json!({"inbox":[],"sprints":[{"id":id,"name":"Done sprint","items":["a"]}],"backlog":[]}),
    )
    .unwrap();
    let op = json!({"revision":1,"opId":uuid::Uuid::new_v4().to_string()});
    assert!(board::lifecycle(&path, &id, true, &op)
        .unwrap_err()
        .contains("open feedbackitems"));
    exchange_client(&path,0,vec![Change{op_id:uuid::Uuid::new_v4().to_string(),entity_id:"a".into(),base_revision:1,kind:"feedback".into(),payload:json!({"text":"Complete","status":"done","context":{"app":"Word"},"image":"original-image"}),deleted:false,checkpoint_reason:None}]).unwrap();
    assert_ne!(
        board::read(&path).unwrap()["plan"]["sprints"][0]["archived"],
        true
    );
    let result = board::lifecycle(&path, &id, true, &op).unwrap();
    assert_eq!(board::lifecycle(&path, &id, true, &op).unwrap(), result);
    assert!(board::lifecycle(&path, &id, false, &op).is_err());
    assert_eq!(board::sprints(&path).unwrap()["sprints"], json!([]));
    assert_eq!(
        board::all_sprints(&path, true).unwrap()["sprints"][0]["archived"],
        true
    );
    let manifest = board::sprint(&path, &id).unwrap();
    assert_eq!(manifest["sprint"]["archived"], true);
    assert_eq!(manifest["items"][0]["context"]["app"], "Word");
    assert_eq!(manifest["items"][0]["hasLegacyImage"], true);
    let mut altered = result["plan"].clone();
    altered["sprints"][0]["archived"] = json!(false);
    assert!(save(&path, 2, altered).is_err());
    let mut altered = result["plan"].clone();
    altered["sprints"] = json!([]);
    assert!(save(&path, 2, altered).is_err());
    let snapshot = archive::export(&path).unwrap();
    let target = fixture();
    archive::restore(
        &target,
        &snapshot,
        snapshot["identity"]["datasetId"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(board::lifecycle(&target, &id, true, &op).unwrap(), result);
    assert_eq!(
        board::sprint(&target, &id).unwrap()["sprint"]["archived"],
        true
    );
    let restore = json!({"revision":2,"opId":uuid::Uuid::new_v4().to_string()});
    let restored = board::lifecycle(&path, &id, false, &restore).unwrap();
    assert_eq!(restored["plan"]["sprints"][0]["items"], json!(["a"]));
    assert!(restored["plan"]["sprints"][0].get("archivedAt").is_none());
    let archived = board::lifecycle(
        &path,
        &id,
        true,
        &json!({"revision":3,"opId":uuid::Uuid::new_v4().to_string()}),
    )
    .unwrap();
    assert_eq!(archived["revision"], 4);
    note(&path, "a", 2, false);
    let reopened = board::read(&path).unwrap();
    assert_eq!(reopened["revision"], 5);
    assert_ne!(reopened["plan"]["sprints"][0]["archived"], true);
    assert_eq!(board::sprints(&path).unwrap()["sprints"][0]["open"], 1);
    for p in [path, target] {
        std::fs::remove_file(p).unwrap();
    }
}
