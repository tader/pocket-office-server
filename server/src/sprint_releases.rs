//! Durable, immutable snapshots for partial or complete sprint releases.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

pub fn init(db:&Connection)->Result<(),String>{
    db.execute_batch("CREATE TABLE IF NOT EXISTS sprint_item_releases(
        id TEXT PRIMARY KEY, run_id TEXT NOT NULL, commit_hash TEXT NOT NULL,
        state TEXT NOT NULL, item_ids TEXT NOT NULL, worker_id TEXT, lease_until INTEGER,
        version_code INTEGER, sha256 TEXT);
        CREATE TABLE IF NOT EXISTS sprint_release_operations(id TEXT PRIMARY KEY,request TEXT NOT NULL,response TEXT NOT NULL);")
        .map_err(|e|e.to_string())
}

pub fn list(db:&Connection,run:&str)->Result<Value,String>{
    uuid::Uuid::parse_str(run).map_err(|_|"Invalid run ID")?;let mut q=db.prepare("SELECT id,commit_hash,CASE WHEN state='publishing' AND lease_until<=CAST(strftime('%s','now') AS INTEGER)*1000 THEN 'attention' ELSE state END,item_ids,version_code FROM sprint_item_releases WHERE run_id=? ORDER BY rowid DESC LIMIT 101").map_err(|e|e.to_string())?;let mut rows=q.query([run]).map_err(|e|e.to_string())?;let mut releases=Vec::new();
    while let Some(row)=rows.next().map_err(|e|e.to_string())?{if releases.len()==100{return Err("Too many releases".into())}let raw:String=row.get(3).map_err(|e|e.to_string())?;releases.push(json!({"id":row.get::<_,String>(0).map_err(|e|e.to_string())?,"commit":row.get::<_,String>(1).map_err(|e|e.to_string())?,"state":row.get::<_,String>(2).map_err(|e|e.to_string())?,"itemIds":serde_json::from_str::<Value>(&raw).map_err(|e|e.to_string())?,"versionCode":row.get::<_,Option<i64>>(4).map_err(|e|e.to_string())?}));}Ok(json!({"releases":releases}))
}

pub fn get_claimed(db:&Connection,id:&str,worker:&str,now:i64)->Result<Value,String>{
    for v in [id,worker]{uuid::Uuid::parse_str(v).map_err(|_|"Invalid UUID")?;}
    let row:Option<(String,String,String,Option<i64>,Option<String>)>=db.query_row("SELECT run_id,commit_hash,item_ids,version_code,sha256 FROM sprint_item_releases WHERE id=? AND state='publishing' AND worker_id=? AND lease_until>?",params![id,worker,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|e|e.to_string())?;
    let (run,commit,items,version,sha)=row.ok_or("Release lease expired")?;Ok(json!({"id":id,"runId":run,"commit":commit,"itemIds":serde_json::from_str::<Value>(&items).map_err(|e|e.to_string())?,"versionCode":version,"sha256":sha}))
}

/// A failed publication may already have had external effects. Keep it
/// blocking until an operator has reconciled the server and APK receipt.
pub fn require_attention(db:&Connection,id:&str,worker:&str,now:i64)->Result<(),String>{
    for v in [id,worker]{uuid::Uuid::parse_str(v).map_err(|_|"Invalid UUID")?;}
    let changed=db.execute("UPDATE sprint_item_releases SET state='attention' WHERE id=? AND worker_id=? AND lease_until>? AND state='publishing'",params![id,worker,now]).map_err(|e|e.to_string())?;
    if changed==1{return Ok(())}
    let already:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_releases WHERE id=? AND worker_id=? AND state='attention')",params![id,worker],|r|r.get(0)).map_err(|e|e.to_string())?;
    if already{Ok(())}else{Err("Release lease or state changed".into())}
}

/// Snapshot only integrated, unpublished items at the current integration head.
/// An automatic request waits for every item; a manual request can release early.
pub fn request(db:&mut Connection,run:&str,id:&str,op:&str,automatic:bool)->Result<Value,String>{
    for v in [run,id,op]{uuid::Uuid::parse_str(v).map_err(|_|"Invalid UUID")?;}
    let input=json!({"runId":run,"id":id,"opId":op,"automatic":automatic}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String)>=tx.query_row("SELECT request,response FROM sprint_release_operations WHERE id=?",[op],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    if let Some((prior,response))=old{if prior!=input{return Err("Operation ID reused".into())}let result=serde_json::from_str(&response).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;return Ok(result)}
    let running:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_runs WHERE id=? AND state='running' AND json_extract(payload,'$.protocol')=2)",[run],|r|r.get(0)).map_err(|e|e.to_string())?;if !running{return Err("Sprint is not running".into())}
    let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_releases WHERE state IN ('queued','publishing','attention'))",[],|r|r.get(0)).map_err(|e|e.to_string())?;if active{return Err("Another release is active".into())}
    if automatic{let pending:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_runs WHERE run_id=? AND state<>'integrated')",[run],|r|r.get(0)).map_err(|e|e.to_string())?;if pending{return Err("Items are not all integrated".into())}}
    let head:Option<String>=tx.query_row("SELECT commit_hash FROM sprint_integration_heads WHERE run_id=?",[run],|r|r.get(0)).optional().map_err(|e|e.to_string())?;let head=head.ok_or("Integration head unavailable")?;
    let items:Vec<String>={let mut q=tx.prepare("SELECT id FROM sprint_item_runs WHERE run_id=? AND state='integrated' AND COALESCE(json_extract(payload,'$.published'),0)=0 ORDER BY priority").map_err(|e|e.to_string())?;let rows=q.query_map([run],|r|r.get(0)).map_err(|e|e.to_string())?;rows.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?};
    if items.is_empty(){return Err("No unpublished integrated items".into())}
    let items_json=serde_json::to_string(&items).map_err(|e|e.to_string())?;
    tx.execute("INSERT INTO sprint_item_releases(id,run_id,commit_hash,state,item_ids) VALUES(?,?,?,'queued',?)",params![id,run,head,items_json]).map_err(|e|e.to_string())?;
    let result=json!({"id":id,"runId":run,"commit":head,"state":"queued","itemIds":items});tx.execute("INSERT INTO sprint_release_operations VALUES(?,?,?)",params![op,input,result.to_string()]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(result)
}

/// Claiming never steals expired publication work; external effects may have occurred.
pub fn claim(db:&mut Connection,id:&str,worker:&str,now:i64,ttl:i64)->Result<(),String>{
    for value in [id,worker]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}if now<0||!(10_000..=300_000).contains(&ttl){return Err("Invalid lease".into())}let until=now.checked_add(ttl).ok_or("Invalid lease")?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let row:Option<(String,Option<String>,Option<i64>)>=tx.query_row("SELECT state,worker_id,lease_until FROM sprint_item_releases WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    let (state,owner,expiry)=row.ok_or("Release not found")?;
    if state=="publishing"{if owner.as_deref()!=Some(worker)||expiry.is_none_or(|v|v<=now){return Err("Release outcome uncertain; reconcile first".into())}}else if state!="queued"{return Err("Release is not queued".into())}
    tx.execute("UPDATE sprint_item_releases SET state='publishing',worker_id=?,lease_until=? WHERE id=?",params![worker,until,id]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Persist the tested APK identity before upload; a retry cannot change it.
pub fn prepare(db:&mut Connection,id:&str,worker:&str,now:i64,commit:&str,version:i64,sha:&str)->Result<(),String>{
    for value in [id,worker]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    if now<0||version<=1||version>2_100_000_000||sha.len()!=64||!sha.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b)){return Err("Invalid APK receipt".into())}
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let row:Option<(String,Option<i64>,Option<String>)>=tx.query_row("SELECT commit_hash,version_code,sha256 FROM sprint_item_releases WHERE id=? AND state='publishing' AND worker_id=? AND lease_until>?",params![id,worker,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    let (actual,previous_version,previous_sha)=row.ok_or("Release lease expired")?;if actual!=commit{return Err("Release commit changed".into())}
    if previous_version.is_some()&&(previous_version!=Some(version)||previous_sha.as_deref()!=Some(sha)){return Err("Release receipt changed".into())}
    tx.execute("UPDATE sprint_item_releases SET version_code=?,sha256=? WHERE id=?",params![version,sha,id]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Mark exactly the frozen items published only after the matching APK exists.
pub fn finish(db:&mut Connection,id:&str,worker:&str,now:i64,op:&str)->Result<(),String>{
    for value in [id,worker,op]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}if now<0{return Err("Invalid time".into())}
    let input=json!({"action":"finish","id":id,"workerId":worker,"opId":op}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String)>=tx.query_row("SELECT request,response FROM sprint_release_operations WHERE id=?",[op],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    if let Some((prior,_))=old{if prior!=input{return Err("Operation ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let row:Option<(String,String,Option<i64>,Option<String>)>=tx.query_row("SELECT run_id,item_ids,version_code,sha256 FROM sprint_item_releases WHERE id=? AND state='publishing' AND worker_id=? AND lease_until>?",params![id,worker,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|e|e.to_string())?;
    let (run,raw,version,sha)=row.ok_or("Release lease expired")?;let version=version.ok_or("APK receipt missing")?;let sha=sha.ok_or("APK receipt missing")?;
    let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM apk_releases WHERE version_code=? AND sha256=? AND run_id=?)",params![version,sha,id],|r|r.get(0)).map_err(|e|e.to_string())?;if !exists{return Err("APK is not published".into())}
    let items:Vec<String>=serde_json::from_str(&raw).map_err(|e|e.to_string())?;if items.is_empty(){return Err("Empty release".into())}
    for item in items{let changed=tx.execute("UPDATE sprint_item_runs SET payload=json_set(payload,'$.published',json('true'),'$.releaseVersion',?),revision=revision+1 WHERE id=? AND run_id=? AND state='integrated' AND COALESCE(json_extract(payload,'$.published'),0)=0",params![version,item,run]).map_err(|e|e.to_string())?;if changed!=1{return Err("Release item changed".into())}}
    let outstanding:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_runs WHERE run_id=? AND (state<>'integrated' OR COALESCE(json_extract(payload,'$.published'),0)=0))",[&run],|r|r.get(0)).map_err(|e|e.to_string())?;
    if !outstanding{let changed=tx.execute("UPDATE sprint_runs SET state='done',revision=revision+1 WHERE id=? AND state='running' AND json_extract(payload,'$.protocol')=2",[&run]).map_err(|e|e.to_string())?;if changed!=1{return Err("Sprint state changed".into())}}
    tx.execute("UPDATE sprint_item_releases SET state='done',worker_id=NULL,lease_until=NULL WHERE id=?",[id]).map_err(|e|e.to_string())?;
    tx.execute("INSERT INTO sprint_release_operations VALUES(?,?,?)",params![op,input,"{}"] ).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

#[cfg(test)] mod tests{
    use super::*;
    #[test] fn partial_release_freezes_items_and_expired_claim_is_not_replayed(){
        let mut db=Connection::open_in_memory().unwrap();crate::sprint_items::init(&db).unwrap();init(&db).unwrap();db.execute_batch("CREATE TABLE sprint_runs(id TEXT PRIMARY KEY,state TEXT,revision INTEGER,payload TEXT);").unwrap();
        let run=uuid::Uuid::new_v4().to_string();let first=uuid::Uuid::new_v4().to_string();let second=uuid::Uuid::new_v4().to_string();let release=uuid::Uuid::new_v4().to_string();let op=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_runs VALUES(?,'running',1,'{\"protocol\":2}')",[&run]).unwrap();
        db.execute("INSERT INTO sprint_integration_heads VALUES(?,?)",params![run,"a".repeat(40)]).unwrap();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,?,'a',1,1,'integrated'),(?,?,'b',2,1,'queued')",params![first,run,second,run]).unwrap();
        assert!(request(&mut db,&run,&release,&op,true).is_err());let snapshot=request(&mut db,&run,&release,&op,false).unwrap();assert_eq!(snapshot["itemIds"].as_array().unwrap().len(),1);assert_eq!(request(&mut db,&run,&release,&op,false).unwrap(),snapshot);assert!(request(&mut db,&run,&release,&op,true).is_err());
        db.execute("UPDATE sprint_item_runs SET state='integrated' WHERE id=?",[&second]).unwrap();assert_eq!(snapshot["itemIds"][0],first);
        claim(&mut db,&release,&worker,1000,10_000).unwrap();claim(&mut db,&release,&worker,1001,10_000).unwrap();assert!(claim(&mut db,&release,&uuid::Uuid::new_v4().to_string(),1002,10_000).is_err());assert!(claim(&mut db,&release,&worker,11_001,10_000).is_err());
    }
    #[test] fn uncertain_release_blocks_another_publication(){
        let mut db=Connection::open_in_memory().unwrap();crate::sprint_items::init(&db).unwrap();init(&db).unwrap();db.execute_batch("CREATE TABLE sprint_runs(id TEXT PRIMARY KEY,state TEXT,revision INTEGER,payload TEXT);").unwrap();
        let run=uuid::Uuid::new_v4().to_string();let item=uuid::Uuid::new_v4().to_string();let release=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_runs VALUES(?,'running',1,'{\"protocol\":2}')",[&run]).unwrap();db.execute("INSERT INTO sprint_integration_heads VALUES(?,?)",params![run,"a".repeat(40)]).unwrap();db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,?,'a',1,1,'integrated')",params![item,run]).unwrap();
        request(&mut db,&run,&release,&uuid::Uuid::new_v4().to_string(),true).unwrap();claim(&mut db,&release,&worker,1000,10_000).unwrap();
        assert!(require_attention(&db,&release,&uuid::Uuid::new_v4().to_string(),1001).is_err());require_attention(&db,&release,&worker,1001).unwrap();require_attention(&db,&release,&worker,1002).unwrap();
        assert_eq!(list(&db,&run).unwrap()["releases"][0]["state"],"attention");assert!(request(&mut db,&run,&uuid::Uuid::new_v4().to_string(),&uuid::Uuid::new_v4().to_string(),true).is_err());assert!(crate::sprint_items::next_actions(&db).unwrap()["automaticReleaseRun"].is_null());
    }
    #[test] fn apk_receipt_fences_upload_and_marks_only_snapshotted_items(){
        use sha2::{Digest,Sha256};
        let mut db=Connection::open_in_memory().unwrap();crate::sprint_items::init(&db).unwrap();crate::apk_release::init(&db).unwrap();init(&db).unwrap();db.execute_batch("CREATE TABLE sprint_runs(id TEXT PRIMARY KEY,state TEXT,revision INTEGER,payload TEXT);").unwrap();
        let run=uuid::Uuid::new_v4().to_string();let first=uuid::Uuid::new_v4().to_string();let second=uuid::Uuid::new_v4().to_string();let release=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let op=uuid::Uuid::new_v4().to_string();let base="a".repeat(40);let apk=b"PK\x03\x04fixture";let hash=format!("{:x}",Sha256::digest(apk));
        db.execute("INSERT INTO sprint_runs VALUES(?,'running',1,'{\"protocol\":2}')",[&run]).unwrap();
        db.execute("INSERT INTO sprint_integration_heads VALUES(?,?)",params![run,base]).unwrap();db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,?,'a',1,1,'integrated'),(?,?,'b',2,1,'queued')",params![first,run,second,run]).unwrap();
        request(&mut db,&run,&release,&uuid::Uuid::new_v4().to_string(),false).unwrap();claim(&mut db,&release,&worker,1000,10_000).unwrap();
        assert!(crate::apk_release::publish_items(&mut db,&release,&worker,1001,2,"v2",&hash,apk).is_err());
        prepare(&mut db,&release,&worker,1001,&base,2,&hash).unwrap();prepare(&mut db,&release,&worker,1002,&base,2,&hash).unwrap();assert!(prepare(&mut db,&release,&worker,1002,&base,3,&hash).is_err());
        assert!(finish(&mut db,&release,&worker,1003,&op).is_err());crate::apk_release::publish_items(&mut db,&release,&worker,1003,2,"v2",&hash,apk).unwrap();
        db.execute("UPDATE sprint_item_runs SET state='integrated' WHERE id=?",[&second]).unwrap();finish(&mut db,&release,&worker,1004,&op).unwrap();finish(&mut db,&release,&worker,1004,&op).unwrap();
        let one:i64=db.query_row("SELECT json_extract(payload,'$.published') FROM sprint_item_runs WHERE id=?",[first],|r|r.get(0)).unwrap();let two:Option<i64>=db.query_row("SELECT json_extract(payload,'$.published') FROM sprint_item_runs WHERE id=?",[second],|r|r.get(0)).unwrap();assert_eq!(one,1);assert_eq!(two,None);
        assert_eq!(db.query_row("SELECT state FROM sprint_runs WHERE id=?",[&run],|r|r.get::<_,String>(0)).unwrap(),"running");
        let next=uuid::Uuid::new_v4().to_string();request(&mut db,&run,&next,&uuid::Uuid::new_v4().to_string(),true).unwrap();claim(&mut db,&next,&worker,2000,10_000).unwrap();prepare(&mut db,&next,&worker,2001,&base,3,&hash).unwrap();crate::apk_release::publish_items(&mut db,&next,&worker,2002,3,"v3",&hash,apk).unwrap();finish(&mut db,&next,&worker,2003,&uuid::Uuid::new_v4().to_string()).unwrap();
        assert_eq!(db.query_row("SELECT state FROM sprint_runs WHERE id=?",[&run],|r|r.get::<_,String>(0)).unwrap(),"done");
    }
}
