use pocket_server::{archive, email_store as mail};
use serde_json::json;
#[test]
fn reservations_survive_restart_restore_and_never_resend_uncertain_writes() {
    let path = std::env::temp_dir()
        .join(format!("email-{}.sqlite", uuid::Uuid::new_v4()))
        .to_str()
        .unwrap()
        .to_owned();
    let id = uuid::Uuid::new_v4().to_string();
    let input = json!({"account":"a","operation":"email.messages.send","arguments":{"to":[{"address":"test@example.invalid"}],"text":"test","subject":"test"}});
    assert_eq!(mail::reserve(&path, &id, &input).unwrap(), None);
    assert_eq!(
        mail::reserve(&path, &id, &input).unwrap().unwrap()["status"],
        "uncertain"
    );
    let mut other = input.clone();
    other["account"] = json!("b");
    assert!(mail::reserve(&path, &id, &other).is_err());
    let receipt = json!({"opId":id,"status":"accepted","resourceId":"message-1"});
    mail::complete(&path, &id, &receipt).unwrap();
    assert_eq!(mail::reserve(&path, &id, &input).unwrap().unwrap(), receipt);
    let snapshot = archive::export(&path).unwrap();
    let target = path.clone() + "-restore";
    archive::restore(
        &target,
        &snapshot,
        snapshot["identity"]["datasetId"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        mail::reserve(&target, &id, &input).unwrap().unwrap(),
        receipt
    );
    assert!(
        mail::reserve(&target, &uuid::Uuid::new_v4().to_string(), &input)
            .unwrap_err()
            .contains("paused")
    );
    for p in [path, target] {
        std::fs::remove_file(p).unwrap();
    }
}
