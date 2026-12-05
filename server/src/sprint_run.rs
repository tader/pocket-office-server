//! Durable, revisioned state for the feedback-driven sprint runner.
//!
//! State transitions and receipts share a transaction: a retried operation has
//! the same outcome even if the response was lost.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub fn init(db: &Connection) -> Result<(), String> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS sprint_runs(id TEXT PRIMARY KEY, sprint_id TEXT NOT NULL, revision INTEGER NOT NULL, state TEXT NOT NULL, payload TEXT NOT NULL); CREATE TABLE IF NOT EXISTS sprint_run_operations(id TEXT PRIMARY KEY, request TEXT NOT NULL, response TEXT NOT NULL); CREATE INDEX IF NOT EXISTS sprint_runs_sprint ON sprint_runs(sprint_id); CREATE TABLE IF NOT EXISTS sprint_run_comments(seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT NOT NULL UNIQUE,run_id TEXT NOT NULL,feedback_id TEXT NOT NULL,author TEXT NOT NULL,body TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))); CREATE INDEX IF NOT EXISTS sprint_run_comments_feedback ON sprint_run_comments(run_id,feedback_id,seq); CREATE TABLE IF NOT EXISTS sprint_worker_lease(slot INTEGER PRIMARY KEY CHECK(slot=1),run_id TEXT NOT NULL,worker_id TEXT NOT NULL,expires_at INTEGER NOT NULL);").map_err(|e| e.to_string())
}

/// Claim only the oldest unfinished run. `now` is supplied by the server clock,
/// never by an HTTP client. Waiting for the user still blocks later sprints.
pub fn claim(db:&mut Connection,worker:&str,now:i64,ttl:i64)->Result<Option<Value>,String>{
    claim_matching(db,worker,now,ttl,false)
}
/// Planning-only workers must never acquire a build they cannot execute.
pub fn claim_matching(db:&mut Connection,worker:&str,now:i64,ttl:i64,planning_only:bool)->Result<Option<Value>,String>{
    uuid::Uuid::parse_str(worker).map_err(|_|"Invalid worker ID")?;
    if now<0||!(10_000..=300_000).contains(&ttl){return Err("Invalid lease duration".into())}
    let expiry=now.checked_add(ttl).ok_or("Invalid lease time")?;
    let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let current:Option<(String,String)>=tx.query_row("SELECT id,state FROM sprint_runs WHERE state NOT IN ('done','failed') AND COALESCE(json_extract(payload,'$.protocol'),1)<>2 ORDER BY rowid LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    let Some((run,state))=current else {tx.execute("DELETE FROM sprint_worker_lease",[]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;return Ok(None)};
    if !matches!(state.as_str(),"queued"|"planning"|"building"|"publishing"){tx.execute("DELETE FROM sprint_worker_lease WHERE expires_at<=?",[now]).map_err(|e|e.to_string())?;tx.commit().map_err(|e|e.to_string())?;return Ok(None)}
    let active:Option<(String,String,i64)>=tx.query_row("SELECT run_id,worker_id,expires_at FROM sprint_worker_lease WHERE slot=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|e.to_string())?;
    // A lost worker may already have started external effects. Never replay
    // those phases solely because its lease expired.
    if matches!(state.as_str(),"building"|"publishing")&&active.as_ref().is_some_and(|(r,_,until)|r==&run&&*until<=now){
        tx.execute("UPDATE sprint_runs SET state='failed',revision=revision+1,payload=json_set(payload,'$.recoveryReason','worker_lease_expired') WHERE id=?",[&run]).map_err(|e|e.to_string())?;
        tx.execute("DELETE FROM sprint_worker_lease WHERE slot=1",[]).map_err(|e|e.to_string())?;
        tx.commit().map_err(|e|e.to_string())?;return Ok(None)
    }
    if planning_only&&!matches!(state.as_str(),"queued"|"planning"){tx.commit().map_err(|e|e.to_string())?;return Ok(None)}
    if active.as_ref().is_some_and(|(r,w,until)|*until>now&&(r!=&run||w!=worker)){tx.commit().map_err(|e|e.to_string())?;return Ok(None)}
    if state=="publishing"{
        let (sprint,raw):(String,String)=tx.query_row("SELECT sprint_id,payload FROM sprint_runs WHERE id=?",[&run],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|e|e.to_string())?;
        let payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
        verify_build_handoff(&tx,&run,&sprint,&payload,&payload)?;
    }
    tx.execute("INSERT OR REPLACE INTO sprint_worker_lease VALUES(1,?,?,?)",params![run,worker,expiry]).map_err(|e|e.to_string())?;
    let row:(String,i64,String)=tx.query_row("SELECT sprint_id,revision,payload FROM sprint_runs WHERE id=?",[&run],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(|e|e.to_string())?;
    let value=json!({"run":{"id":run,"sprintId":row.0,"revision":row.1,"state":state,"payload":serde_json::from_str::<Value>(&row.2).map_err(|e|e.to_string())?},"expiresAt":expiry});
    tx.commit().map_err(|e|e.to_string())?;Ok(Some(value))
}

pub fn release(db:&mut Connection,worker:&str,run:&str)->Result<bool,String>{
    for value in [worker,run]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    Ok(db.execute("DELETE FROM sprint_worker_lease WHERE slot=1 AND run_id=? AND worker_id=? AND NOT EXISTS(SELECT 1 FROM sprint_runs WHERE id=? AND state IN ('building','publishing'))",params![run,worker,run]).map_err(|e|e.to_string())?==1)
}

pub fn get(db:&Connection,id:&str)->Result<Value,String>{
    uuid::Uuid::parse_str(id).map_err(|_|"Invalid run ID")?;
    let (sprint,revision,state,raw):(String,i64,String,String)=db.query_row("SELECT sprint_id,revision,state,payload FROM sprint_runs WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(|_|"Run not found")?;
    Ok(json!({"id":id,"sprintId":sprint,"revision":revision,"state":state,"payload":serde_json::from_str::<Value>(&raw).map_err(|e|e.to_string())?}))
}
pub fn list(db:&Connection,after:i64)->Result<Value,String>{
    if after<0{return Err("Invalid run cursor".into())}
    let mut q=db.prepare("SELECT rowid,id,sprint_id,revision,state FROM sprint_runs WHERE rowid>? ORDER BY rowid LIMIT 101").map_err(|e|e.to_string())?;
    let mut rows=q.query([after]).map_err(|e|e.to_string())?;let mut values=Vec::new();
    while let Some(row)=rows.next().map_err(|e|e.to_string())?{values.push(json!({"sequence":row.get::<_,i64>(0).map_err(|e|e.to_string())?,"id":row.get::<_,String>(1).map_err(|e|e.to_string())?,"sprintId":row.get::<_,String>(2).map_err(|e|e.to_string())?,"revision":row.get::<_,i64>(3).map_err(|e|e.to_string())?,"state":row.get::<_,String>(4).map_err(|e|e.to_string())?}))}
    let more=values.len()>100;if more{values.pop();}let next=if more{values.last().and_then(|v|v["sequence"].as_i64())}else{None};Ok(json!({"runs":values,"nextCursor":next}))
}

/// Read feedback and all comments from one SQLite snapshot. A planner must not
/// combine separately paged reads: concurrent comments could otherwise be
/// hidden behind a newer sequence number from another feedback item.
pub fn planning_context(db:&mut Connection,id:&str)->Result<Value,String>{
    context(db,id,"planning")
}
pub fn build_context(db:&mut Connection,id:&str)->Result<Value,String>{
    context(db,id,"building")
}
fn context(db:&mut Connection,id:&str,expected_state:&str)->Result<Value,String>{
    uuid::Uuid::parse_str(id).map_err(|_|"Invalid run ID")?;
    let tx=db.transaction().map_err(|e|e.to_string())?;
    let run=get(&tx,id)?;
    if run["state"]!=expected_state {return Err("Run phase changed".into())}
    if expected_state=="building"{
        let plan=run["payload"].get("plan").filter(|v|v.is_object()).ok_or("Missing approved plan")?;
        let hash=format!("{:x}",Sha256::digest(serde_json::to_vec(plan).map_err(|e|e.to_string())?));
        if run["payload"]["approvedPlanHash"].as_str()!=Some(hash.as_str()){return Err("Approved plan changed".into())}
    }
    let raw:String=tx.query_row("SELECT plan FROM feedback_planning WHERE id=1",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if run["payload"]["planningRevision"].as_i64().is_none(){return Err("Invalid planning snapshot".into())}
    let plan:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let sprint=plan["sprints"].as_array().and_then(|s|s.iter().find(|s|s["id"]==run["sprintId"])).ok_or("Sprint not found")?;
    let snapshot=run["payload"]["items"].as_array().ok_or("Missing feedback snapshot")?;
    let membership=sprint["items"].as_array().ok_or("Invalid sprint membership")?;
    if sprint["archived"]==true||membership.len()!=snapshot.len()||!membership.iter().zip(snapshot).all(|(id,item)|id==&item["id"]){return Err("Sprint membership changed".into())}
    let mut items=Vec::new();
    for item in snapshot {
        let feedback=item["id"].as_str().ok_or("Invalid feedback snapshot")?;
        let (revision,raw):(i64,String)=tx.query_row("SELECT revision,payload FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|"Feedback missing")?;
        if item["revision"].as_i64()!=Some(revision){return Err("Feedback changed".into())}
        items.push(json!({"id":feedback,"revision":revision,"payload":serde_json::from_str::<Value>(&raw).map_err(|e|e.to_string())?}));
    }
    let mut comments=Vec::new();let mut sequence=0;
    {
        let mut q=tx.prepare("SELECT seq,id,feedback_id,author,body,created_at FROM sprint_run_comments WHERE run_id=? AND NOT (author='agent' AND COALESCE(json_extract(body,'$.kind'),'')='progress') ORDER BY seq LIMIT 10001").map_err(|e|e.to_string())?;
        let mut rows=q.query([id]).map_err(|e|e.to_string())?;
        while let Some(row)=rows.next().map_err(|e|e.to_string())? {
            if comments.len()==10000{return Err("Too many sprint comments".into())}
            sequence=row.get::<_,i64>(0).map_err(|e|e.to_string())?;
            let raw:String=row.get(4).map_err(|e|e.to_string())?;
            comments.push(json!({"sequence":sequence,"id":row.get::<_,String>(1).map_err(|e|e.to_string())?,"feedbackId":row.get::<_,String>(2).map_err(|e|e.to_string())?,"author":row.get::<_,String>(3).map_err(|e|e.to_string())?,"body":serde_json::from_str::<Value>(&raw).map_err(|e|e.to_string())?,"createdAt":row.get::<_,String>(5).map_err(|e|e.to_string())?}));
        }
    }
    if expected_state=="building"&&run["payload"]["planCommentSequence"].as_i64()!=Some(sequence){return Err("Comments changed after approval".into())}
    let result=json!({"run":run,"sprint":{"id":sprint["id"],"name":sprint["name"]},"items":items,"comments":comments,"commentSequence":sequence});
    tx.commit().map_err(|e|e.to_string())?;
    Ok(result)
}

/// Append a bounded comment or question to feedback in the frozen sprint.
pub fn comment(db:&mut Connection,run:&str,feedback:&str,id:&str,author:&str,body:&Value)->Result<Value,String>{
    comment_inner(db,run,feedback,id,author,body,None)
}
pub fn comment_claimed(db:&mut Connection,run:&str,feedback:&str,id:&str,worker:&str,now:i64,body:&Value)->Result<Value,String>{
    uuid::Uuid::parse_str(worker).map_err(|_|"Invalid worker ID")?;
    if now<0{return Err("Invalid lease time".into())}
    comment_inner(db,run,feedback,id,"agent",body,Some((worker,now)))
}
fn comment_inner(db:&mut Connection,run:&str,feedback:&str,id:&str,author:&str,body:&Value,lease:Option<(&str,i64)>)->Result<Value,String>{
    for value in [run,feedback,id]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    if !matches!(author,"user"|"agent"){return Err("Invalid author".into())}
    if !body.is_object() || body.get("answerTo").is_some(){return Err("Invalid comment body".into())}
    let progress=body.get("kind").and_then(Value::as_str)==Some("progress");
    if body.get("kind").is_some() && (!progress || author!="agent" || lease.is_none() || body.get("questions").is_some()) {return Err("Invalid comment kind".into())}
    let text=body["text"].as_str().filter(|s|!s.trim().is_empty()&&s.chars().count()<=16000).ok_or("Invalid comment text")?;
    let questions=body.get("questions").and_then(Value::as_array);
    if body.get("questions").is_some()&&questions.is_none(){return Err("Invalid questions".into())}
    if let Some(questions)=questions{
        if author!="agent"||questions.len()>10{return Err("Invalid questions".into())}
        let mut ids=std::collections::HashSet::new();
        for q in questions{
            let qid=q["id"].as_str().filter(|v|!v.is_empty()&&v.len()<=100).ok_or("Invalid question ID")?;
            if !ids.insert(qid)||q["prompt"].as_str().filter(|s|!s.trim().is_empty()&&s.chars().count()<=2000).is_none(){return Err("Invalid question".into())}
            match q["type"].as_str(){Some("text")=>{if q.get("options").is_some(){return Err("Text question cannot have options".into())}},Some("choice")=>{let options=q["options"].as_array().filter(|a|(2..=10).contains(&a.len())).ok_or("Invalid choices")?;let mut seen=std::collections::HashSet::new();for v in options{let v=v.as_str().filter(|s|!s.trim().is_empty()&&s.chars().count()<=200).ok_or("Invalid choice")?;if !seen.insert(v){return Err("Duplicate choice".into())}}},_=>return Err("Invalid question type".into())}
        }
    }
    let _=text;
    let encoded=serde_json::to_string(body).map_err(|e|e.to_string())?;
    let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    if let Some((worker,now))=lease{let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_worker_lease WHERE slot=1 AND run_id=? AND worker_id=? AND expires_at>?)",params![run,worker,now],|r|r.get(0)).map_err(|e|e.to_string())?;if !valid{return Err("Worker lease expired".into())}}
    let previous:Option<(String,String,String,String)>=tx.query_row("SELECT run_id,feedback_id,author,body FROM sprint_run_comments WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|e|e.to_string())?;
    if let Some((r,f,a,b))=previous{if r!=run||f!=feedback||a!=author||b!=encoded{return Err("Comment ID reused with different input".into())};return Ok(json!({"id":id,"runId":run,"feedbackId":feedback}))}
    let (raw,state):(String,String)=tx.query_row("SELECT payload,state FROM sprint_runs WHERE id=?",[run],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|"Run not found")?;
    if progress && !matches!(state.as_str(),"planning"|"building"|"publishing") {return Err("Run is not active".into())}
    let snapshot:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    if !snapshot["items"].as_array().is_some_and(|items|items.iter().any(|v|v["id"]==feedback)){return Err("Feedback is not in this sprint".into())}
    tx.execute("INSERT INTO sprint_run_comments(id,run_id,feedback_id,author,body) VALUES(?,?,?,?,?)",params![id,run,feedback,author,encoded]).map_err(|e|e.to_string())?;
    if author=="user"{tx.execute("UPDATE sprint_runs SET state='planning',revision=revision+1,payload=json_remove(payload,'$.approvedPlanHash') WHERE id=? AND state IN ('awaiting_approval','building')",[run]).map_err(|e|e.to_string())?;}
    tx.commit().map_err(|e|e.to_string())?;Ok(json!({"id":id,"runId":run,"feedbackId":feedback}))
}

/// Store a user's answer against a particular question; arbitrary comments do not satisfy it.
pub fn answer(db:&mut Connection,run:&str,feedback:&str,id:&str,question_comment:&str,question_id:&str,value:&str)->Result<Value,String>{
    for input in [run,feedback,id,question_comment]{uuid::Uuid::parse_str(input).map_err(|_|"Invalid UUID")?;}
    if question_id.is_empty()||question_id.len()>100||value.trim().is_empty()||value.chars().count()>16000{return Err("Invalid answer".into())}
    let body=json!({"text":value,"answerTo":{"commentId":question_comment,"questionId":question_id}}).to_string();
    let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let existing:Option<(String,String,String,String)>=tx.query_row("SELECT run_id,feedback_id,author,body FROM sprint_run_comments WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|e|e.to_string())?;
    if let Some((r,f,a,b))=existing{if r!=run||f!=feedback||a!="user"||b!=body{return Err("Comment ID reused with different input".into())};return Ok(json!({"id":id,"runId":run,"feedbackId":feedback}))}
    let raw:String=tx.query_row("SELECT body FROM sprint_run_comments WHERE id=? AND run_id=? AND feedback_id=? AND author='agent'",params![question_comment,run,feedback],|r|r.get(0)).map_err(|_|"Question not found")?;
    let question_body:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let question=question_body["questions"].as_array().and_then(|qs|qs.iter().find(|q|q["id"]==question_id)).ok_or("Question not found")?;
    if question["type"]=="choice"&&!question["options"].as_array().is_some_and(|options|options.iter().any(|option|option.as_str()==Some(value))){return Err("Answer is not an available choice".into())}
    let answered:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_run_comments WHERE run_id=? AND author='user' AND json_extract(body,'$.answerTo.commentId')=? AND json_extract(body,'$.answerTo.questionId')=?)",params![run,question_comment,question_id],|r|r.get(0)).map_err(|e|e.to_string())?;
    if answered{return Err("Question already answered".into())}
    tx.execute("INSERT INTO sprint_run_comments(id,run_id,feedback_id,author,body) VALUES(?,?,?,'user',?)",params![id,run,feedback,body]).map_err(|e|e.to_string())?;
    let unresolved=has_unanswered(&tx,run)?;
    if !unresolved{tx.execute("UPDATE sprint_runs SET state='planning',revision=revision+1,payload=json_remove(payload,'$.approvedPlanHash') WHERE id=? AND state IN ('awaiting_answers','awaiting_approval','building')",[run]).map_err(|e|e.to_string())?;}
    tx.commit().map_err(|e|e.to_string())?;Ok(json!({"id":id,"runId":run,"feedbackId":feedback}))
}

fn has_unanswered(db:&Connection,run:&str)->Result<bool,String>{
    db.query_row("SELECT EXISTS(SELECT 1 FROM sprint_run_comments q, json_each(q.body,'$.questions') question WHERE q.run_id=? AND q.author='agent' AND NOT EXISTS(SELECT 1 FROM sprint_run_comments a WHERE a.run_id=q.run_id AND a.feedback_id=q.feedback_id AND a.author='user' AND json_extract(a.body,'$.answerTo.commentId')=q.id AND json_extract(a.body,'$.answerTo.questionId')=json_extract(question.value,'$.id')))",[run],|r|r.get(0)).map_err(|e|e.to_string())
}

/// Return comments in creation order without loading unrelated feedback.
pub fn comments(db:&Connection,run:&str,feedback:&str,after:i64)->Result<Value,String>{
    for value in [run,feedback]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    if after<0{return Err("Invalid comment cursor".into())}
    let mut statement=db.prepare("SELECT seq,id,author,body,created_at FROM sprint_run_comments WHERE run_id=? AND feedback_id=? AND seq>? ORDER BY seq LIMIT 201").map_err(|e|e.to_string())?;
    let mut rows=statement.query(params![run,feedback,after]).map_err(|e|e.to_string())?;
    let mut values=Vec::new();
    while let Some(row)=rows.next().map_err(|e|e.to_string())?{
        let body:String=row.get(3).map_err(|e|e.to_string())?;
        values.push(json!({"sequence":row.get::<_,i64>(0).map_err(|e|e.to_string())?,"id":row.get::<_,String>(1).map_err(|e|e.to_string())?,"author":row.get::<_,String>(2).map_err(|e|e.to_string())?,"body":serde_json::from_str::<Value>(&body).map_err(|e|e.to_string())?,"createdAt":row.get::<_,String>(4).map_err(|e|e.to_string())?}));
    }
    let more=values.len()>200;if more{values.pop();}
    let next=if more{values.last().and_then(|v|v["sequence"].as_i64())}else{None};
    Ok(json!({"comments":values,"nextCursor":next}))
}

/// Freeze the ordered sprint and its current feedback revisions in one transaction.
pub fn start(db:&mut Connection, id:&str, sprint:&str, op:&str, expected_planning:i64)->Result<Value,String>{
    for value in [id,sprint,op]{uuid::Uuid::parse_str(value).map_err(|_|"Invalid UUID")?;}
    let request=json!({"action":"start","id":id,"sprintId":sprint,"opId":op,"planningRevision":expected_planning}).to_string();
    let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let old:Option<(String,String)>=tx.query_row("SELECT request,response FROM sprint_run_operations WHERE id=?",[op],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    if let Some((input,response))=old{if input!=request{return Err("Operation ID reused with different input".into())};return serde_json::from_str(&response).map_err(|e|e.to_string())}
    let (revision,raw):(i64,String)=tx.query_row("SELECT revision,plan FROM feedback_planning WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|e|e.to_string())?;
    if revision!=expected_planning{return Err("Sprint planning changed".into())}
    let plan:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let entry=plan["sprints"].as_array().and_then(|rows|rows.iter().find(|s|s["id"]==sprint)).ok_or("Sprint not found")?;
    if entry["archived"]==true{return Err("Sprint archived".into())}
    let members=entry["items"].as_array().filter(|a|!a.is_empty()).ok_or("Sprint has no feedback")?;
    let existing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_runs WHERE state NOT IN ('done','failed') AND (sprint_id=? OR json_extract(payload,'$.protocol')=2))",[sprint],|r|r.get(0)).map_err(|e|e.to_string())?;
    if existing{return Err("Sprint already started".into())}
    let mut items=Vec::with_capacity(members.len());let mut open=false;
    for member in members{
        let key=member.as_str().ok_or("Invalid feedback identity")?;
        let (item_revision,raw):(i64,String)=tx.query_row("SELECT revision,payload FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[key],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|"Feedback missing")?;
        let feedback:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
        if feedback["status"].as_str().unwrap_or("open")!="done"{open=true}
        items.push(json!({"id":key,"revision":item_revision}));
    }
    if !open{return Err("Sprint has no open feedback".into())}
    let payload=json!({"planningRevision":revision,"items":items});
    tx.execute("INSERT INTO sprint_runs VALUES(?,?,1,'queued',?)",params![id,sprint,payload.to_string()]).map_err(|e|e.to_string())?;
    let response=json!({"id":id,"sprintId":sprint,"revision":1,"state":"queued","payload":payload});
    tx.execute("INSERT INTO sprint_run_operations VALUES(?,?,?)",params![op,request,response.to_string()]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e|e.to_string())?;Ok(response)
}

/// Approve exactly the plan and feedback revisions that were presented.
/// Stale plans cannot start a build, even if the client still displays them.
pub fn approve(db: &mut Connection, id: &str, op: &str, revision: i64, expected_hash: &str) -> Result<Value, String> {
    uuid::Uuid::parse_str(id).map_err(|_| "Invalid run ID")?;
    uuid::Uuid::parse_str(op).map_err(|_| "Invalid operation ID")?;
    let request=json!({"action":"approve","id":id,"opId":op,"revision":revision,"planHash":expected_hash}).to_string();
    let tx=db.transaction().map_err(|e|e.to_string())?;
    let old:Option<(String,String)>=tx.query_row("SELECT request,response FROM sprint_run_operations WHERE id=?",[op],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    if let Some((input,response))=old { if input!=request{return Err("Operation ID reused with different input".into())};return serde_json::from_str(&response).map_err(|e|e.to_string()) }
    let (sprint,current,state,raw):(String,i64,String,String)=tx.query_row("SELECT sprint_id,revision,state,payload FROM sprint_runs WHERE id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(|e|e.to_string())?;
    if current!=revision||state!="awaiting_approval" {return Err("Run revision conflict".into())}
    let unresolved=has_unanswered(&tx,id)?;
    if unresolved{return Err("Unanswered questions remain".into())}
    let mut payload:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let last_comment:i64=tx.query_row("SELECT COALESCE(MAX(seq),0) FROM sprint_run_comments WHERE run_id=? AND NOT (author='agent' AND COALESCE(json_extract(body,'$.kind'),'')='progress')",[id],|r|r.get(0)).map_err(|e|e.to_string())?;
    if payload["planCommentSequence"].as_i64()!=Some(last_comment){return Err("Comments changed after the plan".into())}
    let plan=payload.get("plan").filter(|p|p.is_object()).ok_or("Missing plan")?;
    let hash=format!("{:x}",Sha256::digest(serde_json::to_vec(plan).map_err(|e|e.to_string())?));
    if hash!=expected_hash {return Err("Plan changed".into())}
    let planning_json:String=tx.query_row("SELECT plan FROM feedback_planning WHERE id=1",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if payload["planningRevision"].as_i64().is_none(){return Err("Invalid planning snapshot".into())}
    let items=payload["items"].as_array().filter(|a|!a.is_empty()).ok_or("Missing feedback snapshot")?;
    let current_plan:Value=serde_json::from_str(&planning_json).map_err(|e|e.to_string())?;
    let current_sprint=current_plan["sprints"].as_array().and_then(|rows|rows.iter().find(|s|s["id"]==sprint)).ok_or("Sprint not found")?;
    if current_sprint["archived"]==true{return Err("Sprint archived".into())}
    let membership=current_sprint["items"].as_array().ok_or("Invalid sprint membership")?;
    if membership.len()!=items.len()||!membership.iter().zip(items).all(|(id,item)|id.as_str().is_some()&&id==&item["id"]){return Err("Sprint membership changed".into())}
    for item in items {
        let feedback=item["id"].as_str().ok_or("Invalid feedback snapshot")?;
        let expected=item["revision"].as_i64().ok_or("Invalid feedback revision")?;
        let actual:Option<i64>=tx.query_row("SELECT revision FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
        if actual!=Some(expected){return Err("Feedback changed".into())}
    }
    payload["approvedPlanHash"]=json!(hash);
    tx.execute("UPDATE sprint_runs SET revision=revision+1,state='building',payload=? WHERE id=?",params![payload.to_string(),id]).map_err(|e|e.to_string())?;
    let response=json!({"id":id,"sprintId":sprint,"revision":revision+1,"state":"building","payload":payload});
    tx.execute("INSERT INTO sprint_run_operations VALUES(?,?,?)",params![op,request,response.to_string()]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e|e.to_string())?;Ok(response)
}

/// Compare-and-swap a run. Identical operation IDs replay; changed requests do not.
pub fn save(db: &mut Connection, request: &Value) -> Result<Value, String> {
    save_inner(db,request,None)
}
/// Worker mutations are fenced by the active lease inside the same transaction.
pub fn save_claimed(db:&mut Connection,request:&Value,worker:&str,now:i64)->Result<Value,String>{
    uuid::Uuid::parse_str(worker).map_err(|_|"Invalid worker ID")?;
    if now<0{return Err("Invalid lease time".into())}
    save_inner(db,request,Some((worker,now)))
}
fn hex_digest(value:&Value,lengths:&[usize])->bool{
    value.as_str().is_some_and(|s|lengths.contains(&s.len())&&s.bytes().all(|c|c.is_ascii_hexdigit()&&!c.is_ascii_uppercase()))
}
/// Publication is fenced against changes made after the user approved.
pub(crate) fn verify_build_handoff(db:&Connection,id:&str,sprint:&str,approved:&Value,next:&Value)->Result<(),String>{
    let plan=approved.get("plan").filter(|v|v.is_object()).ok_or("Missing plan")?;
    let hash=format!("{:x}",Sha256::digest(serde_json::to_vec(plan).map_err(|e|e.to_string())?));
    if approved["approvedPlanHash"].as_str()!=Some(hash.as_str())||approved["planHash"].as_str()!=Some(hash.as_str()){return Err("Approved plan changed".into())}
    if !hex_digest(&plan["baseCommit"],&[40,64])||!hex_digest(&next["buildCommit"],&[40,64])||!hex_digest(&next["releaseSha256"],&[64])||!next["releaseVersionCode"].as_i64().is_some_and(|v|v>0&&v<=2_100_000_000){return Err("Invalid build receipt".into())}
    if has_unanswered(db,id)?{return Err("Unanswered questions remain".into())}
    let last:i64=db.query_row("SELECT COALESCE(MAX(seq),0) FROM sprint_run_comments WHERE run_id=? AND NOT (author='agent' AND COALESCE(json_extract(body,'$.kind'),'')='progress')",[id],|r|r.get(0)).map_err(|e|e.to_string())?;
    if approved["planCommentSequence"].as_i64()!=Some(last){return Err("Comments changed after approval".into())}
    let raw:String=db.query_row("SELECT plan FROM feedback_planning WHERE id=1",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if approved["planningRevision"].as_i64().is_none(){return Err("Invalid planning snapshot".into())}
    let plan:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
    let entry=plan["sprints"].as_array().and_then(|v|v.iter().find(|v|v["id"]==sprint)).ok_or("Sprint not found")?;
    let items=approved["items"].as_array().ok_or("Missing feedback snapshot")?;
    let members=entry["items"].as_array().ok_or("Invalid sprint membership")?;
    if entry["archived"]==true||items.len()!=members.len()||!items.iter().zip(members).all(|(item,id)|item["id"]==*id){return Err("Sprint membership changed".into())}
    for item in items{
        let feedback=item["id"].as_str().ok_or("Invalid feedback snapshot")?;
        let actual:Option<i64>=db.query_row("SELECT revision FROM entities WHERE id=? AND kind='feedback' AND deleted=0",[feedback],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
        let expected=item["revision"].as_i64().ok_or("Invalid feedback revision")?;
        if actual!=Some(expected){return Err("Feedback changed".into())}
    }
    Ok(())
}
fn save_inner(db: &mut Connection, request: &Value, lease:Option<(&str,i64)>) -> Result<Value, String> {
    let id = request["id"].as_str().ok_or("Missing run ID")?;
    let sprint = request["sprintId"].as_str().ok_or("Missing sprint ID")?;
    let op = request["opId"].as_str().ok_or("Missing operation ID")?;
    for value in [id, sprint, op] { uuid::Uuid::parse_str(value).map_err(|_| "Invalid UUID")?; }
    let base = request["revision"].as_i64().filter(|n| *n >= 0).ok_or("Invalid revision")?;
    let state = request["state"].as_str().filter(|s| matches!(*s, "queued"|"planning"|"awaiting_answers"|"awaiting_approval"|"building"|"publishing"|"done"|"failed")).ok_or("Invalid state")?;
    let payload = request.get("payload").filter(|v| v.is_object()).ok_or("Invalid payload")?;
    let input = serde_json::to_string(request).map_err(|e|e.to_string())?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    if let Some((worker,now))=lease{let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sprint_worker_lease WHERE slot=1 AND run_id=? AND worker_id=? AND expires_at>?)",params![id,worker,now],|r|r.get(0)).map_err(|e|e.to_string())?;if !valid{return Err("Worker lease expired".into())}}
    let old: Option<(String,String)> = tx.query_row("SELECT request,response FROM sprint_run_operations WHERE id=?", [op], |r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|e|e.to_string())?;
    if let Some((previous,response)) = old {
        if previous != input { return Err("Operation ID reused with different input".into()); }
        return serde_json::from_str(&response).map_err(|e|e.to_string());
    }
    let existing: Option<(String,i64,String,String)> = tx.query_row("SELECT sprint_id,revision,state,payload FROM sprint_runs WHERE id=?", [id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|e|e.to_string())?;
    let mut stored=payload.clone();
    match existing {
        Some((owner, revision, previous, raw)) if owner == sprint && revision == base && matches!((previous.as_str(),state), ("queued","planning")|("planning","awaiting_answers")|("planning","awaiting_approval")|("awaiting_answers","planning")|("awaiting_approval","planning")|("planning","failed")|("building","failed")|("building","awaiting_answers")|("building","publishing")|("publishing","done")|("publishing","failed")) => {
            let frozen:Value=serde_json::from_str(&raw).map_err(|e|e.to_string())?;
            if frozen.get("items")!=payload.get("items")||frozen.get("planningRevision")!=payload.get("planningRevision"){return Err("Sprint snapshot cannot be changed".into())}
            if matches!(previous.as_str(),"building"|"publishing"){
                for key in ["plan","planHash","approvedPlanHash","planCommentSequence"]{if frozen.get(key)!=payload.get(key){return Err("Approved plan cannot be changed".into())}}
            }
            if previous=="publishing"{for key in ["buildCommit","releaseSha256","releaseVersionCode"]{if frozen.get(key)!=payload.get(key){return Err("Build receipt cannot be changed".into())}}}
            if state=="awaiting_answers"&&lease.is_some()&&!has_unanswered(&tx,id)?{return Err("Questions already answered".into())}
            if state=="awaiting_approval"{
                if has_unanswered(&tx,id)?{return Err("Unanswered questions remain".into())}
                let plan=stored.get("plan").filter(|v|v.is_object()).ok_or("Missing plan")?;
                let hash=format!("{:x}",Sha256::digest(serde_json::to_vec(plan).map_err(|e|e.to_string())?));
                let seq:i64=tx.query_row("SELECT COALESCE(MAX(seq),0) FROM sprint_run_comments WHERE run_id=? AND NOT (author='agent' AND COALESCE(json_extract(body,'$.kind'),'')='progress')",[id],|r|r.get(0)).map_err(|e|e.to_string())?;
                if stored["planCommentSequence"].as_i64()!=Some(seq){return Err("Comments changed while planning".into())};stored["planHash"]=json!(hash)
            }
            if state=="publishing"{verify_build_handoff(&tx,id,sprint,&frozen,&stored)?}
            if state=="done"{
                verify_build_handoff(&tx,id,sprint,&frozen,&stored)?;
                let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM apk_releases WHERE run_id=? AND version_code=? AND sha256=?)",params![id,frozen["releaseVersionCode"].as_i64().ok_or("Invalid release")?,frozen["releaseSha256"].as_str().ok_or("Invalid release")?],|r|r.get(0)).map_err(|e|e.to_string())?;
                if !exists{return Err("APK release not published".into())}
            }
            tx.execute("UPDATE sprint_runs SET revision=revision+1,state=?,payload=? WHERE id=?",params![state,stored.to_string(),id]).map_err(|e|e.to_string())?;
        }
        _ => return Err("Run revision conflict".into()),
    }
    let response=json!({"id":id,"sprintId":sprint,"revision":base+1,"state":state,"payload":stored});
    // A planning lease must not survive the handoff to the user. Otherwise an
    // immediate approval can make its later expiry look like a failed build.
    if lease.is_some()&&matches!(state,"awaiting_answers"|"awaiting_approval"|"done"|"failed"){
        tx.execute("DELETE FROM sprint_worker_lease WHERE slot=1 AND run_id=?",[id]).map_err(|e|e.to_string())?;
    }
    tx.execute("INSERT INTO sprint_run_operations VALUES(?,?,?)",params![op,input,response.to_string()]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e|e.to_string())?;
    Ok(response)
}

#[cfg(test)]
mod tests {
    #[test] fn publish_handoff_requires_unchanged_approved_inputs_and_matching_build_receipt(){
        use super::*;
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute_batch("CREATE TABLE feedback_planning(id INTEGER PRIMARY KEY,revision INTEGER,plan TEXT);CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER,payload TEXT);").unwrap();
        let run=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();let item=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();
        let plan=json!({"text":"Plan","baseCommit":"a".repeat(40)});let hash=format!("{:x}",Sha256::digest(serde_json::to_vec(&plan).unwrap()));
        let payload=json!({"items":[{"id":item,"revision":2}],"planningRevision":7,"plan":plan,"planHash":hash,"approvedPlanHash":hash,"planCommentSequence":0});
        db.execute("INSERT INTO feedback_planning VALUES(1,7,?)",[json!({"sprints":[{"id":sprint,"items":[item]}]}).to_string()]).unwrap();
        db.execute("INSERT INTO entities VALUES(?,'feedback',2,0,'{}')",[&item]).unwrap();db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'building',?)",params![run,sprint,payload.to_string()]).unwrap();
        db.execute("INSERT INTO sprint_worker_lease VALUES(1,?,?,100)",params![run,worker]).unwrap();
        let progress=uuid::Uuid::new_v4().to_string();
        comment_claimed(&mut db,&run,&item,&progress,&worker,1,&json!({"kind":"progress","text":"Ik onderzoek de code."})).unwrap();
        assert!(comment(&mut db,&run,&item,&uuid::Uuid::new_v4().to_string(),"user",&json!({"kind":"progress","text":"Wijziging"})).is_err());
        assert_eq!(build_context(&mut db,&run).unwrap()["commentSequence"],0);
        assert_eq!(build_context(&mut db,&run).unwrap()["run"]["id"],run);
        db.execute("UPDATE feedback_planning SET revision=8,plan=?",[json!({"sprints":[{"id":sprint,"items":[item]},{"id":uuid::Uuid::new_v4().to_string(),"items":[]}]}).to_string()]).unwrap();
        assert_eq!(build_context(&mut db,&run).unwrap()["run"]["id"],run);
        let mut result=payload.clone();result["buildCommit"]=json!("b".repeat(40));result["releaseSha256"]=json!("c".repeat(64));result["releaseVersionCode"]=json!(2);
        let mut request=json!({"id":run,"sprintId":sprint,"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"state":"publishing","payload":result});
        db.execute("UPDATE entities SET revision=3",[]).unwrap();assert_eq!(build_context(&mut db,&run).unwrap_err(),"Feedback changed");assert_eq!(save_claimed(&mut db,&request,&worker,2).unwrap_err(),"Feedback changed");db.execute("UPDATE entities SET revision=2",[]).unwrap();
        request["payload"]["plan"]["text"]=json!("changed");assert_eq!(save_claimed(&mut db,&request,&worker,2).unwrap_err(),"Approved plan cannot be changed");
        request["payload"]["plan"]=payload["plan"].clone();let published=save_claimed(&mut db,&request,&worker,2).unwrap();assert_eq!(published["state"],"publishing");
        db.execute("UPDATE entities SET revision=3",[]).unwrap();assert_eq!(claim(&mut db,&worker,3,10_000).unwrap_err(),"Feedback changed");db.execute("UPDATE entities SET revision=2",[]).unwrap();assert!(claim(&mut db,&worker,3,10_000).unwrap().is_some());
        crate::apk_release::init(&db).unwrap();let done=json!({"id":run,"sprintId":sprint,"opId":uuid::Uuid::new_v4().to_string(),"revision":2,"state":"done","payload":published["payload"]});
        assert_eq!(save_claimed(&mut db,&done,&worker,3).unwrap_err(),"APK release not published");
        db.execute("INSERT INTO apk_releases(version_code,version_name,sha256,apk,run_id) VALUES(2,'test',?,x'00',?)",params!["c".repeat(64),run]).unwrap();
        assert_eq!(save_claimed(&mut db,&done,&worker,3).unwrap()["state"],"done");
    }
    #[test] fn planning_context_binds_feedback_and_comments_to_frozen_sprint() {
        use super::*;
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute_batch("CREATE TABLE feedback_planning(id INTEGER PRIMARY KEY,revision INTEGER,plan TEXT); CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,payload TEXT,revision INTEGER,deleted INTEGER);").unwrap();
        let run=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();let feedback=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO feedback_planning VALUES(1,7,?)",[json!({"sprints":[{"id":sprint,"name":"Sprint","items":[feedback]}]}).to_string()]).unwrap();
        db.execute("INSERT INTO entities VALUES(?,'feedback',?,2,0)",params![feedback,json!({"text":"Fixture"}).to_string()]).unwrap();
        db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'planning',?)",params![run,sprint,json!({"planningRevision":7,"items":[{"id":feedback,"revision":2}]}).to_string()]).unwrap();
        comment(&mut db,&run,&feedback,&uuid::Uuid::new_v4().to_string(),"user",&json!({"text":"Extra context"})).unwrap();
        let snapshot=planning_context(&mut db,&run).unwrap();
        assert_eq!(snapshot["items"][0]["payload"]["text"],"Fixture");
        assert_eq!(snapshot["comments"][0]["feedbackId"],feedback);
        assert_eq!(snapshot["commentSequence"],1);
        let worker=uuid::Uuid::new_v4().to_string();
        claim(&mut db,&worker,1000,60_000).unwrap();
        let question=uuid::Uuid::new_v4().to_string();
        comment_claimed(&mut db,&run,&feedback,&question,&worker,1001,&json!({"text":"Vraag","questions":[{"id":"q","type":"text","prompt":"Waarom?"}]})).unwrap();
        answer(&mut db,&run,&feedback,&uuid::Uuid::new_v4().to_string(),&question,"q","Daarom").unwrap();
        let request=json!({"id":run,"sprintId":sprint,"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"state":"awaiting_answers","payload":snapshot["run"]["payload"]});
        assert_eq!(save_claimed(&mut db,&request,&worker,1002).unwrap_err(),"Questions already answered");
        db.execute("UPDATE entities SET revision=3",[]).unwrap();
        assert_eq!(planning_context(&mut db,&run).unwrap_err(),"Feedback changed");
    }
    use super::*;
    #[test] fn lease_is_exclusive_fenced_and_respects_waiting_sprints(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        let first=uuid::Uuid::new_v4().to_string();let second=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let other=uuid::Uuid::new_v4().to_string();
        for id in [&first,&second]{db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'queued','{}')",params![id,sprint]).unwrap();}
        assert_eq!(claim(&mut db,&worker,1000,10000).unwrap().unwrap()["run"]["id"],first);
        assert!(claim(&mut db,&other,1001,10000).unwrap().is_none());
        let request=json!({"id":first,"sprintId":sprint,"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"state":"planning","payload":{}});
        assert!(save_claimed(&mut db,&request,&other,1001).is_err());
        assert!(save_claimed(&mut db,&request,&worker,11000).is_err());
        assert_eq!(claim(&mut db,&other,11000,10000).unwrap().unwrap()["run"]["id"],first);
        assert!(save_claimed(&mut db,&request,&worker,11001).is_err());
        assert_eq!(save_claimed(&mut db,&request,&other,11001).unwrap()["state"],"planning");
        db.execute("UPDATE sprint_runs SET state='awaiting_answers' WHERE id=?",[&first]).unwrap();
        assert!(claim(&mut db,&other,11002,10000).unwrap().is_none());
        db.execute("UPDATE sprint_runs SET state='done' WHERE id=?",[&first]).unwrap();
        assert!(release(&mut db,&other,&first).unwrap());
        assert_eq!(claim(&mut db,&worker,11003,10000).unwrap().unwrap()["run"]["id"],second);
    }
    #[test] fn expired_build_is_not_replayed_or_released_as_if_safe(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        let run=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();let next=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'building','{}')",params![run,sprint]).unwrap();
        assert!(claim_matching(&mut db,&worker,999,10_000,true).unwrap().is_none());
        assert!(claim(&mut db,&worker,1_000,10_000).unwrap().is_some());
        assert!(!release(&mut db,&worker,&run).unwrap());
        assert!(claim(&mut db,&next,11_000,10_000).unwrap().is_none());
        let result=get(&db,&run).unwrap();assert_eq!(result["state"],"failed");assert_eq!(result["payload"]["recoveryReason"],"worker_lease_expired");
    }
    #[test] fn planning_handoff_releases_lease_before_approval(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        let run=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'planning','{}')",params![run,sprint]).unwrap();
        claim_matching(&mut db,&worker,1_000,10_000,true).unwrap().unwrap();
        let request=json!({"id":run,"sprintId":sprint,"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"state":"awaiting_approval","payload":{"plan":{"text":"Plan"},"planCommentSequence":0}});
        save_claimed(&mut db,&request,&worker,1001).unwrap();
        db.execute("UPDATE sprint_runs SET state='building' WHERE id=?",[&run]).unwrap();
        assert!(claim_matching(&mut db,&worker,11_000,10_000,true).unwrap().is_none());
        assert_eq!(get(&db,&run).unwrap()["state"],"building");
        assert!(claim(&mut db,&worker,11_001,10_000).unwrap().is_some());
    }
    #[test] fn comments_are_bound_to_sprint_and_replayed_without_duplication(){
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        let run=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();let feedback=uuid::Uuid::new_v4().to_string();let id=uuid::Uuid::new_v4().to_string();
        let payload=json!({"items":[{"id":feedback,"revision":1}]});
        db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'planning',?)",params![run,sprint,payload.to_string()]).unwrap();
        let body=json!({"text":"Welke indeling?","questions":[{"id":"layout","prompt":"Kies een indeling","type":"choice","options":["Links","Boven"]}]});
        let saved=comment(&mut db,&run,&feedback,&id,"agent",&body).unwrap();assert_eq!(comment(&mut db,&run,&feedback,&id,"agent",&body).unwrap(),saved);
        assert!(comment(&mut db,&run,&feedback,&id,"user",&body).is_err());
        assert!(comment(&mut db,&run,&uuid::Uuid::new_v4().to_string(),&uuid::Uuid::new_v4().to_string(),"user",&json!({"text":"antwoord"})).is_err());
        assert_eq!(db.query_row("SELECT count(*) FROM sprint_run_comments",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        let page=comments(&db,&run,&feedback,0).unwrap();assert_eq!(page["comments"][0]["body"],body);assert!(page["nextCursor"].is_null());
        let answer_id=uuid::Uuid::new_v4().to_string();
        assert!(answer(&mut db,&run,&feedback,&answer_id,&id,"layout","Anders").is_err());
        let accepted=answer(&mut db,&run,&feedback,&answer_id,&id,"layout","Links").unwrap();
        assert_eq!(answer(&mut db,&run,&feedback,&answer_id,&id,"layout","Links").unwrap(),accepted);
        assert!(answer(&mut db,&run,&feedback,&uuid::Uuid::new_v4().to_string(),&id,"layout","Boven").is_err());
        assert_eq!(comments(&db,&run,&feedback,page["comments"][0]["sequence"].as_i64().unwrap()).unwrap()["comments"].as_array().unwrap().len(),1);
    }
    #[test] fn start_freezes_membership_and_refuses_duplicate_active_runs() {
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute_batch("CREATE TABLE feedback_planning(id INTEGER PRIMARY KEY,revision INTEGER,plan TEXT); CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,payload TEXT,revision INTEGER,deleted INTEGER);").unwrap();
        let sprint=uuid::Uuid::new_v4().to_string();let run=uuid::Uuid::new_v4().to_string();let op=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO feedback_planning VALUES(1,7,?)",[json!({"sprints":[{"id":sprint,"items":["item"]}]}).to_string()]).unwrap();
        db.execute("INSERT INTO entities VALUES('item','feedback','{\"status\":\"open\"}',4,0)",[]).unwrap();
        assert!(start(&mut db,&run,&sprint,&op,6).is_err());
        let first=start(&mut db,&run,&sprint,&op,7).unwrap();assert_eq!(first["payload"]["items"][0]["revision"],4);
        assert_eq!(start(&mut db,&run,&sprint,&op,7).unwrap(),first);
        assert!(start(&mut db,&uuid::Uuid::new_v4().to_string(),&sprint,&uuid::Uuid::new_v4().to_string(),7).is_err());
    }
    #[test] fn retries_are_idempotent_and_conflicts_do_not_overwrite() {
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        let mut r=json!({"id":uuid::Uuid::new_v4().to_string(),"sprintId":uuid::Uuid::new_v4().to_string(),"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"state":"planning","payload":{}});
        db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'queued','{}')",params![r["id"].as_str().unwrap(),r["sprintId"].as_str().unwrap()]).unwrap();
        let first=save(&mut db,&r).unwrap();assert_eq!(first,save(&mut db,&r).unwrap());
        r["state"]=json!("awaiting_answers");assert!(save(&mut db,&r).is_err());
        r["opId"]=json!(uuid::Uuid::new_v4().to_string());assert!(save(&mut db,&r).is_err());
        r["revision"]=json!(2);assert_eq!(save(&mut db,&r).unwrap()["revision"],3);
    }
    #[test] fn approval_rejects_changed_feedback_and_replays_success() {
        let mut db=Connection::open_in_memory().unwrap();init(&db).unwrap();
        db.execute_batch("CREATE TABLE feedback_planning(id INTEGER PRIMARY KEY,revision INTEGER,plan TEXT); CREATE TABLE entities(id TEXT PRIMARY KEY,kind TEXT,revision INTEGER,deleted INTEGER);").unwrap();
        let feedback=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO entities VALUES(?,'feedback',2,0)",[&feedback]).unwrap();
        let id=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO feedback_planning VALUES(1,7,?)",[json!({"sprints":[{"id":sprint,"items":[feedback]}]}).to_string()]).unwrap();
        let plan=json!({"text":"Plan"});let hash=format!("{:x}",Sha256::digest(serde_json::to_vec(&plan).unwrap()));
        let payload=json!({"plan":plan,"planningRevision":7,"planCommentSequence":0,"items":[{"id":feedback,"revision":2}]});
        db.execute("INSERT INTO sprint_runs VALUES(?,?,3,'awaiting_approval',?)",params![id,sprint,payload.to_string()]).unwrap();
        let op=uuid::Uuid::new_v4().to_string();
        db.execute("UPDATE feedback_planning SET plan=?",[json!({"sprints":[{"id":sprint,"items":[feedback,"other"]}]}).to_string()]).unwrap();
        assert!(approve(&mut db,&id,&op,3,&hash).is_err());
        db.execute("UPDATE feedback_planning SET plan=?",[json!({"sprints":[{"id":sprint,"items":[feedback]}]}).to_string()]).unwrap();
        db.execute("UPDATE feedback_planning SET revision=8",[]).unwrap();
        db.execute("UPDATE entities SET revision=3",[]).unwrap();
        assert!(approve(&mut db,&id,&op,3,&hash).is_err());
        db.execute("UPDATE entities SET revision=2",[]).unwrap();
        let question=uuid::Uuid::new_v4().to_string();
        comment(&mut db,&id,&feedback,&question,"agent",&json!({"text":"Vraag","questions":[{"id":"why","type":"text","prompt":"Waarom?"}]})).unwrap();
        assert_eq!(approve(&mut db,&id,&op,3,&hash).unwrap_err(),"Unanswered questions remain");
        answer(&mut db,&id,&feedback,&uuid::Uuid::new_v4().to_string(),&question,"why","Omdat het nodig is").unwrap();
        assert_eq!(approve(&mut db,&id,&op,3,&hash).unwrap_err(),"Run revision conflict");
        let stale=json!({"id":id,"sprintId":sprint,"opId":uuid::Uuid::new_v4().to_string(),"revision":4,"state":"awaiting_approval","payload":payload});
        assert_eq!(save(&mut db,&stale).unwrap_err(),"Comments changed while planning");
        let mut updated=stale;updated["opId"]=json!(uuid::Uuid::new_v4().to_string());updated["payload"]["planCommentSequence"]=json!(2);
        let replanned=save(&mut db,&updated).unwrap();
        assert_eq!(replanned["payload"]["planCommentSequence"],2);
        let result=approve(&mut db,&id,&op,5,&hash).unwrap();
        assert_eq!(result["state"],"building");assert_eq!(approve(&mut db,&id,&op,5,&hash).unwrap(),result);
        assert!(approve(&mut db,&id,&uuid::Uuid::new_v4().to_string(),5,&hash).is_err());
        comment(&mut db,&id,&feedback,&uuid::Uuid::new_v4().to_string(),"user",&json!({"text":"Toch een wijziging"})).unwrap();
        assert_eq!(get(&db,&id).unwrap()["state"],"planning");
    }
}
