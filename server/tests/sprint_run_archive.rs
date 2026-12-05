use pocket_server::{archive,open};
use rusqlite::params;
use serde_json::json;
#[test]
fn restoring_sprint_history_never_resumes_automatic_work() {
 let path=std::env::temp_dir().join(format!("sprint-archive-{}.sqlite",uuid::Uuid::new_v4()));let path=path.to_str().unwrap();
 let db=open(path).unwrap();let run=uuid::Uuid::new_v4().to_string();let sprint=uuid::Uuid::new_v4().to_string();
 db.execute("INSERT INTO sprint_runs VALUES(?,?,3,'building',?)",params![run,sprint,json!({"items":[]}).to_string()]).unwrap();drop(db);
 let snapshot=archive::export(path).unwrap();let dataset=snapshot["identity"]["datasetId"].as_str().unwrap();
 archive::restore(path,&snapshot,dataset).unwrap();
 let db=open(path).unwrap();let (state,revision,raw):(String,i64,String)=db.query_row("SELECT state,revision,payload FROM sprint_runs WHERE id=?",[&run],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
 assert_eq!(state,"failed");assert_eq!(revision,4);assert_eq!(serde_json::from_str::<serde_json::Value>(&raw).unwrap()["recoveryReason"],"dataset_restored");
 drop(db);let _=std::fs::remove_file(path);
}
