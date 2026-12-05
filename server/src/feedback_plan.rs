//! Feedback planning is independent of the feedback payload and its sync revision.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;
type Result<T> = std::result::Result<T, String>;
fn err(e: impl ToString) -> String {
    e.to_string()
}
pub const SCHEMA:&str="CREATE TABLE IF NOT EXISTS feedback_planning(id INTEGER PRIMARY KEY CHECK(id=1),revision INTEGER NOT NULL,plan TEXT NOT NULL);CREATE TABLE IF NOT EXISTS feedback_plan_operations(id TEXT PRIMARY KEY,input TEXT NOT NULL,result TEXT NOT NULL);";
pub fn init(c: &Connection) -> Result<()> {
    c.execute_batch(SCHEMA).map_err(err)?;
    c.execute(
        "INSERT OR IGNORE INTO feedback_planning VALUES(1,0,?)",
        [json!({"inbox":[],"sprints":[],"backlog":[]}).to_string()],
    )
    .map_err(err)?;
    Ok(())
}
fn records(c: &Connection) -> Result<Vec<Value>> {
    let mut q=c.prepare("SELECT id,json_remove(payload,'$.image'),revision,deleted,COALESCE(length(json_extract(payload,'$.image')),0)>0 FROM entities WHERE kind='feedback' ORDER BY rowid DESC").map_err(err)?;
    let values=q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,bool>(3)?,r.get::<_,bool>(4)?))).map_err(err)?.map(|r|{let(id,p,revision,deleted,legacy_image)=r.map_err(err)?;Ok(json!({"id":id,"payload":serde_json::from_str::<Value>(&p).map_err(err)?,"revision":revision,"deleted":deleted,"hasLegacyImage":legacy_image}))}).collect::<Result<Vec<_>>>()?;
    Ok(values)
}
fn normalize(c: &Connection, plan: &Value) -> Result<Value> {
    let rows = records(c)?;
    let known: HashSet<_> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
    let live: HashSet<_> = rows
        .iter()
        .filter(|r| r["deleted"] != true)
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    let mut seen = HashSet::new();
    let mut items = |input: &Value| -> Result<Value> {
        let a = input
            .as_array()
            .filter(|a| a.len() <= 10000)
            .ok_or("Invalid item list")?;
        let mut out = vec![];
        for v in a {
            let id = v.as_str().ok_or("Invalid feedback identity")?;
            if !known.contains(id) {
                return Err("Unknown feedback item".into());
            }
            if !seen.insert(id.to_owned()) {
                return Err("Feedback occurs in more than one position".into());
            }
            if live.contains(id) {
                out.push(json!(id))
            }
        }
        Ok(json!(out))
    };
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    let mut sprints = vec![];
    let inbox = items(&plan["inbox"])?;
    for sprint in plan["sprints"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .ok_or("Invalid sprint list")?
    {
        let id = sprint["id"].as_str().ok_or("Missing sprint identity")?;
        uuid::Uuid::parse_str(id).map_err(err)?;
        if !ids.insert(id) {
            return Err("Duplicate sprint identity".into());
        }
        let name = sprint["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && s.chars().count() <= 100 && !s.chars().any(char::is_control)
            })
            .ok_or("Use a sprint name of 1–100 characters")?;
        if !names.insert(name.to_lowercase()) {
            return Err("Sprint names must be unique".into());
        }
        if sprint.get("archived").is_some_and(|v| !v.is_boolean()) {
            return Err("Invalid archive state".into());
        }
        let mut normalized = json!({"id":id,"name":name,"items":items(&sprint["items"])?});
        let valid_number = |s: &str| {
            !s.is_empty()
                && s.len() <= 100
                && !s.starts_with('0')
                && s.bytes().all(|c| c.is_ascii_digit())
        };
        if let Some(number) = sprint.get("number") {
            let number = number
                .as_str()
                .filter(|s| valid_number(s))
                .ok_or("Invalid sprint number")?;
            normalized["number"] = json!(number);
        } else if valid_number(name) {
            normalized["number"] = json!(name);
        }
        if sprint["archived"] == true {
            let at = sprint["archivedAt"]
                .as_str()
                .ok_or("Missing archive timestamp")?;
            chrono::DateTime::parse_from_rfc3339(at).map_err(err)?;
            normalized["archived"] = json!(true);
            normalized["archivedAt"] = json!(at);
        } else if !sprint["archivedAt"].is_null() {
            return Err("Archive timestamp requires an archived sprint".into());
        }
        sprints.push(normalized);
    }
    let backlog = items(&plan["backlog"])?;
    let mut new_items = Vec::new();
    for row in &rows {
        let id = row["id"].as_str().unwrap();
        if row["deleted"] != true && !seen.contains(id) {
            new_items.push(json!(id));
        }
    }
    new_items.extend(inbox.as_array().unwrap().iter().cloned());
    new_items.extend(backlog.as_array().unwrap().iter().cloned());
    Ok(json!({"inbox":[],"sprints":sprints,"backlog":new_items}))
}
pub fn read_on(c: &Connection) -> Result<Value> {
    let (revision, raw): (i64, String) = c
        .query_row(
            "SELECT revision,plan FROM feedback_planning WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(err)?;
    Ok(json!({"revision":revision,"plan":normalize(c,&serde_json::from_str(&raw).map_err(err)?)?}))
}
pub fn read(path: &str) -> Result<Value> {
    let c = crate::open(path)?;
    read_on(&c)
}
pub fn save(path: &str, input: &Value) -> Result<Value> {
    let op = input["opId"].as_str().ok_or("Missing operation identity")?;
    uuid::Uuid::parse_str(op).map_err(err)?;
    let revision = input["revision"]
        .as_i64()
        .filter(|v| *v >= 0)
        .ok_or("Missing planning revision")?;
    let mut c = crate::open(path)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)?;
    if let Some((old, result)) = tx
        .query_row(
            "SELECT input,result FROM feedback_plan_operations WHERE id=?",
            [op],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(err)?
    {
        if old != input.to_string() {
            return Err("Operation identity reused for another planning change".into());
        }
        return serde_json::from_str(&result).map_err(err);
    }
    let current: i64 = tx
        .query_row(
            "SELECT revision FROM feedback_planning WHERE id=1",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    if current != revision {
        return Err("Planning gewijzigd in een ander venster. Laad de actuele planning en probeer opnieuw; je keuze is niet toegepast.".into());
    }
    let plan = normalize(&tx, &input["plan"])?;
    let previous = read_on(&tx)?;
    guard_archived(&previous["plan"], &plan)?;
    tx.execute(
        "UPDATE feedback_planning SET revision=revision+1,plan=? WHERE id=1",
        [plan.to_string()],
    )
    .map_err(err)?;
    let result = json!({"revision":revision+1,"plan":plan});
    tx.execute(
        "INSERT INTO feedback_plan_operations VALUES(?,?,?)",
        params![op, input.to_string(), result.to_string()],
    )
    .map_err(err)?;
    crate::live_store::office(&tx)?;
    tx.commit().map_err(err)?;
    Ok(result)
}
pub fn sprints(path: &str) -> Result<Value> {
    all_sprints(path, false)
}
pub fn all_sprints(path: &str, include_archived: bool) -> Result<Value> {
    let c = crate::open(path)?;
    let plan = read_on(&c)?;
    let rows = records(&c)?;
    let list = plan["plan"]["sprints"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s|include_archived||s["archived"]!=true)
        .map(|s| {
            let ids = s["items"].as_array().unwrap();
            let open = ids
                .iter()
                .filter(|id| {
                    rows.iter()
                        .any(|r| r["id"] == **id && r["payload"]["status"] != "done")
                })
                .count();
            json!({"id":s["id"],"name":s["name"],"items":ids.len(),"open":open,"archived":s["archived"]==true,"archivedAt":s["archivedAt"]})
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"revision":plan["revision"],"sprints":list,"archivedCount":plan["plan"]["sprints"].as_array().unwrap().iter().filter(|s|s["archived"]==true).count()}),
    )
}
pub fn sprint(path: &str, id_or_name: &str) -> Result<Value> {
    let mut c = crate::open(path)?;
    let tx = c.transaction().map_err(err)?;
    let plan = read_on(&tx)?;
    let sprints = plan["plan"]["sprints"].as_array().unwrap();
    let s = sprints
        .iter()
        .find(|s| s["id"] == id_or_name)
        .or_else(|| {
            sprints.iter().find(|s| {
                s["name"]
                    .as_str()
                    .is_some_and(|n| n.to_lowercase() == id_or_name.to_lowercase())
            })
        })
        .ok_or("Sprint not found")?;
    let rows = records(&tx)?;
    let items=s["items"].as_array().unwrap().iter().enumerate().filter_map(|(n,id)|rows.iter().find(|r|r["id"]==*id).map(|r|{let p=&r["payload"];json!({"priority":n+1,"id":id,"revision":r["revision"],"text":p["text"],"status":p["status"].as_str().unwrap_or("open"),"context":p["context"],"attachments":p["attachments"].as_array().unwrap_or(&vec![]).iter().map(|a|json!({"id":a["id"],"name":a["name"],"mime":a["mime"],"path":format!("/v1/feedback/images/{}/{}",id.as_str().unwrap(),a["id"].as_str().unwrap_or(""))})).collect::<Vec<_>>(),"hasLegacyImage":r["hasLegacyImage"],"recordPath":format!("/v1/feedback/items/{}",id.as_str().unwrap())})})).collect::<Vec<_>>();
    Ok(
        json!({"format":"feedback-sprint","version":1,"planningRevision":plan["revision"],"sprint":{"id":s["id"],"name":s["name"],"archived":s["archived"]==true,"archivedAt":s["archivedAt"]},"items":items}),
    )
}

pub fn record(path: &str, id: &str) -> Result<Value> {
    let c = crate::open(path)?;
    let (raw, revision): (String, i64) = c
        .query_row(
            "SELECT payload,revision FROM entities WHERE id=? AND kind='feedback' AND deleted=0",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(err)?;
    Ok(
        json!({"id":id,"revision":revision,"payload":serde_json::from_str::<Value>(&raw).map_err(err)?}),
    )
}

fn guard_archived(previous: &Value, next: &Value) -> Result<()> {
    let old = previous["sprints"].as_array().unwrap();
    let new = next["sprints"].as_array().unwrap();
    for s in old.iter().filter(|s| s["archived"] == true) {
        let n = new
            .iter()
            .find(|n| n["id"] == s["id"])
            .ok_or("Heropen een gearchiveerde sprint voordat je die verwijdert")?;
        if n["archived"] != true || n["archivedAt"] != s["archivedAt"] || n["items"] != s["items"] {
            return Err("Heropen een gearchiveerde sprint voordat je de inhoud verandert".into());
        }
    }
    for s in new.iter().filter(|s| s["archived"] == true) {
        if !old
            .iter()
            .any(|o| o["id"] == s["id"] && o["archived"] == true)
        {
            return Err("Gebruik de sprintactie Archiveren".into());
        }
    }
    Ok(())
}
fn open_count(c: &Connection, sprint: &Value) -> Result<usize> {
    let rows = records(c)?;
    Ok(sprint["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|id| {
            rows.iter()
                .any(|r| r["id"] == **id && r["payload"]["status"] != "done")
        })
        .count())
}
/// Explicit user/agent lifecycle action. Gate, CAS, timestamp and receipt commit together.
pub fn lifecycle(path: &str, id: &str, archive: bool, body: &Value) -> Result<Value> {
    uuid::Uuid::parse_str(id).map_err(err)?;
    let op = body["opId"].as_str().ok_or("Missing operation identity")?;
    uuid::Uuid::parse_str(op).map_err(err)?;
    let revision = body["revision"]
        .as_i64()
        .filter(|v| *v >= 0)
        .ok_or("Missing planning revision")?;
    let input = json!({"opId":op,"revision":revision,"sprintId":id,"action":if archive{"archive"}else{"restore"}});
    let mut c = crate::open(path)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)?;
    if let Some((old, result)) = tx
        .query_row(
            "SELECT input,result FROM feedback_plan_operations WHERE id=?",
            [op],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(err)?
    {
        if old != input.to_string() {
            return Err("Operation identity reused for another planning change".into());
        }
        return serde_json::from_str(&result).map_err(err);
    }
    let current = read_on(&tx)?;
    if current["revision"].as_i64() != Some(revision) {
        return Err("Planning gewijzigd in een ander venster. Laad de actuele planning en probeer opnieuw; je keuze is niet toegepast.".into());
    }
    let mut plan = current["plan"].clone();
    let sprint = plan["sprints"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s["id"] == id)
        .ok_or("Sprint not found")?;
    if archive && open_count(&tx, sprint)? > 0 {
        return Err("De sprint bevat nog open feedbackitems. Rond die eerst af.".into());
    }
    let changed = (sprint["archived"] == true) != archive;
    if changed {
        if archive {
            sprint["archived"] = json!(true);
            sprint["archivedAt"] = json!(chrono::Utc::now().to_rfc3339());
        } else {
            let s = sprint.as_object_mut().unwrap();
            s.remove("archived");
            s.remove("archivedAt");
        }
        tx.execute(
            "UPDATE feedback_planning SET revision=revision+1,plan=? WHERE id=1",
            [plan.to_string()],
        )
        .map_err(err)?;
        crate::live_store::office(&tx)?;
    }
    let result = json!({"revision":revision+if changed{1}else{0},"plan":plan,"sprintId":id,"archived":archive});
    tx.execute(
        "INSERT INTO feedback_plan_operations VALUES(?,?,?)",
        params![op, input.to_string(), result.to_string()],
    )
    .map_err(err)?;
    tx.commit().map_err(err)?;
    Ok(result)
}
/// Reopening feedback makes its archived sprint visible again in the same feedback transaction.
pub fn reactivate_reopened(c: &Connection) -> Result<()> {
    let raw: String = c
        .query_row("SELECT plan FROM feedback_planning WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(err)?;
    let mut plan: Value = serde_json::from_str(&raw).map_err(err)?;
    let mut changed = false;
    for sprint in plan["sprints"].as_array_mut().ok_or("Invalid planning")? {
        if sprint["archived"] == true && open_count(c, sprint)? > 0 {
            let s = sprint.as_object_mut().unwrap();
            s.remove("archived");
            s.remove("archivedAt");
            changed = true;
        }
    }
    if changed {
        c.execute(
            "UPDATE feedback_planning SET revision=revision+1,plan=? WHERE id=1",
            [plan.to_string()],
        )
        .map_err(err)?;
    }
    Ok(())
}
