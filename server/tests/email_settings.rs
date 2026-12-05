use pocket_server::{archive, email_settings as settings};
use serde_json::json;
fn temp(tag: &str) -> String {
    std::env::temp_dir()
        .join(format!("email-settings-{tag}-{}.sqlite", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into()
}
#[test]
fn remove_stale_or_available_accounts_preserves_history_and_allows_readding() {
    let path = temp("remove");
    let db = pocket_server::open(&path).unwrap();
    db.execute("INSERT INTO email_accounts VALUES('mail-a')", []).unwrap();
    db.execute("INSERT INTO email_actions VALUES('retained-action','{}','{\"status\":\"uncertain\"}')", []).unwrap();
    settings::save(&path, &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":0,"accounts":[{"id":"mail-a","enabled":true,"displayName":"Old name"},{"id":"mail-gone","enabled":false,"displayName":"Stale name"}]})).unwrap();
    let remove = json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"remove":["mail-a","mail-gone"]});
    let result = settings::save(&path, &remove).unwrap();
    assert_eq!(result["accounts"], json!([]));
    assert_eq!(result["enabledChanged"], true);
    assert_eq!(settings::save(&path, &remove).unwrap(), result);
    assert!(!settings::enabled(&db, "mail-a").unwrap());
    assert_eq!(db.query_row("SELECT count(*) FROM email_accounts", [], |r|r.get::<_,i64>(0)).unwrap(), 1);
    assert_eq!(db.query_row("SELECT count(*) FROM email_actions", [], |r|r.get::<_,i64>(0)).unwrap(), 1);
    assert!(settings::save(&path, &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"remove":["mail-a"]})).unwrap_err().starts_with(settings::STALE));
    let discovery = json!({"connections":[{"id":"mail-a","name":"Renamed mailbox"}]});
    let view = settings::admin_view(&settings::all(&db).unwrap(), &discovery, 2);
    assert_eq!(view["accounts"][0]["configured"], false);
    let added = settings::save(&path, &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":2,"accounts":[{"id":"mail-a","enabled":true,"displayName":""}]})).unwrap();
    assert_eq!(added["revision"], 3);
    assert_eq!(settings::device_view(&settings::all(&db).unwrap(), &discovery)["connections"][0]["displayName"], "Renamed mailbox");
    assert!(settings::save(&path, &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":3,"remove":["mail-a"],"accounts":[{"id":"mail-a","enabled":false}]})).is_err());
    assert!(settings::enabled(&db, "mail-a").unwrap());
}
#[test]
fn settings_survive_backup_and_restore_and_old_snapshots_keep_read_accounts() {
    let a = temp("a");
    pocket_server::open(&a)
        .unwrap()
        .execute("INSERT INTO email_accounts VALUES('outlook-1')", [])
        .unwrap();
    let saved = settings::save(&a, &json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":0,"accounts":[{"id":"outlook-1","enabled":true,"displayName":"Werk","position":1},{"id":"gmail-1","enabled":false,"displayName":"Privé"}]})).unwrap();
    let snapshot = archive::export(&a).unwrap();
    assert!(snapshot["tables"]["email_account_settings"].is_object());
    let id = snapshot["identity"]["datasetId"].as_str().unwrap();
    let b = temp("b");
    archive::restore(&b, &snapshot, id).unwrap();
    let restored = settings::read(&pocket_server::open(&b).unwrap()).unwrap();
    assert_eq!(restored["revision"], saved["revision"]);
    assert_eq!(restored["accounts"], saved["accounts"]);
    // A snapshot made before Email settings existed: read accounts stay enabled.
    let mut old = snapshot.clone();
    for t in ["email_account_settings", "email_settings_state", "email_settings_operations"] {
        old["tables"].as_object_mut().unwrap().remove(t);
    }
    let tables = old["tables"].clone();
    old["checksum"] = json!(format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(tables.to_string().as_bytes())));
    let c = temp("c");
    archive::restore(&c, &old, id).unwrap();
    let db = pocket_server::open(&c).unwrap();
    assert!(settings::enabled(&db, "outlook-1").unwrap());
    assert!(!settings::enabled(&db, "gmail-1").unwrap());
    assert_eq!(settings::revision(&db).unwrap(), 0);
}
