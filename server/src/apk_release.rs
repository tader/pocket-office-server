//! Transactional APK releases. Publication is fenced by the sprint lease.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
pub const MAX_APK:usize=64*1024*1024;
/// Operator-authorized release independent of the retired sprint worker.
pub fn publish_manual(db:&mut Connection,id:&str,version:i64,name:&str,expected:&str,apk:&[u8])->Result<Value,String>{
 uuid::Uuid::parse_str(id).map_err(|_|"Invalid release ID")?;
 if version<=1||version>2_100_000_000||name.trim().is_empty()||name.len()>100||apk.len()<4||apk.len()>MAX_APK||!apk.starts_with(b"PK\x03\x04"){return Err("Invalid APK release".into())}
 let hash=format!("{:x}",Sha256::digest(apk));if expected!=hash{return Err("APK checksum mismatch".into())}
 let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
 let prior_version:Option<i64>=tx.query_row("SELECT version_code FROM apk_releases WHERE run_id=?",[id],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
 if prior_version.is_some_and(|old|old!=version){return Err("Release ID reused".into())}
 let prior:Option<(String,String,String)>=tx.query_row("SELECT version_name,sha256,run_id FROM apk_releases WHERE version_code=?",[version],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
 if let Some((old_name,old_hash,old_id))=prior{if old_name!=name||old_hash!=hash||old_id!=id{return Err("Release version conflict".into())}}else{
  let latest:i64=tx.query_row("SELECT COALESCE(MAX(version_code),0) FROM apk_releases",[],|r|r.get(0)).map_err(|e|e.to_string())?;
  if version<=latest{return Err("Release version must increase".into())}
  tx.execute("INSERT INTO apk_releases(version_code,version_name,sha256,apk,run_id) VALUES(?,?,?,?,?)",params![version,name,hash,apk,id]).map_err(|e|e.to_string())?;
 }
 tx.commit().map_err(|e|e.to_string())?;Ok(json!({"versionCode":version,"versionName":name,"sha256":hash,"size":apk.len()}))
}
pub fn init(db:&Connection)->Result<(),String>{db.execute_batch("CREATE TABLE IF NOT EXISTS apk_releases(version_code INTEGER PRIMARY KEY,version_name TEXT NOT NULL,sha256 TEXT NOT NULL,apk BLOB NOT NULL,run_id TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')));").map_err(|e|e.to_string())}
pub fn publish(db:&mut Connection,run:&str,worker:&str,now:i64,version:i64,name:&str,expected:&str,apk:&[u8])->Result<Value,String>{
 for id in [run,worker]{uuid::Uuid::parse_str(id).map_err(|_|"Invalid UUID")?;}
 if now<0||version<=0||version>2_100_000_000||name.trim().is_empty()||name.chars().count()>100||apk.len()<4||apk.len()>MAX_APK||&apk[..4]!=b"PK\x03\x04"{return Err("Invalid APK release".into())}
 let hash=format!("{:x}",Sha256::digest(apk));if expected!=hash{return Err("APK checksum mismatch".into())}
 let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
 let allowed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_worker_lease l JOIN sprint_runs r ON r.id=l.run_id WHERE l.slot=1 AND l.run_id=? AND l.worker_id=? AND l.expires_at>? AND r.state='publishing' AND json_extract(r.payload,'$.approvedPlanHash') IS NOT NULL AND json_extract(r.payload,'$.releaseVersionCode')=? AND json_extract(r.payload,'$.releaseSha256')=?)",params![run,worker,now,version,hash],|r|r.get(0)).map_err(|e|e.to_string())?;
 if !allowed{return Err("Publishing lease expired or sprint not approved".into())}
 let sprint=crate::sprint_run::get(&tx,run)?;
 crate::sprint_run::verify_build_handoff(&tx,run,sprint["sprintId"].as_str().ok_or("Invalid sprint")?,&sprint["payload"],&sprint["payload"])?;
 let previous:Option<(String,String,String)>=tx.query_row("SELECT version_name,sha256,run_id FROM apk_releases WHERE version_code=?",[version],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
 if let Some((old_name,old_hash,old_run))=previous{if old_name!=name||old_hash!=hash||old_run!=run{return Err("Release version conflict".into())}}else{
  let latest:i64=tx.query_row("SELECT COALESCE(MAX(version_code),0) FROM apk_releases",[],|r|r.get(0)).map_err(|e|e.to_string())?;
  if version<=latest{return Err("Release version must increase".into())}
  tx.execute("INSERT INTO apk_releases(version_code,version_name,sha256,apk,run_id) VALUES(?,?,?,?,?)",params![version,name,hash,apk,run]).map_err(|e|e.to_string())?;
 }
 tx.commit().map_err(|e|e.to_string())?;Ok(json!({"versionCode":version,"versionName":name,"sha256":hash,"size":apk.len()}))
}
/// Publish a v2 sprint release only for its previously verified receipt.
pub fn publish_items(db:&mut Connection,release:&str,worker:&str,now:i64,version:i64,name:&str,expected:&str,apk:&[u8])->Result<Value,String>{
 for id in [release,worker]{uuid::Uuid::parse_str(id).map_err(|_|"Invalid UUID")?;}
 if now<0||version<=1||version>2_100_000_000||name.trim().is_empty()||name.chars().count()>100||apk.len()<4||apk.len()>MAX_APK||&apk[..4]!=b"PK\x03\x04"{return Err("Invalid APK release".into())}
 let hash=format!("{:x}",Sha256::digest(apk));if expected!=hash{return Err("APK checksum mismatch".into())}
 let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
 let allowed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_releases WHERE id=? AND state='publishing' AND worker_id=? AND lease_until>? AND version_code=? AND sha256=?)",params![release,worker,now,version,hash],|r|r.get(0)).map_err(|e|e.to_string())?;if !allowed{return Err("Publishing lease expired or receipt changed".into())}
 let previous:Option<(String,String,String)>=tx.query_row("SELECT version_name,sha256,run_id FROM apk_releases WHERE version_code=?",[version],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
 if let Some((old_name,old_hash,old_release))=previous{if old_name!=name||old_hash!=hash||old_release!=release{return Err("Release version conflict".into())}}else{let latest:i64=tx.query_row("SELECT COALESCE(MAX(version_code),0) FROM apk_releases",[],|r|r.get(0)).map_err(|e|e.to_string())?;if version<=latest{return Err("Release version must increase".into())}tx.execute("INSERT INTO apk_releases(version_code,version_name,sha256,apk,run_id) VALUES(?,?,?,?,?)",params![version,name,hash,apk,release]).map_err(|e|e.to_string())?;}
 tx.commit().map_err(|e|e.to_string())?;Ok(json!({"versionCode":version,"versionName":name,"sha256":hash,"size":apk.len()}))
}
pub fn latest(db:&Connection)->Result<Option<Value>,String>{db.query_row("SELECT version_code,version_name,sha256,length(apk) FROM apk_releases ORDER BY version_code DESC LIMIT 1",[],|r|Ok(json!({"versionCode":r.get::<_,i64>(0)?,"versionName":r.get::<_,String>(1)?,"sha256":r.get::<_,String>(2)?,"size":r.get::<_,i64>(3)?}))).optional().map_err(|e|e.to_string())}
pub fn download(db:&Connection,version:i64)->Result<Option<Vec<u8>>,String>{db.query_row("SELECT apk FROM apk_releases WHERE version_code=?",[version],|r|r.get(0)).optional().map_err(|e|e.to_string())}
#[cfg(test)] mod tests{
 use super::*;
 #[test] fn manual_publication_is_idempotent_and_monotonic(){
  let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();let id=uuid::Uuid::new_v4().to_string();let apk=b"PK\x03\x04fixture";let hash=format!("{:x}",Sha256::digest(apk));
  assert!(publish_manual(&mut db,&id,3,"0.1.0.3","bad",apk).is_err());
  let receipt=publish_manual(&mut db,&id,3,"0.1.0.3",&hash,apk).unwrap();assert_eq!(receipt,publish_manual(&mut db,&id,3,"0.1.0.3",&hash,apk).unwrap());
  assert!(publish_manual(&mut db,&uuid::Uuid::new_v4().to_string(),3,"0.1.0.3",&hash,apk).is_err());assert!(publish_manual(&mut db,&id,2,"old",&hash,apk).is_err());assert!(publish_manual(&mut db,&id,4,"new",&hash,apk).is_err());assert_eq!(download(&db,3).unwrap().unwrap(),apk);
 }
 #[test] fn publication_requires_approved_live_lease_and_is_monotonic(){
  let mut db=Connection::open_in_memory().unwrap();crate::sprint_run::init(&db).unwrap();init(&db).unwrap();db.execute_batch("CREATE TABLE feedback_planning(id INTEGER PRIMARY KEY,revision INTEGER,plan TEXT);CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER);").unwrap();let run=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let item=uuid::Uuid::new_v4().to_string();let apk=b"PK\x03\x04fixture";let hash=format!("{:x}",Sha256::digest(apk));
  let plan=json!({"text":"Plan","baseCommit":"a".repeat(40)});let plan_hash=format!("{:x}",Sha256::digest(serde_json::to_vec(&plan).unwrap()));
  db.execute("INSERT INTO feedback_planning VALUES(1,1,?)",[json!({"sprints":[{"id":sprint,"items":[item]}]}).to_string()]).unwrap();db.execute("INSERT INTO entities VALUES(?,'feedback',1,0)",[&item]).unwrap();
  db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'publishing',?)",params![run,sprint,json!({"plan":plan,"planHash":plan_hash,"approvedPlanHash":plan_hash,"planningRevision":1,"planCommentSequence":0,"items":[{"id":item,"revision":1}],"buildCommit":"b".repeat(40),"releaseVersionCode":2,"releaseSha256":hash}).to_string()]).unwrap();
  assert!(publish(&mut db,&run,&worker,1,2,"0.2",&hash,apk).is_err());
  db.execute("INSERT INTO sprint_worker_lease VALUES(1,?,?,100)",params![run,worker]).unwrap();
  let first=publish(&mut db,&run,&worker,2,2,"0.2",&hash,apk).unwrap();assert_eq!(first,latest(&db).unwrap().unwrap());
  assert_eq!(first,publish(&mut db,&run,&worker,2,2,"0.2",&hash,apk).unwrap());
  assert!(publish(&mut db,&run,&worker,2,2,"other",&hash,apk).is_err());assert!(publish(&mut db,&run,&worker,2,1,"old",&hash,apk).is_err());
  db.execute("UPDATE entities SET revision=2",[]).unwrap();assert_eq!(publish(&mut db,&run,&worker,2,2,"0.2",&hash,apk).unwrap_err(),"Feedback changed");db.execute("UPDATE entities SET revision=1",[]).unwrap();
  assert!(publish(&mut db,&run,&worker,100,3,"new",&hash,apk).is_err());assert_eq!(download(&db,2).unwrap().unwrap(),apk);
 }
}
