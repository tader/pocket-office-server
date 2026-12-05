use pocket_server::{Change,exchange_client};
use serde_json::json;
#[test]
fn calendar_colors_sync_without_provider_permissions_and_reject_invalid_values(){
 let path=std::env::temp_dir().join(format!("calendar-color-{}.sqlite",uuid::Uuid::new_v4()));let path=path.to_str().unwrap();
 let input=Change{checkpoint_reason:None,op_id:uuid::Uuid::new_v4().to_string(),entity_id:"calendar-appearance:fixture".into(),base_revision:0,kind:"calendar-appearance".into(),payload:json!({"calendarKey":"fixture","color":"#0072B2"}),deleted:false};
 let first=exchange_client(path,0,vec![input.clone()]).unwrap();let replay=exchange_client(path,0,vec![input.clone()]).unwrap();assert_eq!(first["receipts"],replay["receipts"]);
 let mut invalid=input;invalid.op_id=uuid::Uuid::new_v4().to_string();invalid.payload["color"]=json!("red;unsafe");assert!(exchange_client(path,0,vec![invalid]).is_err());
 let _=std::fs::remove_file(path);
}
