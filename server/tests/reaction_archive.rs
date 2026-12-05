use pocket_server::{archive,open};

#[test]
fn reaction_reservations_are_preserved_when_restoring_an_older_snapshot(){
 let dir=std::env::temp_dir().join(format!("reaction-archive-{}",uuid::Uuid::new_v4()));std::fs::create_dir(&dir).unwrap();
 let path=dir.join("data.sqlite");let path=path.to_str().unwrap();
 let db=open(path).unwrap();archive::init(&db).unwrap();drop(db);
 let snapshot=archive::export(path).unwrap();let dataset=snapshot["identity"]["datasetId"].as_str().unwrap();
 let db=open(path).unwrap();db.execute("INSERT INTO chat_reaction_writes VALUES('attempt','fingerprint',NULL)",[]).unwrap();drop(db);
 archive::restore(path,&snapshot,dataset).unwrap();
 let db=open(path).unwrap();let record:(String,Option<String>)=db.query_row("SELECT fingerprint,receipt FROM chat_reaction_writes WHERE op='attempt'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();assert_eq!(record,("fingerprint".into(),None));drop(db);
 std::fs::remove_dir_all(dir).unwrap();
}
