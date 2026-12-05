//! Storage primitives for independent feedback-item executions.
//!
//! Kept separate from the legacy sprint runner so existing executions retain
//! their original lease and state semantics during the transition.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub fn init(db: &Connection) -> Result<(), String> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS sprint_item_runs (
        id TEXT PRIMARY KEY, run_id TEXT NOT NULL, feedback_id TEXT NOT NULL,
        priority INTEGER NOT NULL, feedback_revision INTEGER NOT NULL,
        state TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 1,
        worker_id TEXT, lease_until INTEGER, payload TEXT NOT NULL DEFAULT '{}',
        UNIQUE(run_id, feedback_id), UNIQUE(run_id, priority));
        CREATE INDEX IF NOT EXISTS sprint_item_queue ON sprint_item_runs(state, priority);
        CREATE TABLE IF NOT EXISTS sprint_item_messages (
            id TEXT PRIMARY KEY, item_id TEXT NOT NULL, author TEXT NOT NULL,
            body TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')));
        CREATE INDEX IF NOT EXISTS sprint_item_messages_item ON sprint_item_messages(item_id);
        CREATE TABLE IF NOT EXISTS sprint_item_operations(id TEXT PRIMARY KEY,request TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS sprint_integration_lock (
            slot INTEGER PRIMARY KEY CHECK(slot=1), item_id TEXT NOT NULL,
            worker_id TEXT NOT NULL, lease_until INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS sprint_integration_heads(run_id TEXT PRIMARY KEY,commit_hash TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS sprint_worker_settings(id INTEGER PRIMARY KEY CHECK(id=1),agent_limit INTEGER NOT NULL CHECK(agent_limit BETWEEN 1 AND 8));
        INSERT OR IGNORE INTO sprint_worker_settings VALUES(1,2);")
        .map_err(|e| e.to_string())
}

pub fn agent_limit(db:&Connection)->Result<i64,String>{db.query_row("SELECT agent_limit FROM sprint_worker_settings WHERE id=1",[],|r|r.get(0)).map_err(|e|e.to_string())}
pub fn set_agent_limit(db:&Connection,limit:i64)->Result<(),String>{
    if !(1..=8).contains(&limit){return Err("Kies een aantal tussen 1 en 8".into())}
    db.execute("UPDATE sprint_worker_settings SET agent_limit=? WHERE id=1",[limit]).map_err(|e|e.to_string())?;Ok(())
}

fn valid_commit(commit:&str)->bool{matches!(commit.len(),40|64)&&commit.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))}

pub fn initialize_head(db:&Connection,run:&str,commit:&str)->Result<(),String>{
    uuid::Uuid::parse_str(run).map_err(|_|"Invalid run ID")?;if !valid_commit(commit){return Err("Invalid commit".into())}
    let inserted=db.execute("INSERT OR IGNORE INTO sprint_integration_heads(run_id,commit_hash) SELECT id,? FROM sprint_runs WHERE id=? AND json_extract(payload,'$.protocol')=2",params![commit,run]).map_err(|e|e.to_string())?;
    if inserted==0{let current:Option<String>=db.query_row("SELECT commit_hash FROM sprint_integration_heads WHERE run_id=?",[run],|r|r.get(0)).optional().map_err(|e|e.to_string())?;if current.as_deref()!=Some(commit){return Err("Integration baseline changed or run missing".into())}}
    Ok(())
}
pub fn integration_head(db:&Connection,run:&str)->Result<Value,String>{
    uuid::Uuid::parse_str(run).map_err(|_|"Invalid run ID")?;
    let commit:Option<String>=db.query_row("SELECT commit_hash FROM sprint_integration_heads WHERE run_id=?",[run],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    Ok(json!({"commit":commit}))
}

/// Serialize integration across runs. An expired lock is not automatically
/// stolen: the prior process may have changed the integration worktree.
pub fn claim_integration(db:&mut Connection,item:&str,worker:&str,now:i64,ttl:i64)->Result<bool,String>{
    uuid::Uuid::parse_str(item).map_err(|_|"Invalid item ID")?;uuid::Uuid::parse_str(worker).map_err(|_|"Invalid worker ID")?;
    if now<0||!(10_000..=300_000).contains(&ttl){return Err("Invalid lease duration".into())}let expiry=now.checked_add(ttl).ok_or("Invalid lease time")?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let lock:Option<(String,String,i64)>=tx.query_row("SELECT item_id,worker_id,lease_until FROM sprint_integration_lock WHERE slot=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    if let Some((held_item,held_worker,until))=lock{
        if until<=now{return Err("Integration outcome uncertain; reconciliation required".into())}
        if held_item!=item||held_worker!=worker{tx.commit().map_err(|e|e.to_string())?;return Ok(false)}
        tx.execute("UPDATE sprint_integration_lock SET lease_until=? WHERE slot=1",[expiry]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;return Ok(true)
    }
    let ready:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_runs WHERE id=? AND state='ready_to_integrate' AND worker_id IS NULL)",[item],|r|r.get(0)).map_err(|e|e.to_string())?;
    if !ready{return Err("Item is not ready to integrate".into())}
    tx.execute("INSERT INTO sprint_integration_lock VALUES(1,?,?,?)",params![item,worker,expiry]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(true)
}

pub fn integration_context(db:&Connection,item:&str,worker:&str,now:i64)->Result<Value,String>{
    for id in [item,worker]{uuid::Uuid::parse_str(id).map_err(|_|"Invalid UUID")?;}
    let row:Option<(String,String,i64,i64,String,String)>=db.query_row("SELECT i.run_id,i.feedback_id,i.feedback_revision,i.revision,i.payload,h.commit_hash FROM sprint_item_runs i JOIN sprint_integration_heads h ON h.run_id=i.run_id JOIN sprint_integration_lock l ON l.item_id=i.id WHERE i.id=? AND i.state='ready_to_integrate' AND l.slot=1 AND l.worker_id=? AND l.lease_until>?",params![item,worker,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional().map_err(|e|e.to_string())?;
    let (run,feedback,expected,revision,raw,head)=row.ok_or("Integration lease expired or item changed")?;
    let actual:Option<i64>=db.query_row("SELECT revision FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[&feedback],|r|r.get(0)).optional().map_err(|e|e.to_string())?;if actual!=Some(expected){return Err("Feedback changed".into())}
    let payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    if !payload["buildCommit"].as_str().is_some_and(valid_commit)||!payload["buildBase"].as_str().is_some_and(valid_commit){return Err("Build receipt missing".into())}
    let mut comments=Vec::new();let mut cursor=0;loop{let page=messages(db,item,cursor)?;let batch=page["comments"].as_array().ok_or("Invalid messages")?;if comments.len()+batch.len()>10000{return Err("Too many item comments".into())}comments.extend(batch.iter().cloned());match page["nextCursor"].as_i64(){Some(next)=>cursor=next,None=>break}}
    Ok(json!({"id":item,"runId":run,"feedbackId":feedback,"revision":revision,"head":head,"buildCommit":payload["buildCommit"],"buildBase":payload["buildBase"],"plan":payload["plan"],"items":[{"id":feedback,"payload":payload["feedback"]}],"comments":comments}))
}

/// Record a definite integration failure only while the same lease is held.
pub fn fail_integration(db:&mut Connection,item:&str,worker:&str,now:i64,revision:i64,message_id:&str,text:&str)->Result<(),String>{
    for id in [item,worker,message_id]{uuid::Uuid::parse_str(id).map_err(|_|"Invalid UUID")?;}
    if now<0||revision<1||text.trim().is_empty()||text.chars().count()>2000{return Err("Invalid failure report".into())}
    let encoded=json!({"kind":"failure","text":text}).to_string();let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String,String)>=tx.query_row("SELECT item_id,author,body FROM sprint_item_messages WHERE id=?",[message_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    if let Some((old_item,author,body))=old{if old_item!=item||author!="agent"||body!=encoded{return Err("Message ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let changed=tx.execute("UPDATE sprint_item_runs SET state='failed',revision=revision+1 WHERE id=? AND revision=? AND state='ready_to_integrate' AND EXISTS(SELECT 1 FROM sprint_integration_lock WHERE slot=1 AND item_id=? AND worker_id=? AND lease_until>?)",params![item,revision,item,worker,now]).map_err(|e|e.to_string())?;
    if changed!=1{return Err("Integration lease or item revision changed".into())}
    tx.execute("INSERT INTO sprint_item_messages(id,item_id,author,body) VALUES(?,?,'agent',?)",params![message_id,item,encoded]).map_err(|e|e.to_string())?;
    tx.execute("DELETE FROM sprint_integration_lock WHERE slot=1 AND item_id=? AND worker_id=?",params![item,worker]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Commit the tested integration receipt and feedback status together. The
/// caller must have verified the combined tree before submitting the receipt.
pub fn finish_integration(db:&mut Connection,item:&str,worker:&str,now:i64,revision:i64,base:&str,commit:&str,op:&str)->Result<(),String>{
    for id in [item,worker,op]{uuid::Uuid::parse_str(id).map_err(|_|"Invalid UUID")?;}
    if now<0||revision<1||!valid_commit(base)||!valid_commit(commit)||base==commit{return Err("Invalid integration receipt".into())}
    let request=json!({"action":"integrated","itemId":item,"workerId":worker,"revision":revision,"base":base,"commit":commit}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<String>=tx.query_row("SELECT request FROM sprint_item_operations WHERE id=?",[op],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if let Some(previous)=old{if previous!=request{return Err("Operation ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let held:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_integration_lock WHERE slot=1 AND item_id=? AND worker_id=? AND lease_until>?)",params![item,worker,now],|r|r.get(0)).map_err(|e|e.to_string())?;if !held{return Err("Integration lease expired".into())}
    let row:Option<(String,String,i64)>=tx.query_row("SELECT run_id,feedback_id,feedback_revision FROM sprint_item_runs WHERE id=? AND state='ready_to_integrate' AND revision=?",params![item,revision],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    let (run,feedback,expected)=row.ok_or("Item revision or state changed")?;
    let head:Option<String>=tx.query_row("SELECT commit_hash FROM sprint_integration_heads WHERE run_id=?",[&run],|r|r.get(0)).optional().map_err(|e|e.to_string())?;if head.as_deref()!=Some(base){return Err("Integration baseline changed".into())}
    let row:Option<(i64,String)>=tx.query_row("SELECT revision,payload FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[&feedback],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    let (actual,raw)=row.ok_or("Feedback missing")?;if actual!=expected{return Err("Feedback changed".into())}
    let mut payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;if !payload.is_object(){return Err("Invalid feedback".into())}payload["status"]=json!("done");let next=actual.checked_add(1).ok_or("Feedback revision overflow")?;
    tx.execute("UPDATE entities SET revision=?,payload=? WHERE id=?",params![next,payload.to_string(),feedback]).map_err(|e|e.to_string())?;
    let record=json!({"entityId":feedback,"kind":"feedback","payload":payload,"revision":next,"deleted":false});
    tx.execute("INSERT INTO changes(entity,record) VALUES(?,?)",params![feedback,record.to_string()]).map_err(|e|e.to_string())?;
    tx.execute("INSERT INTO change_times(seq,created_at) VALUES(?,?)",params![tx.last_insert_rowid(),chrono::Utc::now().to_rfc3339()]).map_err(|e|e.to_string())?;
    crate::live_store::office(&tx)?;
    tx.execute("UPDATE sprint_integration_heads SET commit_hash=? WHERE run_id=?",params![commit,run]).map_err(|e|e.to_string())?;
    tx.execute("UPDATE sprint_item_runs SET state='integrated',revision=revision+1,payload=json_set(payload,'$.integrationCommit',?,'$.published',json('false')) WHERE id=?",params![commit,item]).map_err(|e|e.to_string())?;
    tx.execute("DELETE FROM sprint_integration_lock WHERE slot=1",[]).map_err(|e|e.to_string())?;
    tx.execute("INSERT INTO sprint_item_operations VALUES(?,?)",params![op,request]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Start a v2 sprint and freeze its open items in the same transaction.
/// Legacy work must finish before the new protocol starts.
pub fn start(db:&mut Connection,id:&str,sprint:&str,op:&str,planning_revision:i64)->Result<Value,String>{
    for value in [id,sprint,op]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    let request=json!({"action":"start-items-v2","id":id,"sprintId":sprint,"opId":op,"planningRevision":planning_revision}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String)>=tx.query_row("SELECT request,response FROM sprint_run_operations WHERE id=?",[op],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    if let Some((previous,response))=old{if previous!=request{return Err("Operation ID reused".into())}let result=serde_json::from_str(&response).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;return Ok(result)}
    let pending:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_runs WHERE state NOT IN ('done','failed'))",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if pending{return Err("Existing sprint execution must finish first".into())}
    let (revision,raw):(i64,String)=tx.query_row("SELECT revision,plan FROM feedback_planning WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|e|e.to_string())?;
    if revision!=planning_revision{return Err("Sprint planning changed".into())}
    let planning:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let entry=planning["sprints"].as_array().and_then(|s|s.iter().find(|x|x["id"]==sprint)).ok_or("Sprint not found")?;
    if entry["archived"]==true{return Err("Sprint archived".into())}
    let members=entry["items"].as_array().filter(|x|!x.is_empty()&&x.len()<=1000).ok_or("Invalid sprint items")?;
    let mut snapshots=Vec::new();let mut item_rows=Vec::new();
    for (priority,member) in members.iter().enumerate(){
        let feedback=member.as_str().ok_or("Invalid feedback identity")?;
        let (item_revision,raw):(i64,String)=tx.query_row("SELECT revision,payload FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|"Feedback missing")?;
        let item:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
        if item["status"].as_str().unwrap_or("open")=="done"{continue}
        snapshots.push(json!({"id":feedback,"revision":item_revision}));item_rows.push((uuid::Uuid::new_v4().to_string(),feedback.to_owned(),priority as i64+1,item_revision,item));
    }
    if item_rows.is_empty(){return Err("Sprint has no open feedback".into())}
    let payload=json!({"protocol":2,"planningRevision":revision,"items":snapshots});
    tx.execute("INSERT INTO sprint_runs VALUES(?,?,1,'running',?)",params![id,sprint,payload.to_string()]).map_err(|e|e.to_string())?;
    for (item,feedback,priority,rev,snapshot) in &item_rows{tx.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,payload) VALUES(?,?,?,?,?,'queued',?)",params![item,id,feedback,priority,rev,json!({"feedback":snapshot}).to_string()]).map_err(|e|e.to_string())?;}
    let result=json!({"id":id,"sprintId":sprint,"state":"running","revision":1,"payload":payload});
    tx.execute("INSERT INTO sprint_run_operations VALUES(?,?,?)",params![op,request,result.to_string()]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(result)
}

/// Capture open items from a frozen run in one transaction. Replays return the
/// original identities; a changed feedback revision aborts the entire capture.
/// This is deliberately not called for legacy runs during migration.
pub fn capture(db:&mut Connection,run:&str)->Result<Vec<String>,String>{
    uuid::Uuid::parse_str(run).map_err(|_|"Invalid run ID")?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let previous:Vec<String>={let mut q=tx.prepare("SELECT id FROM sprint_item_runs WHERE run_id=? ORDER BY priority").map_err(|e|e.to_string())?;let rows=q.query_map([run],|r|r.get(0)).map_err(|e|e.to_string())?;rows.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?};
    if !previous.is_empty(){tx.commit().map_err(|e|e.to_string())?;return Ok(previous)}
    let raw:String=tx.query_row("SELECT payload FROM sprint_runs WHERE id=?",[run],|r|r.get(0)).map_err(|_|"Run not found")?;
    let payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let items=payload["items"].as_array().filter(|v|!v.is_empty()).ok_or("Missing feedback snapshot")?;
    let mut ids=Vec::new();
    for (priority,item) in items.iter().enumerate(){
        let feedback=item["id"].as_str().ok_or("Invalid feedback snapshot")?;
        let expected=item["revision"].as_i64().filter(|n|*n>0).ok_or("Invalid feedback revision")?;
        let (actual,raw):(i64,String)=tx.query_row("SELECT revision,payload FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|"Feedback missing")?;
        if actual!=expected{return Err("Feedback changed".into())}
        let snapshot:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
        if snapshot["status"].as_str().unwrap_or("open")=="done" {continue}
        let id=uuid::Uuid::new_v4().to_string();
        tx.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,payload) VALUES(?,?,?,?,?,'queued',?)",params![id,run,feedback,(priority+1) as i64,expected,json!({"feedback":snapshot}).to_string()]).map_err(|e|e.to_string())?;
        ids.push(id);
    }
    if ids.is_empty(){return Err("No open feedback".into())}
    tx.commit().map_err(|e|e.to_string())?;Ok(ids)
}

pub fn list(db:&Connection,run:&str)->Result<Value,String>{
    uuid::Uuid::parse_str(run).map_err(|_|"Invalid run ID")?;
    let mut q=db.prepare("SELECT id,feedback_id,priority,feedback_revision,state,revision,payload,lease_until,(SELECT lease_until FROM sprint_integration_lock l WHERE l.item_id=sprint_item_runs.id AND l.slot=1) FROM sprint_item_runs WHERE run_id=? ORDER BY priority LIMIT 1001").map_err(|e|e.to_string())?;
    let mut rows=q.query([run]).map_err(|e|e.to_string())?;let mut items=Vec::new();
    while let Some(row)=rows.next().map_err(|e|e.to_string())?{
        if items.len()==1000{return Err("Too many items".into())}
        let raw:String=row.get(6).map_err(|e|e.to_string())?;
        let state:String=row.get(4).map_err(|e|e.to_string())?;let lease:Option<i64>=row.get(7).map_err(|e|e.to_string())?;let integration:Option<i64>=row.get(8).map_err(|e|e.to_string())?;let now=chrono::Utc::now().timestamp_millis();
        let worker_active=if matches!(state.as_str(),"planning"|"building"){Some(lease.is_some_and(|v|v>now))}else{None};
        items.push(json!({"id":row.get::<_,String>(0).map_err(|e|e.to_string())?,"feedbackId":row.get::<_,String>(1).map_err(|e|e.to_string())?,"priority":row.get::<_,i64>(2).map_err(|e|e.to_string())?,"feedbackRevision":row.get::<_,i64>(3).map_err(|e|e.to_string())?,"state":state,"revision":row.get::<_,i64>(5).map_err(|e|e.to_string())?,"payload":serde_json::from_str::<Value>(&raw).map_err(|e|e.to_string())?,"workerActive":worker_active,"integrationUncertain":integration.is_some_and(|v|v<=now)}));
    }Ok(json!({"items":items}))
}

/// A read-only hint for the coordinator. Claim operations remain authoritative.
pub fn next_actions(db:&Connection)->Result<Value,String>{
    let ready:Option<String>=db.query_row("SELECT id FROM sprint_item_runs WHERE state='ready_to_integrate' ORDER BY rowid LIMIT 1",[],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    let release:Option<String>=db.query_row("SELECT id FROM sprint_item_releases WHERE state='queued' ORDER BY rowid LIMIT 1",[],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    let automatic:Option<String>=db.query_row("SELECT r.id FROM sprint_runs r WHERE r.state='running' AND json_extract(r.payload,'$.protocol')=2 AND EXISTS(SELECT 1 FROM sprint_item_runs i WHERE i.run_id=r.id AND i.state='integrated' AND COALESCE(json_extract(i.payload,'$.published'),0)=0) AND NOT EXISTS(SELECT 1 FROM sprint_item_runs i WHERE i.run_id=r.id AND i.state<>'integrated') AND NOT EXISTS(SELECT 1 FROM sprint_item_releases x WHERE x.state IN ('queued','publishing','attention')) ORDER BY r.rowid LIMIT 1",[],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    Ok(json!({"readyItem":ready,"queuedRelease":release,"automaticReleaseRun":automatic,"agentLimit":agent_limit(db)?}))
}

pub fn messages(db:&Connection,item:&str,after:i64)->Result<Value,String>{
    uuid::Uuid::parse_str(item).map_err(|_|"Invalid item ID")?;if after<0{return Err("Invalid cursor".into())}
    let mut q=db.prepare("SELECT rowid,id,author,body,created_at FROM sprint_item_messages WHERE item_id=? AND rowid>? ORDER BY rowid LIMIT 201").map_err(|e|e.to_string())?;
    let mut rows=q.query(params![item,after]).map_err(|e|e.to_string())?;let mut messages=Vec::new();let mut next=None;
    while let Some(row)=rows.next().map_err(|e|e.to_string())?{if messages.len()==200{next=messages.last().and_then(|v:&Value|v["sequence"].as_i64());break}let raw:String=row.get(3).map_err(|e|e.to_string())?;messages.push(json!({"sequence":row.get::<_,i64>(0).map_err(|e|e.to_string())?,"id":row.get::<_,String>(1).map_err(|e|e.to_string())?,"author":row.get::<_,String>(2).map_err(|e|e.to_string())?,"body":serde_json::from_str::<Value>(&raw).map_err(|e|e.to_string())?,"createdAt":row.get::<_,String>(4).map_err(|e|e.to_string())?}));}
    Ok(json!({"comments":messages,"nextCursor":next}))
}

pub fn get_claimed(db:&Connection,item:&str,worker:&str,now:i64)->Result<Value,String>{
    uuid::Uuid::parse_str(item).map_err(|_|"Invalid item ID")?;uuid::Uuid::parse_str(worker).map_err(|_|"Invalid worker ID")?;
    let row:Option<(String,String,i64,i64,String,i64,String)>=db.query_row("SELECT run_id,feedback_id,priority,feedback_revision,state,revision,payload FROM sprint_item_runs WHERE id=? AND worker_id=? AND lease_until>?",params![item,worker,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional().map_err(|e|e.to_string())?;
    let (run,feedback,priority,feedback_revision,state,revision,raw)=row.ok_or("Item lease expired or owned by another worker")?;
    Ok(json!({"id":item,"runId":run,"feedbackId":feedback,"priority":priority,"feedbackRevision":feedback_revision,"state":state,"revision":revision,"payload":serde_json::from_str::<Value>(&raw).map_err(|e|e.to_string())?}))
}

/// The agent receives a consistent item snapshot, its own comments and the
/// frozen feedback only while the lease and feedback revision remain valid.
pub fn context(db:&mut Connection,item:&str,worker:&str,now:i64)->Result<Value,String>{
    let tx=db.transaction().map_err(|e|e.to_string())?;
    let claimed=get_claimed(&tx,item,worker,now)?;
    if !matches!(claimed["state"].as_str(),Some("planning"|"building")){return Err("Item phase changed".into())}
    let feedback=claimed["feedbackId"].as_str().ok_or("Invalid feedback")?;
    let current:Option<i64>=tx.query_row("SELECT revision FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if current!=claimed["feedbackRevision"].as_i64(){return Err("Feedback changed".into())}
    let mut comments=Vec::new();let mut cursor=0;
    loop{let page=messages(&tx,item,cursor)?;let batch=page["comments"].as_array().ok_or("Invalid messages")?;if comments.len()+batch.len()>10000{return Err("Too many item comments".into())}comments.extend(batch.iter().cloned());match page["nextCursor"].as_i64(){Some(next)=>cursor=next,None=>break}}
    let result=json!({"item":claimed,"items":[{"id":feedback,"revision":current,"payload":claimed["payload"]["feedback"]}],"comments":comments});
    tx.commit().map_err(|e|e.to_string())?;Ok(result)
}

/// Atomically claim the highest-priority queued item, up to the configured limit.
/// Expired leases are never silently reclaimed: the caller must reconcile them.
pub fn claim(db: &mut Connection, worker: &str, now: i64, ttl: i64) -> Result<Option<String>, String> {
    uuid::Uuid::parse_str(worker).map_err(|_| "Invalid worker ID")?;
    if now < 0 || !(10_000..=300_000).contains(&ttl) { return Err("Invalid lease duration".into()); }
    let expiry = now.checked_add(ttl).ok_or("Invalid lease time")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let held:Option<(String,i64)>=tx.query_row("SELECT id,lease_until FROM sprint_item_runs WHERE worker_id=?",[worker],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    if let Some((id,until))=held{
        if until<=now{return Err("Item lease expired; reconciliation required".into())}
        tx.execute("UPDATE sprint_item_runs SET lease_until=? WHERE id=?",params![expiry,id]).map_err(|e|e.to_string())?;
        tx.commit().map_err(|e|e.to_string())?;return Ok(Some(id))
    }
    let active: i64 = tx.query_row("SELECT COUNT(*) FROM sprint_item_runs WHERE worker_id IS NOT NULL", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if active >= agent_limit(&tx)? { tx.commit().map_err(|e| e.to_string())?; return Ok(None); }
    let id: Option<String> = tx.query_row("SELECT id FROM sprint_item_runs WHERE state IN ('queued','building_ready') AND worker_id IS NULL ORDER BY priority,rowid LIMIT 1", [], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    if let Some(ref id) = id {
        tx.execute("UPDATE sprint_item_runs SET worker_id=?,lease_until=?,revision=revision+1 WHERE id=?", params![worker, expiry, id]).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(id)
}

/// Renew only an unexpired lease held by the same worker.
pub fn renew(db: &Connection, id: &str, worker: &str, now: i64, ttl: i64) -> Result<(), String> {
    uuid::Uuid::parse_str(worker).map_err(|_| "Invalid worker ID")?;
    if now < 0 || !(10_000..=300_000).contains(&ttl) { return Err("Invalid lease duration".into()); }
    let expiry=now.checked_add(ttl).ok_or("Invalid lease time")?;
    let changed=db.execute("UPDATE sprint_item_runs SET lease_until=? WHERE id=? AND worker_id=? AND lease_until>?",params![expiry,id,worker,now]).map_err(|e|e.to_string())?;
    if changed != 1 { return Err("Item lease expired or owned by another worker".into()); }
    Ok(())
}

/// A worker may only advance its own unexpired item at its observed revision.
/// Waiting states release the worker slot in the same transaction.
pub fn transition(db: &mut Connection, id: &str, worker: &str, now: i64, revision: i64, next: &str) -> Result<(), String> {
    uuid::Uuid::parse_str(worker).map_err(|_| "Invalid worker ID")?;
    if now < 0 || revision < 1 { return Err("Invalid transition".into()); }
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let state:Option<String>=tx.query_row("SELECT state FROM sprint_item_runs WHERE id=? AND worker_id=? AND lease_until>? AND revision=?",params![id,worker,now,revision],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    let state=state.ok_or("Item lease or revision changed")?;
    if !matches!((state.as_str(),next), ("queued","planning")|("building_ready","building")|("planning","awaiting_answers")|("building","awaiting_answers")|("planning","failed")|("building","failed")) {
        return Err("Invalid item transition".into());
    }
    let release=matches!(next,"awaiting_answers"|"awaiting_approval"|"ready_to_integrate"|"failed");
    tx.execute("UPDATE sprint_item_runs SET state=?,revision=revision+1,worker_id=CASE WHEN ? THEN NULL ELSE worker_id END,lease_until=CASE WHEN ? THEN NULL ELSE lease_until END WHERE id=?",params![next,release,release,id]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e|e.to_string())?; Ok(())
}

/// Record a completed isolated branch; integration will separately test the
/// combined tree. The receipt is replayable but cannot change its commit.
pub fn complete_build(db:&mut Connection,id:&str,worker:&str,now:i64,revision:i64,base:&str,commit:&str,op:&str)->Result<(),String>{
    for value in [id,worker,op]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    if now<0||revision<1||!valid_commit(base)||!valid_commit(commit)||base==commit{return Err("Invalid build receipt".into())}
    let input=json!({"action":"complete-build","itemId":id,"workerId":worker,"revision":revision,"base":base,"commit":commit}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<String>=tx.query_row("SELECT request FROM sprint_item_operations WHERE id=?",[op],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if let Some(prior)=old{if prior!=input{return Err("Operation ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let row:Option<(String,i64,String)>=tx.query_row("SELECT feedback_id,feedback_revision,payload FROM sprint_item_runs WHERE id=? AND state='building' AND revision=? AND worker_id=? AND lease_until>?",params![id,revision,worker,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    let (feedback,expected,raw)=row.ok_or("Item lease or revision changed")?;let payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let actual:Option<i64>=tx.query_row("SELECT revision FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if actual!=Some(expected){return Err("Feedback changed".into())}
    let digest=format!("{:x}",Sha256::digest(serde_json::to_vec(&payload["plan"]).map_err(|e|e.to_string())?));
    if payload["planHash"].as_str()!=Some(digest.as_str())||payload["approvedPlanHash"].as_str()!=Some(digest.as_str())||payload["plan"]["baseCommit"].as_str()!=Some(base){return Err("Approved plan changed".into())}
    tx.execute("UPDATE sprint_item_runs SET state='ready_to_integrate',revision=revision+1,worker_id=NULL,lease_until=NULL,payload=json_set(payload,'$.buildBase',?,'$.buildCommit',?) WHERE id=?",params![base,commit,id]).map_err(|e|e.to_string())?;
    tx.execute("INSERT INTO sprint_item_operations VALUES(?,?)",params![op,input]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Store the exact plan that will be presented for approval.
pub fn submit_plan(db:&mut Connection,id:&str,worker:&str,now:i64,revision:i64,plan:&Value,op:&str)->Result<String,String>{
    uuid::Uuid::parse_str(worker).map_err(|_|"Invalid worker ID")?;uuid::Uuid::parse_str(op).map_err(|_|"Invalid operation ID")?;
    if now<0 || revision<1 || !plan.is_object() || plan["text"].as_str().is_none_or(|s|s.trim().is_empty()||s.chars().count()>100_000) {return Err("Invalid plan".into())}
    let encoded=serde_json::to_vec(plan).map_err(|e|e.to_string())?;let hash=format!("{:x}",Sha256::digest(&encoded));
    let encoded=String::from_utf8(encoded).map_err(|e|e.to_string())?;
    let request=json!({"action":"submit-plan","itemId":id,"workerId":worker,"revision":revision,"plan":plan}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let prior:Option<String>=tx.query_row("SELECT request FROM sprint_item_operations WHERE id=?",[op],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if let Some(prior)=prior{if prior!=request{return Err("Operation ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(hash)}
    let changed=tx.execute("UPDATE sprint_item_runs SET state='awaiting_approval',revision=revision+1,payload=json_set(payload,'$.plan',json(?),'$.planHash',?),worker_id=NULL,lease_until=NULL WHERE id=? AND state='planning' AND worker_id=? AND lease_until>? AND revision=?",params![encoded,hash,id,worker,now,revision]).map_err(|e|e.to_string())?;
    if changed!=1{return Err("Item lease or revision changed".into())}tx.execute("INSERT INTO sprint_item_operations VALUES(?,?)",params![op,request]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(hash)
}

/// Approval is bound to both the exact plan and the feedback revision.
pub fn approve(db:&mut Connection,id:&str,revision:i64,expected_hash:&str,op:&str)->Result<(),String>{
    uuid::Uuid::parse_str(op).map_err(|_|"Invalid operation ID")?;
    let request=json!({"action":"approve","itemId":id,"revision":revision,"planHash":expected_hash}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<String>=tx.query_row("SELECT request FROM sprint_item_operations WHERE id=?",[op],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if let Some(old)=old{if old!=request{return Err("Operation ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let row:Option<(String,i64,String)>=tx.query_row("SELECT feedback_id,feedback_revision,payload FROM sprint_item_runs WHERE id=? AND revision=? AND state='awaiting_approval'",params![id,revision],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    let (feedback,expected,raw)=row.ok_or("Item revision or state changed")?;
    let payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let digest=format!("{:x}",Sha256::digest(serde_json::to_vec(&payload["plan"]).map_err(|e|e.to_string())?));
    if payload["planHash"].as_str()!=Some(expected_hash)||digest!=expected_hash{return Err("Plan changed".into())}
    let actual:Option<i64>=tx.query_row("SELECT revision FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if actual!=Some(expected){return Err("Feedback changed".into())}
    tx.execute("UPDATE sprint_item_runs SET state='building_ready',revision=revision+1,payload=json_set(payload,'$.approvedPlanHash',?) WHERE id=?",params![expected_hash,id]).map_err(|e|e.to_string())?;
    tx.execute("INSERT INTO sprint_item_operations VALUES(?,?)",params![op,request]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Record questions and release only this item's lease in one transaction.
pub fn ask(db:&mut Connection,item:&str,worker:&str,now:i64,revision:i64,message_id:&str,body:&Value)->Result<(),String>{
    ask_inner(db,item,worker,now,revision,message_id,body,false)
}
pub fn ask_integration(db:&mut Connection,item:&str,worker:&str,now:i64,revision:i64,message_id:&str,body:&Value)->Result<(),String>{
    ask_inner(db,item,worker,now,revision,message_id,body,true)
}
fn ask_inner(db:&mut Connection,item:&str,worker:&str,now:i64,revision:i64,message_id:&str,body:&Value,integration:bool)->Result<(),String>{
    uuid::Uuid::parse_str(message_id).map_err(|_|"Invalid message ID")?;uuid::Uuid::parse_str(worker).map_err(|_|"Invalid worker ID")?;
    let text=body["text"].as_str().filter(|s|!s.trim().is_empty()&&s.chars().count()<=16000).ok_or("Invalid question text")?;
    let questions=body["questions"].as_array().filter(|v|!v.is_empty()&&v.len()<=10).ok_or("Invalid questions")?;
    let mut ids=std::collections::HashSet::new();
    for q in questions{
        let id=q["id"].as_str().filter(|s|!s.is_empty()&&s.len()<=100).ok_or("Invalid question ID")?;
        if !ids.insert(id)||q["prompt"].as_str().is_none_or(|s|s.trim().is_empty()||s.chars().count()>2000){return Err("Invalid question".into())}
        match q["type"].as_str(){Some("text") if q.get("options").is_none()=>{},Some("choice")=>{let options=q["options"].as_array().filter(|v|(2..=10).contains(&v.len())).ok_or("Invalid options")?;let mut unique=std::collections::HashSet::new();for option in options{let value=option.as_str().filter(|s|!s.trim().is_empty()&&s.chars().count()<=200).ok_or("Invalid option")?;if !unique.insert(value){return Err("Duplicate option".into())}}},_=>return Err("Invalid question type".into())}
    }
    let _=text;let encoded=serde_json::to_string(body).map_err(|e|e.to_string())?;
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String,String)>=tx.query_row("SELECT item_id,author,body FROM sprint_item_messages WHERE id=?",[message_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    if let Some((old_item,author,old_body))=old {if old_item!=item||author!="agent"||old_body!=encoded{return Err("Message ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let changed=if integration{tx.execute("UPDATE sprint_item_runs SET payload=json_set(payload,'$.waitingFrom','integration'),state='awaiting_answers',revision=revision+1 WHERE id=? AND state='ready_to_integrate' AND revision=? AND EXISTS(SELECT 1 FROM sprint_integration_lock WHERE slot=1 AND item_id=? AND worker_id=? AND lease_until>?)",params![item,revision,item,worker,now])}else{tx.execute("UPDATE sprint_item_runs SET payload=json_set(payload,'$.waitingFrom',state),state='awaiting_answers',revision=revision+1,worker_id=NULL,lease_until=NULL WHERE id=? AND state IN ('planning','building') AND revision=? AND worker_id=? AND lease_until>?",params![item,revision,worker,now])}.map_err(|e|e.to_string())?;
    if changed!=1{return Err("Item lease or revision changed".into())}
    if integration{tx.execute("DELETE FROM sprint_integration_lock WHERE slot=1 AND item_id=? AND worker_id=?",params![item,worker]).map_err(|e|e.to_string())?;}
    tx.execute("INSERT INTO sprint_item_messages(id,item_id,author,body) VALUES(?,?,'agent',?)",params![message_id,item,encoded]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Answers are bound to one question, replayable, and resume only that item.
pub fn answer(db:&mut Connection,item:&str,message_id:&str,question_message:&str,question_id:&str,value:&str)->Result<(),String>{
    for id in [message_id,question_message]{uuid::Uuid::parse_str(id).map_err(|_|"Invalid message ID")?;}
    if question_id.is_empty()||question_id.len()>100||value.trim().is_empty()||value.chars().count()>16000{return Err("Invalid answer".into())}
    let encoded=json!({"text":value,"answerTo":{"commentId":question_message,"questionId":question_id}}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String,String)>=tx.query_row("SELECT item_id,author,body FROM sprint_item_messages WHERE id=?",[message_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    if let Some((old_item,author,old_body))=old{if old_item!=item||author!="user"||old_body!=encoded{return Err("Message ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let state:String=tx.query_row("SELECT state FROM sprint_item_runs WHERE id=?",[item],|r|r.get(0)).map_err(|_|"Item not found")?;if state!="awaiting_answers"{return Err("Item is not awaiting answers".into())}
    let raw:String=tx.query_row("SELECT body FROM sprint_item_messages WHERE id=? AND item_id=? AND author='agent'",params![question_message,item],|r|r.get(0)).map_err(|_|"Question not found")?;
    let body:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;let questions=body["questions"].as_array().ok_or("Invalid question")?;
    let question=questions.iter().find(|q|q["id"]==question_id).ok_or("Question not found")?;
    if question["type"]=="choice"&&!question["options"].as_array().is_some_and(|v|v.iter().any(|x|x.as_str()==Some(value))){return Err("Invalid answer choice".into())}
    let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_messages WHERE item_id=? AND author='user' AND json_extract(body,'$.answerTo.commentId')=? AND json_extract(body,'$.answerTo.questionId')=?)",params![item,question_message,question_id],|r|r.get(0)).map_err(|e|e.to_string())?;if exists{return Err("Question already answered".into())}
    tx.execute("INSERT INTO sprint_item_messages(id,item_id,author,body) VALUES(?,?,'user',?)",params![message_id,item,encoded]).map_err(|e|e.to_string())?;
    let mut remaining=false;for q in questions{let qid=q["id"].as_str().ok_or("Invalid question")?;let answered:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_messages WHERE item_id=? AND author='user' AND json_extract(body,'$.answerTo.commentId')=? AND json_extract(body,'$.answerTo.questionId')=?)",params![item,question_message,qid],|r|r.get(0)).map_err(|e|e.to_string())?;remaining|=!answered}
    if !remaining{tx.execute("UPDATE sprint_item_runs SET state=CASE json_extract(payload,'$.waitingFrom') WHEN 'integration' THEN 'ready_to_integrate' WHEN 'building' THEN 'building_ready' ELSE 'queued' END,revision=revision+1 WHERE id=?",[item]).map_err(|e|e.to_string())?;}
    tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// A requested plan revision returns only the selected item to planning.
pub fn request_plan_change(db:&mut Connection,item:&str,revision:i64,message_id:&str,text:&str)->Result<(),String>{
    uuid::Uuid::parse_str(message_id).map_err(|_|"Invalid message ID")?;
    if text.trim().is_empty()||text.chars().count()>16000{return Err("Invalid comment".into())}
    let encoded=json!({"text":text,"kind":"plan_change"}).to_string();
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String,String)>=tx.query_row("SELECT item_id,author,body FROM sprint_item_messages WHERE id=?",[message_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    if let Some((old_item,author,old_body))=old{if old_item!=item||author!="user"||old_body!=encoded{return Err("Message ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let changed=tx.execute("UPDATE sprint_item_runs SET state='queued',revision=revision+1 WHERE id=? AND state='awaiting_approval' AND revision=?",params![item,revision]).map_err(|e|e.to_string())?;
    if changed!=1{return Err("Item revision or state changed".into())}
    tx.execute("INSERT INTO sprint_item_messages(id,item_id,author,body) VALUES(?,?,'user',?)",params![message_id,item,encoded]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

pub fn progress(db:&mut Connection,item:&str,worker:&str,now:i64,message_id:&str,text:&str)->Result<(),String>{
    for value in [item,worker,message_id]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    if now<0||text.trim().is_empty()||text.chars().count()>8000{return Err("Invalid progress".into())}
    let encoded=json!({"kind":"progress","text":text}).to_string();let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let previous:Option<(String,String,String)>=tx.query_row("SELECT item_id,author,body FROM sprint_item_messages WHERE id=?",[message_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    if let Some((old_item,author,body))=previous{if old_item!=item||author!="agent"||body!=encoded{return Err("Message ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_item_runs WHERE id=? AND ((worker_id=? AND lease_until>? AND state IN ('planning','building')) OR (state='ready_to_integrate' AND EXISTS(SELECT 1 FROM sprint_integration_lock WHERE slot=1 AND item_id=? AND worker_id=? AND lease_until>?))))",params![item,worker,now,item,worker,now],|r|r.get(0)).map_err(|e|e.to_string())?;if !valid{return Err("Item lease expired or phase changed".into())}
    tx.execute("INSERT INTO sprint_item_messages(id,item_id,author,body) VALUES(?,?,'agent',?)",params![message_id,item,encoded]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Fail only the item still held by this worker; an already completed or
/// user-modified item must never be overwritten by a late error report.
pub fn fail(db:&mut Connection,item:&str,worker:&str,now:i64,revision:i64,message_id:&str,text:&str)->Result<(),String>{
    for id in [item,worker,message_id]{uuid::Uuid::parse_str(id).map_err(|_|"Invalid UUID")?;}
    if now<0||revision<1||text.trim().is_empty()||text.chars().count()>2000{return Err("Invalid failure report".into())}
    let encoded=json!({"kind":"failure","text":text}).to_string();let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String,String)>=tx.query_row("SELECT item_id,author,body FROM sprint_item_messages WHERE id=?",[message_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    if let Some((old_item,author,body))=old{if old_item!=item||author!="agent"||body!=encoded{return Err("Message ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let changed=tx.execute("UPDATE sprint_item_runs SET state='failed',revision=revision+1,worker_id=NULL,lease_until=NULL WHERE id=? AND worker_id=? AND lease_until>? AND revision=? AND state IN ('queued','planning','building_ready','building')",params![item,worker,now,revision]).map_err(|e|e.to_string())?;
    if changed!=1{return Err("Item lease or revision changed".into())}
    tx.execute("INSERT INTO sprint_item_messages(id,item_id,author,body) VALUES(?,?,'agent',?)",params![message_id,item,encoded]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

/// Explicit retry creates a new attempt without deleting the old branch or
/// replaying the previous agent. Feedback edits require a separate decision.
pub fn retry(db:&mut Connection,item:&str,revision:i64,op:&str,accept_revision:Option<i64>)->Result<(),String>{
    for value in [item,op]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    if revision<1{return Err("Invalid revision".into())}
    let request=json!({"action":"retry","itemId":item,"revision":revision,"acceptRevision":accept_revision}).to_string();let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<String>=tx.query_row("SELECT request FROM sprint_item_operations WHERE id=?",[op],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
    if let Some(old)=old{if old!=request{return Err("Operation ID reused".into())}tx.commit().map_err(|e|e.to_string())?;return Ok(())}
    let row:Option<(String,i64,String)>=tx.query_row("SELECT feedback_id,feedback_revision,payload FROM sprint_item_runs WHERE id=? AND revision=? AND state='failed' AND worker_id IS NULL",params![item,revision],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    let (feedback,expected,raw)=row.ok_or("Item revision or state changed")?;
    let actual:Option<(i64,String)>=tx.query_row("SELECT revision,payload FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;let (actual,feedback_raw)=actual.ok_or("Feedback missing")?;
    if actual!=expected&&accept_revision!=Some(actual){return Err("Feedback changed; confirm its current revision".into())}
    if accept_revision.is_some_and(|v|v!=actual){return Err("Feedback changed again".into())}
    let feedback:Value=serde_json::from_str(&feedback_raw).map_err(|e|e.to_string())?;if feedback["status"]=="done"{return Err("Feedback is already handled".into())}
    let mut payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;let object=payload.as_object_mut().ok_or("Invalid item payload")?;
    let attempt=object.get("attempt").and_then(Value::as_i64).unwrap_or(0).checked_add(1).ok_or("Attempt overflow")?;if attempt>10_000{return Err("Too many attempts".into())}
    for key in ["plan","planHash","approvedPlanHash","buildBase","buildCommit","waitingFrom"]{object.remove(key);}object.insert("attempt".into(),json!(attempt));object.insert("feedback".into(),feedback);
    tx.execute("UPDATE sprint_item_runs SET state='queued',revision=revision+1,feedback_revision=?,payload=? WHERE id=?",params![actual,payload.to_string(),item]).map_err(|e|e.to_string())?;
    tx.execute("INSERT INTO sprint_item_operations VALUES(?,?)",params![op,request]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_is_explicit_fenced_and_preserves_attempt_history(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();db.execute_batch("CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER,payload TEXT);").unwrap();let item=uuid::Uuid::new_v4().to_string();let op=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO entities VALUES('f','feedback',1,0,'{\"text\":\"keep\"}')",[]).unwrap();db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,revision,payload) VALUES(?,'r','f',1,1,'failed',4,?)",params![item,json!({"feedback":{"text":"keep"},"plan":{"text":"old"},"approvedPlanHash":"old"}).to_string()]).unwrap();
        assert!(retry(&mut db,&item,3,&op,None).is_err());db.execute("UPDATE entities SET revision=2",[]).unwrap();assert!(retry(&mut db,&item,4,&op,None).is_err());assert!(retry(&mut db,&item,4,&op,Some(3)).is_err());retry(&mut db,&item,4,&op,Some(2)).unwrap();retry(&mut db,&item,4,&op,Some(2)).unwrap();
        let (state,raw):(String,String)=db.query_row("SELECT state,payload FROM sprint_item_runs WHERE id=?",[item],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();let payload:Value=serde_json::from_str(&raw).unwrap();assert_eq!(state,"queued");assert_eq!(payload["attempt"],1);assert_eq!(payload["feedback"]["text"],"keep");assert!(payload.get("approvedPlanHash").is_none());
    }
    #[test]
    fn failure_only_releases_owned_item_and_can_be_replayed(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();let a=uuid::Uuid::new_v4().to_string();let b=uuid::Uuid::new_v4().to_string();let w=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();let message=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,'r','a',1,1,'queued'),(?,'r','b',2,1,'queued')",params![a,b]).unwrap();claim(&mut db,&w,1000,10_000).unwrap();claim(&mut db,&other,1000,10_000).unwrap();
        assert!(fail(&mut db,&a,&other,1001,2,&message,"Fout").is_err());fail(&mut db,&a,&w,1001,2,&message,"Fout").unwrap();fail(&mut db,&a,&w,1002,2,&message,"Fout").unwrap();assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id=?",[&a],|r|r.get::<_,String>(0)).unwrap(),"failed");assert_eq!(db.query_row("SELECT worker_id FROM sprint_item_runs WHERE id=?",[&b],|r|r.get::<_,String>(0)).unwrap(),other);
    }
    #[test]
    fn integration_question_releases_lock_and_resumes_only_its_item(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();let a=uuid::Uuid::new_v4().to_string();let b=uuid::Uuid::new_v4().to_string();let w=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();let q=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,'r','a',1,1,'ready_to_integrate'),(?,'r','b',2,1,'ready_to_integrate')",params![a,b]).unwrap();claim_integration(&mut db,&a,&w,1000,10_000).unwrap();
        ask_integration(&mut db,&a,&w,1001,1,&q,&json!({"text":"Keuze nodig","questions":[{"id":"q","type":"text","prompt":"Welke?"}]})).unwrap();assert!(claim_integration(&mut db,&b,&other,1002,10_000).unwrap());
        answer(&mut db,&a,&uuid::Uuid::new_v4().to_string(),&q,"q","Deze").unwrap();assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id=?",[&a],|r|r.get::<_,String>(0)).unwrap(),"ready_to_integrate");assert_eq!(db.query_row("SELECT item_id FROM sprint_integration_lock WHERE slot=1",[],|r|r.get::<_,String>(0)).unwrap(),b);
    }
    #[test]
    fn context_is_item_scoped_and_rejects_stale_feedback_or_lease(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();db.execute_batch("CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER,payload TEXT);").unwrap();
        let item=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO entities VALUES('f','feedback',1,0,'{}')",[]).unwrap();db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,payload) VALUES(?,'r','f',1,1,'queued',?)",params![item,json!({"feedback":{"text":"fixture"}}).to_string()]).unwrap();
        claim(&mut db,&worker,1000,10_000).unwrap();transition(&mut db,&item,&worker,1001,2,"planning").unwrap();assert_eq!(context(&mut db,&item,&worker,1002).unwrap()["items"][0]["payload"]["text"],"fixture");
        assert!(context(&mut db,&item,&other,1002).is_err());db.execute("UPDATE entities SET revision=2 WHERE id='f'",[]).unwrap();assert!(context(&mut db,&item,&worker,1002).is_err());
    }
    #[test]
    fn progress_is_item_scoped_fenced_and_does_not_change_approval_revision(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();let item=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();let msg=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,'r','f',1,1,'queued')",[&item]).unwrap();claim(&mut db,&worker,1000,10_000).unwrap();transition(&mut db,&item,&worker,1001,2,"planning").unwrap();
        assert!(progress(&mut db,&item,&other,1002,&msg,"Voortgang").is_err());progress(&mut db,&item,&worker,1002,&msg,"Voortgang").unwrap();progress(&mut db,&item,&worker,1002,&msg,"Voortgang").unwrap();assert!(progress(&mut db,&item,&worker,1002,&msg,"Anders").is_err());
        assert_eq!(db.query_row("SELECT revision FROM sprint_item_runs WHERE id=?",[&item],|r|r.get::<_,i64>(0)).unwrap(),3);assert_eq!(messages(&db,&item,0).unwrap()["comments"].as_array().unwrap().len(),1);
    }
    #[test]
    fn list_exposes_expired_worker_and_integration_leases(){
        let db=Connection::open_in_memory().unwrap();init(&db).unwrap();let run=uuid::Uuid::new_v4().to_string();let item=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,lease_until) VALUES(?,?,'a',1,1,'building',1),(?,?,'b',2,1,'ready_to_integrate',NULL)",params![item,run,other,run]).unwrap();
        db.execute("INSERT INTO sprint_integration_lock VALUES(1,?,'worker',1)",[other]).unwrap();let result=list(&db,&run).unwrap();
        assert_eq!(result["items"][0]["workerActive"],false);assert_eq!(result["items"][1]["integrationUncertain"],true);
    }
    #[test]
    fn integration_failure_is_fenced_replayable_and_releases_lock(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        let item=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let peer=uuid::Uuid::new_v4().to_string();let message=uuid::Uuid::new_v4().to_string();
        for (id,priority) in [(&item,1),(&other,2)]{db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,revision) VALUES(?,'r',?, ?,1,'ready_to_integrate',4)",params![id,id,priority]).unwrap();}
        assert!(claim_integration(&mut db,&item,&worker,1000,10_000).unwrap());
        assert!(fail_integration(&mut db,&item,&peer,1001,4,&message,"Mislukt").is_err());
        assert!(fail_integration(&mut db,&item,&worker,1001,3,&message,"Mislukt").is_err());
        fail_integration(&mut db,&item,&worker,1001,4,&message,"Mislukt").unwrap();
        fail_integration(&mut db,&item,&worker,1002,4,&message,"Mislukt").unwrap();
        assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id=?",[&item],|r|r.get::<_,String>(0)).unwrap(),"failed");
        assert!(claim_integration(&mut db,&other,&peer,1002,10_000).unwrap());
        assert!(fail_integration(&mut db,&item,&worker,1002,4,&uuid::Uuid::new_v4().to_string(),"Mislukt").is_err());
    }
    #[test]
    fn integration_is_serialized_and_status_syncs_only_on_success(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute_batch("CREATE TABLE sprint_runs(id TEXT PRIMARY KEY,payload TEXT);CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER,payload TEXT);CREATE TABLE changes(seq INTEGER PRIMARY KEY AUTOINCREMENT,entity TEXT,record TEXT);CREATE TABLE change_times(seq INTEGER PRIMARY KEY,created_at TEXT);").unwrap();db.execute_batch(crate::live_store::SCHEMA).unwrap();
        let run=uuid::Uuid::new_v4().to_string();let item=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let peer=uuid::Uuid::new_v4().to_string();let op=uuid::Uuid::new_v4().to_string();let base="a".repeat(40);let commit="b".repeat(40);
        db.execute("INSERT INTO sprint_runs VALUES(?,?)",params![run,json!({"protocol":2}).to_string()]).unwrap();
        db.execute("INSERT INTO entities VALUES('f','feedback',2,0,'{\"status\":\"open\",\"text\":\"Keep\"}')",[]).unwrap();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,revision) VALUES(?,?,'f',1,2,'ready_to_integrate',4)",params![item,run]).unwrap();
        initialize_head(&db,&run,&base).unwrap();assert!(claim_integration(&mut db,&item,&worker,1000,10_000).unwrap());assert!(!claim_integration(&mut db,&other,&peer,1001,10_000).unwrap());assert!(claim_integration(&mut db,&other,&peer,11_000,10_000).is_err());
        db.execute("UPDATE entities SET revision=3 WHERE id='f'",[]).unwrap();assert!(finish_integration(&mut db,&item,&worker,1002,4,&base,&commit,&op).is_err());assert_eq!(db.query_row("SELECT count(*) FROM changes",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        db.execute("UPDATE entities SET revision=2 WHERE id='f'",[]).unwrap();finish_integration(&mut db,&item,&worker,1003,4,&base,&commit,&op).unwrap();finish_integration(&mut db,&item,&worker,1003,4,&base,&commit,&op).unwrap();
        let raw:String=db.query_row("SELECT record FROM changes",[],|r|r.get(0)).unwrap();let change:Value=serde_json::from_str(&raw).unwrap();assert_eq!(change["payload"]["status"],"done");assert_eq!(change["payload"]["text"],"Keep");assert_eq!(change["revision"],3);assert_eq!(db.query_row("SELECT count(*) FROM changes",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    }
    #[test]
    fn start_freezes_open_items_atomically_and_replays_without_duplicates(){
        let mut db=Connection::open_in_memory().unwrap();crate::sprint_run::init(&db).unwrap();init(&db).unwrap();crate::sprint_releases::init(&db).unwrap();
        db.execute_batch("CREATE TABLE feedback_planning(id INTEGER PRIMARY KEY,revision INTEGER,plan TEXT);CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER,payload TEXT);").unwrap();
        let sprint=uuid::Uuid::new_v4().to_string();let run=uuid::Uuid::new_v4().to_string();let op=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO feedback_planning VALUES(1,1,?)",[json!({"sprints":[{"id":sprint,"items":["a","b"]}]}).to_string()]).unwrap();
        db.execute("INSERT INTO entities VALUES('a','feedback',1,0,'{\"status\":\"open\"}'),('b','feedback',2,0,'{\"status\":\"done\"}')",[]).unwrap();
        assert!(start(&mut db,&run,&sprint,&op,2).is_err());assert_eq!(db.query_row("SELECT count(*) FROM sprint_runs",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        let first=start(&mut db,&run,&sprint,&op,1).unwrap();assert_eq!(start(&mut db,&run,&sprint,&op,1).unwrap(),first);assert_eq!(list(&db,&run).unwrap()["items"].as_array().unwrap().len(),1);
        let worker=uuid::Uuid::new_v4().to_string();assert!(crate::sprint_run::claim(&mut db,&worker,1000,60_000).unwrap().is_none());
        let item=list(&db,&run).unwrap()["items"][0]["id"].as_str().unwrap().to_owned();db.execute("UPDATE sprint_item_runs SET state='ready_to_integrate' WHERE id=?",[&item]).unwrap();assert_eq!(next_actions(&db).unwrap()["readyItem"],item);
        db.execute("UPDATE sprint_item_runs SET state='integrated' WHERE id=?",[&item]).unwrap();assert_eq!(next_actions(&db).unwrap()["automaticReleaseRun"],run);
    }
    #[test]
    fn capture_is_atomic_replayable_and_skips_done_feedback() {
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute_batch("CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER,payload TEXT);CREATE TABLE sprint_runs(id TEXT PRIMARY KEY,payload TEXT);").unwrap();
        let run=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO entities VALUES('a','feedback',1,0,?),('b','feedback',2,0,?)",params![json!({"text":"A","status":"open"}).to_string(),json!({"text":"B","status":"done"}).to_string()]).unwrap();
        db.execute("INSERT INTO sprint_runs VALUES(?,?)",params![run,json!({"items":[{"id":"a","revision":1},{"id":"b","revision":2}]}).to_string()]).unwrap();
        db.execute("UPDATE entities SET revision=3 WHERE id='b'",[]).unwrap();assert!(capture(&mut db,&run).is_err());
        assert_eq!(db.query_row("SELECT count(*) FROM sprint_item_runs",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        db.execute("UPDATE entities SET revision=2 WHERE id='b'",[]).unwrap();let ids=capture(&mut db,&run).unwrap();assert_eq!(ids.len(),1);assert_eq!(capture(&mut db,&run).unwrap(),ids);
        let saved:String=db.query_row("SELECT payload FROM sprint_item_runs WHERE id=?",[&ids[0]],|r|r.get(0)).unwrap();assert_eq!(serde_json::from_str::<Value>(&saved).unwrap()["feedback"]["text"],"A");
    }
    #[test]
    fn configured_agent_limit_bounds_claims_without_interrupting_work(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();assert_eq!(agent_limit(&db).unwrap(),2);assert!(set_agent_limit(&db,0).is_err());assert!(set_agent_limit(&db,9).is_err());set_agent_limit(&db,3).unwrap();
        for n in 1..=4{db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,?,?,?,1,'queued')",params![format!("i{n}"),"r",format!("f{n}"),n]).unwrap();}
        let workers:Vec<String>=(0..4).map(|_|uuid::Uuid::new_v4().to_string()).collect();for w in workers.iter().take(3){assert!(claim(&mut db,w,1000,10_000).unwrap().is_some())}assert!(claim(&mut db,&workers[3],1000,10_000).unwrap().is_none());
        set_agent_limit(&db,1).unwrap();assert!(claim(&mut db,&workers[3],1001,10_000).unwrap().is_none());assert!(renew(&db,"i1",&workers[0],1001,10_000).is_ok());
    }
    #[test]
    fn limits_parallel_claims_and_preserves_expired_work_for_reconciliation() {
        let mut db = Connection::open_in_memory().unwrap(); init(&db).unwrap();
        for priority in 1..=3 {
            db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,?,?,?,1,'queued')", params![format!("item-{priority}"), "run", format!("feedback-{priority}"), priority]).unwrap();
        }
        let a=uuid::Uuid::new_v4().to_string(); let b=uuid::Uuid::new_v4().to_string(); let c=uuid::Uuid::new_v4().to_string();
        assert_eq!(claim(&mut db,&a,1000,10_000).unwrap().as_deref(),Some("item-1"));
        assert_eq!(claim(&mut db,&b,1000,10_000).unwrap().as_deref(),Some("item-2"));
        assert_eq!(claim(&mut db,&c,20_000,10_000).unwrap(),None);
    }
    #[test]
    fn renewal_and_transitions_are_fenced_and_waiting_releases_capacity() {
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        for n in 1..=3 { db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,?,?,?,1,'queued')",params![format!("i{n}"),"run",format!("f{n}"),n]).unwrap(); }
        let a=uuid::Uuid::new_v4().to_string();let b=uuid::Uuid::new_v4().to_string();let c=uuid::Uuid::new_v4().to_string();
        claim(&mut db,&a,1000,10_000).unwrap();claim(&mut db,&b,1000,10_000).unwrap();
        assert!(renew(&db,"i1",&b,2000,10_000).is_err());
        assert!(transition(&mut db,"i1",&a,2000,1,"planning").is_err());
        transition(&mut db,"i1",&a,2000,2,"planning").unwrap();
        assert!(transition(&mut db,"i1",&a,2000,3,"ready_to_integrate").is_err());
        renew(&db,"i1",&a,2000,10_000).unwrap();
        transition(&mut db,"i1",&a,3000,3,"awaiting_answers").unwrap();
        assert_eq!(claim(&mut db,&c,3000,10_000).unwrap().as_deref(),Some("i3"));
        assert!(renew(&db,"i2",&b,11_000,10_000).is_err());
    }
    #[test]
    fn approval_is_per_item_and_binds_plan_and_feedback_revision() {
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute_batch("CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER);").unwrap();
        db.execute("INSERT INTO entities VALUES('f1','feedback',1,0)",[]).unwrap();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES('i1','r','f1',1,1,'queued')",[]).unwrap();
        let worker=uuid::Uuid::new_v4().to_string();claim(&mut db,&worker,1000,10_000).unwrap();transition(&mut db,"i1",&worker,1001,2,"planning").unwrap();
        let submit_op=uuid::Uuid::new_v4().to_string();let plan=json!({"text":"Maak het","baseCommit":"a".repeat(40)});let hash=submit_plan(&mut db,"i1",&worker,1002,3,&plan,&submit_op).unwrap();assert_eq!(submit_plan(&mut db,"i1",&worker,1003,3,&plan,&submit_op).unwrap(),hash);
        let op=uuid::Uuid::new_v4().to_string();assert!(approve(&mut db,"i1",4,"wrong",&op).is_err());
        db.execute("UPDATE entities SET revision=2 WHERE id='f1'",[]).unwrap();assert!(approve(&mut db,"i1",4,&hash,&op).is_err());
        db.execute("UPDATE entities SET revision=1 WHERE id='f1'",[]).unwrap();approve(&mut db,"i1",4,&hash,&op).unwrap();approve(&mut db,"i1",4,&hash,&op).unwrap();assert!(approve(&mut db,"i1",4,"changed",&op).is_err());
        let next=uuid::Uuid::new_v4().to_string();assert_eq!(claim(&mut db,&next,1003,10_000).unwrap().as_deref(),Some("i1"));
        transition(&mut db,"i1",&next,1004,6,"building").unwrap();
    }
    #[test]
    fn build_receipt_is_fenced_and_replayable(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();db.execute_batch("CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER);").unwrap();
        let item=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let base="a".repeat(40);let commit="b".repeat(40);
        db.execute("INSERT INTO entities VALUES('f','feedback',1,0)",[]).unwrap();db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,'r','f',1,1,'queued')",[&item]).unwrap();
        claim(&mut db,&worker,1000,10_000).unwrap();transition(&mut db,&item,&worker,1001,2,"planning").unwrap();let plan=json!({"text":"Plan","baseCommit":base});let hash=submit_plan(&mut db,&item,&worker,1002,3,&plan,&uuid::Uuid::new_v4().to_string()).unwrap();approve(&mut db,&item,4,&hash,&uuid::Uuid::new_v4().to_string()).unwrap();claim(&mut db,&worker,1003,10_000).unwrap();transition(&mut db,&item,&worker,1004,6,"building").unwrap();
        let op=uuid::Uuid::new_v4().to_string();db.execute("UPDATE entities SET revision=2",[]).unwrap();assert!(complete_build(&mut db,&item,&worker,1005,7,&base,&commit,&op).is_err());db.execute("UPDATE entities SET revision=1",[]).unwrap();complete_build(&mut db,&item,&worker,1005,7,&base,&commit,&op).unwrap();complete_build(&mut db,&item,&worker,1006,7,&base,&commit,&op).unwrap();assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id=?",[item],|r|r.get::<_,String>(0)).unwrap(),"ready_to_integrate");
    }
    #[test]
    fn answering_build_question_resumes_approved_build(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        let item=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let question=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,payload) VALUES(?,'r','f',1,1,'building_ready',?)",params![item,json!({"plan":{"text":"Approved"},"approvedPlanHash":"hash"}).to_string()]).unwrap();
        claim(&mut db,&worker,1000,10_000).unwrap();transition(&mut db,&item,&worker,1001,2,"building").unwrap();
        ask(&mut db,&item,&worker,1002,3,&question,&json!({"text":"Meer informatie","questions":[{"id":"q","type":"text","prompt":"Welke?"}]})).unwrap();
        answer(&mut db,&item,&uuid::Uuid::new_v4().to_string(),&question,"q","Deze").unwrap();
        let (state,payload):(String,String)=db.query_row("SELECT state,payload FROM sprint_item_runs WHERE id=?",[&item],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(state,"building_ready");assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["approvedPlanHash"],"hash");
        assert_eq!(claim(&mut db,&worker,1003,10_000).unwrap().as_deref(),Some(item.as_str()));
    }
    #[test]
    fn answers_resume_only_the_questioned_item_and_are_replayable() {
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        for n in 1..=2 {db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state) VALUES(?,?,?,?,1,'queued')",params![format!("i{n}"),"run",format!("f{n}"),n]).unwrap();}
        let a=uuid::Uuid::new_v4().to_string();let b=uuid::Uuid::new_v4().to_string();claim(&mut db,&a,1000,10_000).unwrap();claim(&mut db,&b,1000,10_000).unwrap();transition(&mut db,"i1",&a,1001,2,"planning").unwrap();
        let question=uuid::Uuid::new_v4().to_string();let response=uuid::Uuid::new_v4().to_string();
        let body=json!({"text":"Kies","questions":[{"id":"q","type":"choice","prompt":"Welke?","options":["A","B"]},{"id":"extra","type":"text","prompt":"Waarom?"}]});
        ask(&mut db,"i1",&a,1002,3,&question,&body).unwrap();ask(&mut db,"i1",&a,1002,3,&question,&body).unwrap();
        assert!(answer(&mut db,"i1",&response,&question,"q","C").is_err());answer(&mut db,"i1",&response,&question,"q","A").unwrap();answer(&mut db,"i1",&response,&question,"q","A").unwrap();
        assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id='i1'",[],|r|r.get::<_,String>(0)).unwrap(),"awaiting_answers");
        answer(&mut db,"i1",&uuid::Uuid::new_v4().to_string(),&question,"extra","Omdat").unwrap();
        assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id='i1'",[],|r|r.get::<_,String>(0)).unwrap(),"queued");
        assert_eq!(db.query_row("SELECT worker_id FROM sprint_item_runs WHERE id='i2'",[],|r|r.get::<_,String>(0)).unwrap(),b);
    }
    #[test]
    fn plan_change_requeues_only_the_selected_item_and_replays_safely(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute("INSERT INTO sprint_item_runs(id,run_id,feedback_id,priority,feedback_revision,state,revision) VALUES('i1','r','f1',1,1,'awaiting_approval',3),('i2','r','f2',2,1,'awaiting_approval',3)",[]).unwrap();
        let id=uuid::Uuid::new_v4().to_string();assert!(request_plan_change(&mut db,"i1",2,&id,"Pas aan").is_err());
        request_plan_change(&mut db,"i1",3,&id,"Pas aan").unwrap();request_plan_change(&mut db,"i1",3,&id,"Pas aan").unwrap();assert!(request_plan_change(&mut db,"i1",3,&id,"Anders").is_err());
        assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id='i1'",[],|r|r.get::<_,String>(0)).unwrap(),"queued");
        assert_eq!(db.query_row("SELECT state FROM sprint_item_runs WHERE id='i2'",[],|r|r.get::<_,String>(0)).unwrap(),"awaiting_approval");
    }
}
