use super::*;
use axum::{
    body::{to_bytes, Body},
    http::Request as HttpRequest,
};
use std::collections::HashMap;
use tower::ServiceExt;

#[test]
fn run_input_accepts_bounded_text_and_inline_images_but_no_remote_images(){
    assert!(valid_run_input(&json!("hello")));
    assert!(valid_run_input(&json!([{"type":"input_text","text":"context"},{"type":"input_image","image_url":"data:image/png;base64,aGVsbG8="}])));
    assert!(!valid_run_input(&json!([{"type":"input_image","image_url":"https://example.invalid/screenshot.png"}])));
    assert!(!valid_run_input(&json!([{"type":"input_image","image_url":"data:image/png;base64,aGVsbG8=","unexpected":"x"}])));
}

struct Mock {
    data: Arc<Mutex<MockData>>,
}
struct MockData {
    base: String,
    token: String,
    calls: Vec<(String, Value)>,
    writes: usize,
    fail_reply: bool,
    revision: i64,
    repair: Option<i64>,
    config_revision: i64,
    caps: Value,
    status: Value,
    event_rows: Vec<Value>,
    receipts: HashMap<String, Value>,
    sessions: HashMap<String, Value>,
    malformed_operations: bool,
}
impl Mock {
    fn new() -> Self {
        Self {
            data: Arc::new(Mutex::new(MockData {
                base: "https://switchboard.invalid".into(),
                token: "offline-switchboard-key".into(),
                calls: vec![],
                writes: 0,
                fail_reply: false,
                revision: 1,
                repair: None,
                config_revision: 1,
                caps: serde_json::from_str(include_str!(
                    "../fixtures/hermes-capabilities.json"
                ))
                .unwrap(),
                status: json!({"status":"running","execution_generation":7,"pending_controls":[{"kind":"clarify","prompt_id":"q"},{"kind":"approval","prompt_id":"a"}]}),
                event_rows: vec![],
                receipts: HashMap::new(),
                sessions: HashMap::new(),
                malformed_operations: false,
            })),
        }
    }
}
impl Transport for Mock {
    fn request(&self, r: Request) -> HttpFuture {
        let data = self.data.clone();
        Box::pin(async move {
            // Exercise exactly the inspected SDK REST shapes. Native URLs, legacy
            // websocket calls and arbitrary operations fail the mock immediately.
            let mut d = data.lock().unwrap();
            assert_eq!(r.base, d.base);
            assert_eq!(r.token, d.token);
            let args = r.body.unwrap_or(json!({}));
            d.calls.push((r.path.clone(), args.clone()));
            if r.method == reqwest::Method::GET {
                if r.path == "/api/connections/connection/openapi" {
                    let mut operations:Vec<Value>=OPS.iter().map(|op|json!({"id":op,"method":"POST","path":format!("/operations/{op}")})).collect();
                    if d.malformed_operations {
                        operations[0]["path"] = json!("https://native.invalid/v1/runs");
                    }
                    return Ok(json!({"operations":operations}));
                }
                assert_eq!(r.path, "/api/connections/connection");
                return Ok(
                    json!({"id":"connection","serviceId":"hermes-gateway","status":"ok","config":{"profiles":[{"id":"pda","baseUrl":"https://native-never-called.invalid/p/pda"}]},"updatedAt":d.config_revision}),
                );
            }
            assert_eq!(r.method, reqwest::Method::POST);
            assert!(r.path.starts_with("/proxy/connection/operations/hermes."));
            let op = r.path.rsplit('/').next().unwrap();
            assert!(OPS.contains(&op));
            if op == "hermes.profiles.list" {
                assert_eq!(args, json!({}));
                return Ok(
                    json!({"profiles":[{"id":"pda","available":true,"capabilities":d.caps},{"id":"default","available":true,"capabilities":d.caps}],"exhaustive":false}),
                );
            }
            assert!(matches!(args["profile"].as_str(), Some("pda" | "default")));
            let profile = args["profile"].as_str().unwrap();
            match op {
                "hermes.capabilities.get" => Ok(d.caps.clone()),
                "hermes.sessions.list" => {
                    let rows: Vec<_> = d
                        .sessions
                        .iter()
                        .filter(|(key, _)| key.starts_with(&format!("{profile}:")))
                        .map(|(_, v)| v.clone())
                        .collect();
                    Ok(
                        json!({"object":"list","data":rows,"offset":args["offset"],"limit":args["limit"],"has_more":false}),
                    )
                }
                "hermes.session.get" => Ok(
                    json!({"object":"hermes.session","session":d.sessions[&format!("{profile}:{}",args["sessionId"].as_str().unwrap())]}),
                ),
                "hermes.session.history" => Ok(
                    json!({"object":"list","session_id":"native-tip","data":[{"id":42,"role":"tool","content":"PRIVATE_HISTORY","tool_call_id":"native-tool"}],"pagination":{"limit":args["limit"],"offset":args["offset"],"order":"latest","returned":1}}),
                ),
                "hermes.run.status" => {
                    let mut s = d.status.clone();
                    s["run_id"] = args["runId"].clone();
                    s["session_id"] = json!("native-tip");
                    Ok(s)
                }
                "hermes.run.events" => {
                    let after = args["afterSeq"].as_i64().unwrap();
                    let acknowledged = args["snapshotRevision"].as_i64().unwrap();
                    let rows: Vec<_> = d
                        .event_rows
                        .iter()
                        .filter(|e| e["seq"].as_i64().unwrap() > after)
                        .take(100)
                        .cloned()
                        .map(|mut e| {
                            e["run_id"] = args["runId"].clone();
                            e
                        })
                        .collect();
                    let high = d
                        .event_rows
                        .iter()
                        .filter_map(|e| e["seq"].as_i64())
                        .max()
                        .unwrap_or(-1);
                    let repair = d
                        .repair
                        .filter(|seq| acknowledged < d.revision && after >= *seq);
                    Ok(
                        json!({"runId":args["runId"],"events":rows,"nextSeq":high.max(after),"hasMore":false,"snapshotRevision":d.revision,"gap":repair.is_some(),"resyncRequired":repair.is_some(),"rewindAfterSeq":repair.map(|seq|seq-1),"coverage":{"scope":"retained_observed_sequences","complete":repair.is_none()}}),
                    )
                }
                "hermes.action.get" => d
                    .receipts
                    .get(args["operationId"].as_str().unwrap())
                    .cloned()
                    .ok_or_else(|| Error::new(StatusCode::NOT_FOUND, "action_not_found")),
                _ => {
                    let key = args["operationId"].as_str().unwrap().to_owned();
                    if let Some(previous) = d.receipts.get(&key) {
                        return Ok(previous.clone());
                    }
                    d.writes += 1;
                    let result = match op {
                        "hermes.session.create" => {
                            assert!(args.as_object().unwrap().keys().all(|k| [
                                "profile",
                                "operationId",
                                "title"
                            ]
                            .contains(&k.as_str())));
                            let s = json!({"id":format!("native_{key}"),"title":args["title"]});
                            d.sessions
                                .insert(format!("{profile}:native_{key}"), s.clone());
                            json!({"session":s})
                        }
                        "hermes.run.create" => {
                            assert!(args.as_object().unwrap().keys().all(|k| [
                                "profile",
                                "operationId",
                                "sessionId",
                                "input"
                            ]
                            .contains(&k.as_str())));
                            json!({"run_id":format!("run_{key}"),"status":"started"})
                        }
                        "hermes.run.stop" => json!({"run_id":args["runId"],"accepted":true}),
                        "hermes.run.clarify" => {
                            assert_eq!(args["executionGeneration"], 7);
                            assert_eq!(args["requestId"], "q");
                            json!({"run_id":args["runId"],"accepted":true})
                        }
                        "hermes.run.approval" => {
                            assert!(matches!(args["choice"].as_str(), Some("once" | "deny")));
                            json!({"run_id":args["runId"],"accepted":true})
                        }
                        _ => panic!("unknown mutation"),
                    };
                    let receipt = json!({"operationId":key,"kind":op.strip_prefix("hermes.").unwrap(),"status":"accepted","result":result});
                    d.receipts.insert(key, receipt.clone());
                    if d.fail_reply {
                        d.fail_reply = false;
                        Err(Error::new(StatusCode::BAD_GATEWAY, "lost_reply"))
                    } else {
                        Ok(receipt)
                    }
                }
            }
        })
    }
}
struct Fixture {
    c: Arc<Config>,
    mock: Arc<Mock>,
    dir: std::path::PathBuf,
    old: Option<std::ffi::OsString>,
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("hermes-server-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let sources = json!([
            {"id":"agent","kind":"agent","label":"Hermes","transport":"hermes-rest-v1","connection":"connection","profile":"pda","backendId":"reviewed-test-backend","enabled":true,"allowSend":true},
            {"id":"other","kind":"agent","label":"Other profile","transport":"hermes-rest-v1","connection":"connection","profile":"default","backendId":"reviewed-test-backend","enabled":true,"allowSend":true},
            {"id":"human","kind":"human","label":"Human","contract":true,"connection":"human-connection","enabled":true,"allowSend":false}
        ]);
        std::fs::write(dir.join("sources.json"), sources.to_string()).unwrap();
        let old = std::env::var_os("POCKET_CHAT_SOURCES");
        std::env::set_var("POCKET_CHAT_SOURCES", dir.join("sources.json"));
        let mock = Arc::new(Mock::new());
        let c = Self::config(&dir, mock.clone());
        Self { c, mock, dir, old }
    }
    fn config(dir: &std::path::Path, mock: Arc<Mock>) -> Arc<Config> {
        let c = Arc::new(Config {
            admin_proxy_key: "proxy".into(),
            admin_users: vec!["fixture".into()],
            public_url: "https://pocket.invalid".into(),
            calendar_lock: tokio::sync::Mutex::new(()),
            live: crate::live::Runtime::new(),
            db: dir.join("server.sqlite").to_string_lossy().into_owned(),
            key: "device".into(),
            sprint_worker_key: String::new(),
            switchboard: "https://switchboard.invalid".into(),
            switchboard_token: "offline-switchboard-key".into(),
        });
        db(&c).unwrap();
        crate::chat::db(&c).unwrap();
        c.live.agents.mock(mock);
        c
    }
    async fn http(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        auth: bool,
    ) -> (StatusCode, Value) {
        let mut req = HttpRequest::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if auth {
            req = req.header("authorization", "Bearer device")
        }
        let response = router(self.c.clone())
            .with_state(self.c.clone())
            .oneshot(
                req.body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    fn writes(&self) -> usize {
        self.mock.data.lock().unwrap().writes
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(v) = &self.old {
            std::env::set_var("POCKET_CHAT_SOURCES", v)
        } else {
            std::env::remove_var("POCKET_CHAT_SOURCES")
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn op() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn change_gateway(f: &Fixture, base: &str, token: &str) {
    let db = db(&f.c).unwrap();
    for (key, value) in [("switchboardUrl", base), ("switchboardToken", token)] {
        db.execute("INSERT OR REPLACE INTO settings VALUES(?,?)", params![key, value]).unwrap();
    }
    let mut mock = f.mock.data.lock().unwrap();
    mock.base = base.into();
    mock.token = token.into();
    crate::upstream::changed(&f.c);
}

#[tokio::test]
async fn gateway_alias_preserves_sessions_receipts_and_control_identity_after_restart() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let request = json!({"opId":op(),"title":"Retained chat"});
    let receipt = mutate(&f.c, "agent", None, None, "session.create", request.clone()).await.unwrap();
    let sid = receipt["sessionId"].as_str().unwrap();
    let (before, _) = verified(&f.c, source("agent").unwrap()).await.unwrap();
    let saved = bound(&f.c, &before.scope).unwrap();
    let writes = f.writes();

    for base in ["https://gateway-alias.invalid", "https://gateway-other-alias.invalid"] {
        change_gateway(&f, base, "offline-switchboard-key");
        assert_eq!(before.current(&f.c).unwrap_err().code, "agent_binding_changed");
        let restarted = Fixture::config(&f.dir, f.mock.clone());
        let (after, _) = verified(&restarted, source("agent").unwrap()).await.unwrap();
        assert_eq!(after.base, base);
        assert_eq!(after.scope, before.scope);
        assert_eq!(after.control_scope, before.control_scope);
        assert_eq!(bound(&restarted, &after.scope).unwrap(), saved);
        assert_eq!(backend_for(&restarted, &before.scope).await.unwrap().scope, before.scope);
        assert_eq!(mutate(&restarted, "agent", None, None, "session.create", request.clone()).await.unwrap(), receipt);
        assert_eq!(f.writes(), writes);
    }
    let run_request = json!({"opId":op(),"input":"hi"});
    let run = mutate(&f.c, "agent", Some(sid), None, "run.create", run_request.clone()).await.unwrap();
    assert_eq!(run["status"], "accepted");
    assert_eq!(f.writes(), writes + 1);
    change_gateway(&f, "https://switchboard.invalid", "offline-switchboard-key");
    assert_eq!(mutate(&f.c, "agent", Some(sid), None, "run.create", run_request).await.unwrap(), run);
    assert_eq!(f.writes(), writes + 1);
}

#[tokio::test]
async fn gateway_alias_does_not_accept_changed_credentials_or_remote_configuration() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let (before, _) = verified(&f.c, source("agent").unwrap()).await.unwrap();
    change_gateway(&f, "https://gateway-alias.invalid", "different-principal");
    assert_eq!(verified(&f.c, source("agent").unwrap()).await.err().unwrap().code, "agent_backend_revision_changed");
    change_gateway(&f, "https://gateway-alias.invalid", "offline-switchboard-key");
    f.mock.data.lock().unwrap().config_revision = 2;
    assert_eq!(verified(&f.c, source("agent").unwrap()).await.err().unwrap().code, "agent_backend_revision_changed");
    f.mock.data.lock().unwrap().config_revision = 1;
    let path = f.dir.join("sources.json");
    let original = std::fs::read(&path).unwrap();
    let mut sources: Value = serde_json::from_slice(&original).unwrap();
    for (field, value) in [("backendId", "different-backend"), ("profile", "default")] {
        let saved = sources[0][field].clone();
        sources[0][field] = json!(value);
        std::fs::write(&path, sources.to_string()).unwrap();
        assert_eq!(verified(&f.c, source("agent").unwrap()).await.err().unwrap().code, "agent_backend_revision_changed");
        sources[0][field] = saved;
    }
    std::fs::write(&path, original).unwrap();
    assert_eq!(bound(&f.c, &before.scope).unwrap()["switchboard"], "https://switchboard.invalid");
    assert_eq!(f.writes(), 0);
    assert_eq!(verified(&f.c, source("agent").unwrap()).await.unwrap().0.scope, before.scope);
}

#[tokio::test]
async fn source_added_after_gateway_alias_shares_existing_profile_control_claims() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let (before, _) = verified(&f.c, source("agent").unwrap()).await.unwrap();
    change_gateway(&f, "https://gateway-alias.invalid", "offline-switchboard-key");
    let path = f.dir.join("sources.json");
    let mut sources: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut alias = sources[0].clone();
    alias["id"] = json!("added-alias");
    sources.as_array_mut().unwrap().push(alias);
    std::fs::write(&path, sources.to_string()).unwrap();
    let (added, _) = verified(&f.c, source("added-alias").unwrap()).await.unwrap();
    assert_ne!(added.scope, before.scope);
    assert_eq!(added.control_scope, before.control_scope);
    assert_eq!(verified(&f.c, source("agent").unwrap()).await.unwrap().0.control_scope, before.control_scope);
    assert_eq!(f.writes(), 0);
}

#[tokio::test]
async fn older_dataset_restore_preserves_receipts_claims_and_session_identity() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let snapshot = pocket_server::archive::export(&f.c.db).unwrap();
    let request = json!({"opId":op(),"title":"Retained session"});
    let accepted = mutate(&f.c, "agent", None, None, "session.create", request.clone())
        .await
        .unwrap();
    let sid = accepted["sessionId"].as_str().unwrap();
    let scope = session(&f.c, sid).unwrap()["scope"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = db(&f.c).unwrap();
    for status in ["uncertain", "dispatching", "rejected"] {
        db.execute("INSERT INTO agent_actions(op,scope,source,kind,args,receipt,status,claim) VALUES(?,?,'agent','clarify','{}',?,?,?)",params![format!("restore-{status}"),scope,json!({"status":status}).to_string(),status,format!("claim-{status}")]).unwrap();
    }
    let writes = f.writes();
    pocket_server::archive::restore(
        &f.c.db,
        &snapshot,
        snapshot["identity"]["datasetId"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        mutate(&f.c, "agent", None, None, "session.create", request)
            .await
            .unwrap(),
        accepted
    );
    assert_eq!(f.writes(), writes);
    for (original, expected) in [
        ("uncertain", "uncertain"),
        ("dispatching", "uncertain"),
        ("rejected", "rejected"),
    ] {
        let (state, claim): (String, String) = db
            .query_row(
                "SELECT status,claim FROM agent_actions WHERE op=?",
                [format!("restore-{original}")],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, expected);
        assert_eq!(claim, format!("claim-{original}"));
    }
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM chat_conversations WHERE id=?",
            [sid],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let b = backend_for(&f.c, &scope).await.unwrap();
    let remote = session(&f.c, sid).unwrap()["remoteSessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        insert_session(&f.c, &b, &remote, "Retained session").unwrap()["id"],
        sid
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM chat_conversations WHERE id=?",
            [sid],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    // No Office entities exist: the agent ledger alone must fence foreign datasets.
    let mut foreign = snapshot.clone();
    foreign["identity"]["datasetId"] = json!(uuid::Uuid::new_v4().to_string());
    assert!(pocket_server::archive::restore(
        &f.c.db,
        &foreign,
        foreign["identity"]["datasetId"].as_str().unwrap()
    )
    .unwrap_err()
    .contains("independent agent dispatch ledgers"));
    assert_eq!(f.writes(), writes);
}

#[tokio::test]
async fn cached_run_pages_bound_thousands_of_retained_runs_without_losing_identity() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let (b, _) = verified(&f.c, source("agent").unwrap()).await.unwrap();
    let s = insert_session(&f.c, &b, "native-paged-session", "Paged").unwrap();
    let sid = s["id"].as_str().unwrap();
    let other = insert_session(&f.c, &b, "native-empty-session", "Empty").unwrap();
    let mut connection = db(&f.c).unwrap();
    let tx = connection.transaction().unwrap();
    for n in 0..4097 {
        let v = json!({"status":if n==0 {"unknown"} else {"completed"},"streamState":"retired","payloadRetired":true,"controls":[]});
        tx.execute(
            "INSERT INTO agent_runs(id,scope,session,remote,value) VALUES(?,?,?,?,?)",
            params![
                format!("paged-{n}"),
                b.scope,
                sid,
                format!("native-paged-{n}"),
                v.to_string()
            ],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let calls = f.mock.data.lock().unwrap().calls.len();
    let path = format!("/v1/agents/sessions/{sid}");
    // A malformed old payload outside the hot page must never be decoded by
    // ordinary session refresh. Restore it before checking complete discovery.
    let oldest: String = connection.query_row("SELECT value FROM agent_runs WHERE id='paged-0'", [], |r| r.get(0)).unwrap();
    connection.execute("UPDATE agent_runs SET value='invalid-json' WHERE id='paged-0'", []).unwrap();
    let response = f.http("GET", &path, None, true).await;
    connection.execute("UPDATE agent_runs SET value=? WHERE id='paged-0'", [&oldest]).unwrap();
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.1["runCount"], 4097);
    assert_eq!(response.1["nextRunOffset"], 50);
    assert_eq!(response.1["runs"].as_array().unwrap().len(), 50);
    assert_eq!(response.1["runs"][0]["id"], "paged-4096");
    assert_eq!(response.1["runs"][49]["id"], "paged-4047");
    assert!(response.1.to_string().len() < 50000);
    let base = format!("{path}/runs");
    let default = f.http("GET", &base, None, true).await;
    assert_eq!(default.1["runs"], response.1["runs"]);
    assert_eq!(default.1["total"], 4097);
    assert_eq!(default.1["sessionId"], sid);
    let mut seen = std::collections::HashSet::new();
    let mut offset = 0;
    loop {
        let (status, page) = f
            .http(
                "GET",
                &format!("{base}?offset={offset}&limit=100"),
                None,
                true,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["total"], 4097);
        let rows = page["runs"].as_array().unwrap();
        assert!(rows.len() <= 100);
        assert!(page.to_string().len() < 100000);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row["id"], format!("paged-{}", 4096 - offset - i));
            assert_eq!(
                row["remoteRunId"],
                format!("native-paged-{}", 4096 - offset - i)
            );
            assert!(seen.insert(row["id"].as_str().unwrap().to_owned()));
        }
        if page["nextOffset"].is_null() {
            break;
        }
        offset = page["nextOffset"].as_u64().unwrap() as usize;
    }
    assert_eq!(seen.len(), 4097);
    assert_eq!(
        f.http("GET", "/v1/agents/runs/paged-0", None, true).await.1["status"],
        "unknown"
    );
    // Status updates must not reorder immutable admission identities.
    connection.execute("UPDATE agent_runs SET value=json_set(value,'$.status','running'),revision=500 WHERE id='paged-0'",[]).unwrap();
    assert_eq!(
        f.http("GET", &base, None, true).await.1["runs"][0]["id"],
        "paged-4096"
    );
    for query in [
        "limit=0",
        "limit=101",
        "offset=-1",
        "offset=18446744073709551615",
    ] {
        // Query-deserialization errors may be framework text, so inspect status only.
        let req = HttpRequest::builder()
            .uri(format!("{base}?{query}"))
            .header("authorization", "Bearer device")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router(f.c.clone())
                .with_state(f.c.clone())
                .oneshot(req)
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        f.http("GET", &base, None, false).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.http("GET", "/v1/agents/sessions/missing/runs", None, true)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let beyond = f
        .http("GET", &format!("{base}?offset=5000"), None, true)
        .await
        .1;
    assert_eq!(beyond["runs"], json!([]));
    assert_eq!(beyond["total"], 4097);
    assert!(beyond["nextOffset"].is_null());
    let empty = f
        .http(
            "GET",
            &format!("/v1/agents/sessions/{}/runs", other["id"].as_str().unwrap()),
            None,
            true,
        )
        .await
        .1;
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["runs"], json!([]));
    assert!(empty["nextOffset"].is_null());
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM agent_runs", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        4097
    );
    let plan:String=connection.query_row("EXPLAIN QUERY PLAN SELECT id FROM agent_runs WHERE session=? ORDER BY rowid DESC LIMIT 50",[sid],|r|r.get(3)).unwrap();
    assert!(plan.contains("agent_session_runs"), "{plan}");
    assert_eq!(
        f.mock.data.lock().unwrap().calls.len(),
        calls,
        "cached reads must not call Switchboard"
    );
    assert_eq!(f.writes(), 0);
}

#[tokio::test]
async fn collector_pause_and_auth_failure_are_not_completion_or_observation() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let (b, _) = verified(&f.c, source("agent").unwrap()).await.unwrap();
    let s = insert_session(&f.c, &b, "native-session", "Fixture").unwrap();
    db(&f.c).unwrap().execute("INSERT INTO agent_runs(id,scope,session,remote,value) VALUES('fixture-run',?,?,'native-run','{}')",params![b.scope,s["id"].as_str().unwrap()]).unwrap();
    let status = f.mock.data.lock().unwrap().status.clone();
    for (error, state) in [
        ("event_transport_error", "paused"),
        ("gateway_auth_required", "auth_required"),
    ] {
        commit_page(&f.c,&b,"fixture-run",&status,&json!({"runId":"native-run","events":[],"nextSeq":-1,"snapshotRevision":0,"hasMore":false,"state":"paused","error":error})).unwrap();
        let r = run(&f.c, "fixture-run").unwrap();
        assert_eq!(r["status"], "running");
        assert_eq!(r["streamState"], state);
        assert!(r["controls"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["available"] == false));
        if state == "auth_required" {
            assert_eq!(r["nextAllowed"], i64::MAX);
        } else {
            assert!(r["nextAllowed"].as_i64().unwrap() >= now() + 29000);
        }
    }
    assert_eq!(f.writes(), 0);
}

#[tokio::test]
async fn mocked_rest_router_storage_replay_controls_history_and_security() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    assert_eq!(
        f.http("GET", "/v1/agents/sources/agent/profiles", None, false)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(f.writes(), 0);
    let profiles = f
        .http("GET", "/v1/agents/sources/agent/profiles", None, true)
        .await;
    assert_eq!(profiles.0, StatusCode::OK);
    assert_eq!(profiles.1["profiles"][0]["id"], "pda");
    assert_eq!(profiles.1["exhaustive"], false);
    let snapshot = pocket_server::archive::export(&f.c.db).unwrap();
    let create = json!({"opId":op(),"title":"A real session"});
    let (a, b) = tokio::join!(
        f.http(
            "POST",
            "/v1/agents/sources/agent/sessions",
            Some(create.clone()),
            true
        ),
        f.http(
            "POST",
            "/v1/agents/sources/agent/sessions",
            Some(create.clone()),
            true
        )
    );
    assert_eq!(a.0, StatusCode::OK);
    assert_eq!(b.0, StatusCode::OK);
    assert_eq!(f.writes(), 1);
    let created = action(&f.c, create["opId"].as_str().unwrap(), false)
        .await
        .unwrap();
    let session_id = created["sessionId"].as_str().unwrap().to_owned();
    let mut changed = create.clone();
    changed["title"] = json!("different");
    assert_eq!(
        f.http(
            "POST",
            "/v1/agents/sources/agent/sessions",
            Some(changed),
            true
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let history = f
        .http(
            "GET",
            &format!("/v1/agents/sessions/{session_id}/history?limit=2&offset=4"),
            None,
            true,
        )
        .await;
    assert_eq!(history.0, StatusCode::OK);
    assert_eq!(history.1["canonicalSessionId"], "native-tip");
    assert_eq!(history.1["page"]["data"][0]["tool_call_id"], "native-tool");
    let input = json!({"opId":op(),"input":"PRIVATE_INPUT"});
    let admitted = f
        .http(
            "POST",
            &format!("/v1/agents/sessions/{session_id}/runs"),
            Some(input.clone()),
            true,
        )
        .await;
    assert_eq!(admitted.0, StatusCode::OK);
    let run_id = admitted.1["runId"].as_str().unwrap().to_owned();
    let remote = admitted.1["remoteRunId"].as_str().unwrap().to_owned();
    assert_eq!(f.writes(), 2);
    let out_args: Value = serde_json::from_str(
        &db(&f.c)
            .unwrap()
            .query_row(
                "SELECT args FROM agent_actions WHERE op=?",
                [input["opId"].as_str().unwrap()],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
    )
    .unwrap();
    assert!(!out_args.to_string().contains("PRIVATE_INPUT"));
    {
        let mut m = f.mock.data.lock().unwrap();
        m.event_rows = vec![
            json!({"seq":0,"event":"message.delta","delta":"PRIVATE_DELTA"}),
            json!({"seq":2,"event":"tool.completed","tool_call_id":"native-tool","preview":"done"}),
        ];
    }
    poll(&f.c, &run_id).await.unwrap();
    let first = events(&f.c, &run_id, 0, 100).unwrap();
    assert_eq!(first["events"].as_array().unwrap().len(), 2);
    let first_cursor = first["cursor"].as_i64().unwrap();
    {
        let mut m = f.mock.data.lock().unwrap();
        m.revision = 2;
        m.repair = Some(1);
        m.event_rows.push(
            json!({"seq":1,"event":"tool.started","tool_call_id":"native-tool","tool":"fixture"}),
        );
    }
    poll(&f.c, &run_id).await.unwrap();
    poll(&f.c, &run_id).await.unwrap();
    let late = events(&f.c, &run_id, first_cursor, 100).unwrap();
    assert_eq!(late["events"][0]["seq"], 1);
    assert_eq!(
        run_view(&f.c, &run_id).unwrap()["tools"]["native-tool"]["event"],
        "tool.completed"
    );
    let metadata = pocket_server::live_store::Store::open(&f.c.db)
        .unwrap()
        .events(0)
        .unwrap()
        .to_string();
    assert!(!metadata.contains("PRIVATE"));
    assert!(!metadata.contains(&remote));
    // Dedicated stream has bodies, while shared live metadata does not.
    let response = router(f.c.clone())
        .with_state(f.c.clone())
        .oneshot(
            HttpRequest::builder()
                .uri(format!("/v1/agents/runs/{run_id}/stream?gapAck={}", run_view(&f.c, &run_id).unwrap()["gapAck"].as_str().unwrap()))
                .header("authorization", "Bearer device")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    use tokio_stream::StreamExt;
    let mut stream = response.into_body().into_data_stream();
    let frame = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(std::str::from_utf8(&frame).unwrap().contains("agent.event"));
    drop(stream);
    let endpoint = format!("/v1/agents/runs/{run_id}/actions");
    let stale = json!({"opId":op(),"kind":"clarify","requestId":"q","executionGeneration":6,"answer":"answer"});
    assert_eq!(
        f.http("POST", &endpoint, Some(stale), true).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.writes(), 2);
    f.mock.data.lock().unwrap().caps["features"]["run_unknown_resolution"] = json!(false);
    let answer = json!({"opId":op(),"kind":"clarify","requestId":"q","executionGeneration":7,"answer":"answer"});
    assert_eq!(
        f.http("POST", &endpoint, Some(answer.clone()), true)
            .await
            .0,
        StatusCode::CONFLICT
    );
    f.mock.data.lock().unwrap().caps["features"]["run_unknown_resolution"] = json!(true);
    f.mock.data.lock().unwrap().fail_reply = true;
    assert_eq!(
        f.http("POST", &endpoint, Some(answer.clone()), true)
            .await
            .1["status"],
        "uncertain"
    );
    let count = f.writes();
    assert_eq!(
        f.http("POST", &endpoint, Some(answer.clone()), true)
            .await
            .1["status"],
        "uncertain"
    );
    assert_eq!(f.writes(), count);
    let mut duplicate = answer.clone();
    duplicate["opId"] = json!(op());
    assert_eq!(
        f.http("POST", &endpoint, Some(duplicate), true).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.writes(), count);
    assert_eq!(
        action(&f.c, answer["opId"].as_str().unwrap(), true)
            .await
            .unwrap()["status"],
        "accepted"
    );
    assert_eq!(f.writes(), count);
    let broad = json!({"opId":op(),"kind":"approval","requestId":"a","executionGeneration":7,"choice":"always"});
    assert_eq!(
        f.http("POST", &endpoint, Some(broad), true).await.0,
        StatusCode::BAD_REQUEST
    );
    let approval = json!({"opId":op(),"kind":"approval","requestId":"a","executionGeneration":7,"choice":"once"});
    assert_eq!(
        f.http("POST", &endpoint, Some(approval), true).await.1["status"],
        "accepted"
    );
    let stopped = f
        .http(
            "POST",
            &endpoint,
            Some(json!({"opId":op(),"kind":"stop"})),
            true,
        )
        .await;
    assert_eq!(stopped.1["status"], "accepted");
    assert_eq!(run_view(&f.c, &run_id).unwrap()["status"], "running");
    // A source/profile cannot use another source's persisted session/run.
    assert_eq!(
        mutate(
            &f.c,
            "other",
            Some(&session_id),
            None,
            "run.create",
            json!({"opId":op(),"input":"no"})
        )
        .await
        .unwrap_err()
        .code,
        "foreign_agent_session"
    );
    let count = f.writes();
    f.mock.data.lock().unwrap().config_revision = 2;
    assert_eq!(
        f.http(
            "POST",
            &format!("/v1/agents/sessions/{session_id}/runs"),
            Some(json!({"opId":op(),"input":"no"})),
            true
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.writes(), count);
    f.mock.data.lock().unwrap().config_revision = 1;
    f.mock.data.lock().unwrap().malformed_operations = true;
    assert!(super::profiles(&f.c, "agent").await.is_err());
    assert_eq!(f.writes(), count);
    f.mock.data.lock().unwrap().malformed_operations = false;
    let restarted = Fixture::config(&f.dir, f.mock.clone());
    assert_eq!(
        action(&restarted, create["opId"].as_str().unwrap(), false)
            .await
            .unwrap()["sessionId"],
        session_id
    );
    assert_eq!(
        mutate(
            &restarted,
            "agent",
            None,
            None,
            "session.create",
            create.clone()
        )
        .await
        .unwrap()["status"],
        "accepted"
    );
    assert_eq!(f.writes(), count);
    // An old dataset restore must not erase later immutable action tombstones.
    pocket_server::archive::restore(
        &f.c.db,
        &snapshot,
        snapshot["identity"]["datasetId"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        mutate(&f.c, "agent", None, None, "session.create", create)
            .await
            .unwrap()["status"],
        "accepted"
    );
    assert_eq!(f.writes(), count);
    assert_eq!(
        mutate(
            &f.c,
            "agent",
            None,
            None,
            "session.create",
            json!({"opId":op()})
        )
        .await
        .unwrap_err()
        .code,
        "external_writes_paused"
    );
}

#[test]
fn exact_controls_require_current_capability_and_native_generation() {
    let cap = json!({"features":{"run_unknown_resolution":true,"run_approval_response":true}});
    let status = json!({"status":"running","execution_generation":7,"pending_controls":[{"kind":"clarify","prompt_id":"q"},{"kind":"approval","prompt_id":"a"}]});
    assert_eq!(controls(&cap, &status).len(), 2);
    assert!(controls(&json!({"features":{}}), &status).is_empty());
    assert!(controls(&cap,&json!({"status":"completed","execution_generation":7,"pending_controls":status["pending_controls"]})).is_empty());
    let legacy = json!({"status":"waiting_for_approval","approval":{"request_id":"a"}});
    let pending = controls(&cap, &legacy);
    assert_eq!(pending.len(), 1);
    assert!(pending[0].get("executionGeneration").is_none());
}

#[tokio::test]
async fn hot_retirement_preserves_lifetime_identity_uncertainty_and_pagination() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let create = json!({"opId":op(),"title":"kept"});
    let created = mutate(&f.c, "agent", None, None, "session.create", create.clone())
        .await
        .unwrap();
    let sid = created["sessionId"].as_str().unwrap();
    let scope = session(&f.c, sid).unwrap()["scope"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut database = db(&f.c).unwrap();
    let tx = database.transaction().unwrap();
    for n in 0..10_000 {
        tx.execute(
            "INSERT INTO agent_actions VALUES(?,?,?,?,?,?,?,NULL)",
            params![
                format!("retained-{n}"),
                scope,
                "agent",
                "run.create",
                "{}",
                "{\"status\":\"uncertain\"}",
                "uncertain"
            ],
        )
        .unwrap();
    }
    for n in 0..2100 {
        tx.execute(
            "INSERT INTO agent_sessions(id,scope,remote,canonical,title) VALUES(?,?,?,?,?)",
            params![
                format!("session-{n}"),
                scope,
                format!("remote-{n}"),
                format!("remote-{n}"),
                "retained session"
            ],
        )
        .unwrap();
    }
    for n in 0..500 {
        let key = format!("confirmed-{n}");
        let v = json!({"status":"completed","streamState":"settled","historyReconciled":true,"partialAssistant":"cached payload"});
        tx.execute(
            "INSERT INTO agent_runs(id,scope,session,remote,value) VALUES(?,?,?,?,?)",
            params![key, scope, sid, format!("native-{n}"), v.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO agent_events(run,seq,value,bytes) VALUES(?,?,?,?)",
            params![key, 0, "{\"event\":\"run.completed\"}", 25],
        )
        .unwrap();
    }
    tx.execute("INSERT INTO agent_runs(id,scope,session,remote,value) VALUES('unknown',?,?,?,?)",params![scope,sid,"native-unknown",json!({"status":"unknown","streamState":"settled","historyReconciled":true,"partialAssistant":"must retain"}).to_string()]).unwrap();
    tx.execute(
        "INSERT INTO agent_events(run,seq,value,bytes) VALUES('unknown',0,'{}',2)",
        [],
    )
    .unwrap();
    tx.commit().unwrap();
    drop(database);
    assert_eq!(maintain(&f.c, 64).unwrap(), 436);
    assert_eq!(
        run(&f.c, "unknown").unwrap()["partialAssistant"],
        "must retain"
    );
    assert_eq!(
        db(&f.c)
            .unwrap()
            .query_row("SELECT count(*) FROM agent_actions", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        10001
    );
    assert_eq!(
        run_view(&f.c, "confirmed-0").unwrap()["payloadRetired"],
        true
    );
    assert_eq!(
        events(&f.c, "confirmed-0", 0, 100).unwrap_err().code,
        "cursor_gap"
    );
    let count = f.writes();
    let next = mutate(
        &f.c,
        "agent",
        Some(sid),
        None,
        "run.create",
        json!({"opId":op(),"input":"ordinary next turn"}),
    )
    .await
    .unwrap();
    assert_eq!(next["status"], "accepted");
    assert_eq!(f.writes(), count + 1);
    assert_eq!(
        mutate(&f.c, "agent", None, None, "session.create", create)
            .await
            .unwrap()["sessionId"],
        sid
    );
    assert_eq!(f.writes(), count + 1);
    f.mock.data.lock().unwrap().malformed_operations = true;
    let cached = sessions(&f.c, "agent", 2048, 50).await.unwrap();
    assert_eq!(cached["sessions"].as_array().unwrap().len(), 50);
    assert_eq!(cached["offline"], true);
    assert_eq!(cached["nextOffset"], 2098);
}

#[tokio::test]
async fn uncertain_session_and_run_admissions_never_resend_and_reconcile_only_by_receipt() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let create = json!({"opId":op(),"title":"lost response"});
    f.mock.data.lock().unwrap().fail_reply = true;
    assert_eq!(
        mutate(&f.c, "agent", None, None, "session.create", create.clone())
            .await
            .unwrap()["status"],
        "uncertain"
    );
    let writes = f.writes();
    let restarted = Fixture::config(&f.dir, f.mock.clone());
    assert_eq!(
        mutate(
            &restarted,
            "agent",
            None,
            None,
            "session.create",
            create.clone()
        )
        .await
        .unwrap()["status"],
        "uncertain"
    );
    assert_eq!(f.writes(), writes);
    let settled = action(&restarted, create["opId"].as_str().unwrap(), true)
        .await
        .unwrap();
    assert_eq!(settled["status"], "accepted");
    assert_eq!(f.writes(), writes);
    let sid = settled["sessionId"].as_str().unwrap();
    let input = json!({"opId":op(),"input":"lost run admission"});
    f.mock.data.lock().unwrap().fail_reply = true;
    assert_eq!(
        mutate(
            &restarted,
            "agent",
            Some(sid),
            None,
            "run.create",
            input.clone()
        )
        .await
        .unwrap()["status"],
        "uncertain"
    );
    let writes = f.writes();
    assert_eq!(
        mutate(
            &restarted,
            "agent",
            Some(sid),
            None,
            "run.create",
            input.clone()
        )
        .await
        .unwrap()["status"],
        "uncertain"
    );
    assert_eq!(f.writes(), writes);
    f.mock
        .data
        .lock()
        .unwrap()
        .receipts
        .remove(input["opId"].as_str().unwrap());
    assert_eq!(
        action(&restarted, input["opId"].as_str().unwrap(), true)
            .await
            .unwrap()["status"],
        "uncertain"
    );
    assert_eq!(f.writes(), writes);
}

#[tokio::test]
async fn actual_sqlite_exhaustion_fails_closed_and_keeps_ambiguous_dispatch_identity() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    profiles(&f.c, "agent").await.unwrap();
    let database = db(&f.c).unwrap();
    let pages: i64 = database
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .unwrap();
    database
        .pragma_update(None, "max_page_count", pages + 8)
        .unwrap();
    // SQLite's pager ceiling is connection-local. Apply the test ceiling to
    // each agent-store connection; this reaches real SQLITE_FULL without
    // filling the user's disk or adding any production turn quota.
    f.c.live
        .agents
        .test_max_pages
        .store(pages + 8, std::sync::atomic::Ordering::SeqCst);
    drop(database);
    let mut exhausted = false;
    for _ in 0..1000 {
        let request = json!({"opId":op(),"title":"x".repeat(256)});
        let before = f.writes();
        match mutate(&f.c, "agent", None, None, "session.create", request.clone()).await {
            Ok(_) => {}
            Err(e) => {
                assert_eq!(e.status, StatusCode::INSUFFICIENT_STORAGE);
                assert_eq!(e.code, "agent_storage_full");
                let after = f.writes();
                assert!(after <= before + 1);
                let retry = mutate(&f.c, "agent", None, None, "session.create", request).await;
                assert_eq!(f.writes(), after);
                if let Ok(receipt) = retry {
                    assert_eq!(receipt["status"], "uncertain");
                }
                exhausted = true;
                break;
            }
        }
    }
    assert!(
        exhausted,
        "the fixture must reach actual SQLITE_FULL, not an arbitrary turn quota"
    );
}

#[test]
fn released_peer_service_names_are_verified_without_accepting_arbitrary_suffixes() {
    assert!(hermes_connection(
        &json!({"serviceId":"hermes-gateway","status":"ok"})
    ));
    assert!(hermes_connection(
        &json!({"serviceId":"peer/peer_A/hermes-gateway","status":"ok","peer":{"id":"peer_A"}})
    ));
    assert!(hermes_connection(
        &json!({"serviceId":"peer/peer_A/peer/peer_B/hermes-gateway","status":"ok","peer":{"id":"peer_A"}})
    ));
    for service in [
        "other/hermes-gateway",
        "peer/peer_A/other/hermes-gateway",
        "peer/peer_A/hermes-gateway-other",
        "peer/peer_B/hermes-gateway",
    ] {
        assert!(!hermes_connection(
            &json!({"serviceId":service,"status":"ok","peer":{"id":"peer_A"}})
        ));
    }
    assert!(!hermes_connection(
        &json!({"serviceId":"peer/peer_A/hermes-gateway","status":"unavailable","peer":{"id":"peer_A"}})
    ));
    assert!(!hermes_connection(
        &json!({"serviceId":"peer/peer_A/hermes-gateway","status":"ok"})
    ));
}


// Captures one finite REST reply before release, so ordering is deterministic.
struct HeldReply {
    inner: Arc<Mock>,
    operation: &'static str,
    first: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Semaphore,
    replacement: Option<Value>,
    failure: Option<Error>,
    status_calls: std::sync::atomic::AtomicUsize,
}
impl HeldReply {
    fn new(inner: Arc<Mock>, operation: &'static str, replacement: Option<Value>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            operation,
            first: std::sync::atomic::AtomicBool::new(true),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
            replacement,
            failure: None,
            status_calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }
}
struct HoldingTransport(Arc<HeldReply>);
impl Transport for HoldingTransport {
    fn request(&self, request: Request) -> HttpFuture {
        let held = self.0.clone();
        Box::pin(async move {
            if request.path.ends_with("/hermes.run.status") {
                held.status_calls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let hold = request.path.ends_with(held.operation)
                && held.first.swap(false, std::sync::atomic::Ordering::SeqCst);
            let result = held.inner.request(request).await;
            if hold {
                held.entered.notify_one();
                held.release.acquire().await.unwrap().forget();
                if let Some(error) = &held.failure {
                    return Err(error.clone());
                }
                if let Some(replacement) = &held.replacement {
                    return Ok(replacement.clone());
                }
            }
            result
        })
    }
}
async fn admitted_run(f: &Fixture) -> String {
    let session = mutate(
        &f.c,
        "agent",
        None,
        None,
        "session.create",
        json!({"opId":op()}),
    )
    .await
    .unwrap();
    let receipt = mutate(
        &f.c,
        "agent",
        session["sessionId"].as_str(),
        None,
        "run.create",
        json!({"opId":op(),"input":"fixture only"}),
    )
    .await
    .unwrap();
    receipt["runId"].as_str().unwrap().into()
}

#[tokio::test]
async fn late_uncertain_reconciliation_cannot_replace_authoritative_receipt() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let operation = op();
    f.mock.data.lock().unwrap().fail_reply = true;
    let request = json!({"opId":operation,"title":"exact identity"});
    assert_eq!(
        mutate(&f.c, "agent", None, None, "session.create", request.clone())
            .await
            .unwrap()["status"],
        "uncertain"
    );
    let held = HeldReply::new(
        f.mock.clone(),
        "/hermes.action.get",
        Some(json!({"operationId":operation,"status":"uncertain"})),
    );
    f.c.live
        .agents
        .mock(Arc::new(HoldingTransport(held.clone())));
    let c = f.c.clone();
    let delayed_op = operation.clone();
    let delayed = tokio::spawn(async move { action(&c, &delayed_op, true).await.unwrap() });
    held.entered.notified().await;
    let accepted = action(&f.c, &operation, true).await.unwrap();
    assert_eq!(accepted["status"], "accepted");
    held.release.add_permits(1);
    assert_eq!(delayed.await.unwrap(), accepted);
    assert_eq!(receipt(&f.c, &operation).unwrap(), accepted);
    assert_eq!(
        mutate(&f.c, "agent", None, None, "session.create", request)
            .await
            .unwrap(),
        accepted
    );
    assert_eq!(f.writes(), 1);
    // An authoritative rejection is equally immutable, including a released claim.
    let rejected_op = op();
    db(&f.c)
        .unwrap()
        .execute(
            "INSERT INTO agent_actions VALUES(?,?,'agent','approval','{}',?,'rejected',NULL)",
            params![
                rejected_op,
                session(&f.c, accepted["sessionId"].as_str().unwrap()).unwrap()["scope"]
                    .as_str()
                    .unwrap(),
                json!({"opId":rejected_op,"status":"rejected"}).to_string()
            ],
        )
        .unwrap();
    let b = backend_for(
        &f.c,
        session(&f.c, accepted["sessionId"].as_str().unwrap()).unwrap()["scope"]
            .as_str()
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        finish(
            &f.c,
            &b,
            &rejected_op,
            &json!({"kind":"approval","request":{}}),
            json!({"operationId":rejected_op,"kind":"run.approval","status":"accepted"})
        )
        .unwrap()["status"],
        "rejected"
    );
}

#[tokio::test]
async fn authentication_stop_survives_routine_reads_and_queued_worker_until_explicit_refresh() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let first = admitted_run(&f).await;
    let second = admitted_run(&f).await;
    let r = run(&f.c, &first).unwrap();
    let b = backend_for(&f.c, r["scope"].as_str().unwrap())
        .await
        .unwrap();
    let mut status = f.mock.data.lock().unwrap().status.clone();
    status["run_id"] = r["remoteRunId"].clone();
    commit_page(&f.c,&b,&first,&status,&json!({"runId":r["remoteRunId"],"events":[],"nextSeq":-1,"snapshotRevision":1,"state":"paused","error":"gateway_auth_required"})).unwrap();
    profiles(&f.c, "agent").await.unwrap();
    sessions(&f.c, "agent", 0, 50).await.unwrap();
    observe(&f.c, &second, false).await.unwrap();
    assert_eq!(run(&f.c, &first).unwrap()["nextAllowed"], i64::MAX);
    let before = f.mock.data.lock().unwrap().calls.len();
    let lock = f.c.live.agents.observation(&first);
    let guard = lock.lock().await;
    let mut queued = Box::pin(observe(&f.c, &first, false));
    std::future::poll_fn(|cx| {
        assert!(queued.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    drop(guard);
    queued.await.unwrap();
    assert_eq!(f.mock.data.lock().unwrap().calls.len(), before);
    assert_eq!(run(&f.c, &first).unwrap()["streamState"], "auth_required");
    let endpoint = format!("/v1/agents/runs/{first}?refresh=true");
    assert_eq!(f.http("GET", &endpoint, None, true).await.0, StatusCode::OK);
    assert_eq!(run(&f.c, &first).unwrap()["streamState"], "observing");
    assert!(run(&f.c, &first).unwrap()["nextAllowed"].as_i64().unwrap() < i64::MAX);
    assert_eq!(f.writes(), 4);
}

#[tokio::test]
async fn worker_and_manual_observations_serialize_status_events_and_failure_publication() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let key = admitted_run(&f).await;
    let held = HeldReply::new(f.mock.clone(), "/hermes.run.events", None);
    f.c.live
        .agents
        .mock(Arc::new(HoldingTransport(held.clone())));
    let c = f.c.clone();
    let worker_key = key.clone();
    let worker = tokio::spawn(async move { observe(&c, &worker_key, false).await });
    held.entered.notified().await;
    // The older running observation is now waiting after its finite events reply.
    f.mock.data.lock().unwrap().status = json!({"status":"completed"});
    let mut manual = Box::pin(poll(&f.c, &key));
    std::future::poll_fn(|cx| {
        assert!(manual.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert_eq!(
        held.status_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    held.release.add_permits(1);
    worker.await.unwrap().unwrap();
    manual.await.unwrap();
    let latest = run(&f.c, &key).unwrap();
    assert_eq!(latest["status"], "completed");
    assert_eq!(latest["streamState"], "settled");
    assert_eq!(latest["controls"], json!([]));
    assert_eq!(
        held.status_calls.load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    assert_eq!(f.writes(), 2);
}

async fn sse_frame(f: &Fixture, path: &str) -> String {
    use tokio_stream::StreamExt;
    let response = router(f.c.clone())
        .with_state(f.c.clone())
        .oneshot(
            HttpRequest::builder()
                .uri(path)
                .header("authorization", "Bearer device")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let frame = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    String::from_utf8(frame.to_vec()).unwrap()
}

#[tokio::test]
async fn sse_gaps_require_snapshot_acknowledgement_and_restore_remains_explicit() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let key = admitted_run(&f).await;
    let r = run(&f.c, &key).unwrap();
    let b = backend_for(&f.c, r["scope"].as_str().unwrap())
        .await
        .unwrap();
    let mut status = f.mock.data.lock().unwrap().status.clone();
    status["run_id"] = r["remoteRunId"].clone();
    commit_page(&f.c,&b,&key,&status,&json!({"runId":r["remoteRunId"],"events":[],"nextSeq":-1,"snapshotRevision":1,"gap":true,"coverage":{"complete":false}})).unwrap();
    let path = format!("/v1/agents/runs/{key}/stream");
    let frame = sse_frame(&f, &path).await;
    assert!(frame.contains("event: resync"));
    assert!(frame.contains("projectionRevision"));
    assert!(frame.contains("resumeAfter"));
    let revision = events(&f.c, &key, 0, 100).unwrap()["gapAck"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(sse_frame(&f, &format!("{path}?gapAck={revision}"))
        .await
        .contains("event: heartbeat"));
    let snapshot = pocket_server::archive::export(&f.c.db).unwrap();
    pocket_server::archive::restore(
        &f.c.db,
        &snapshot,
        snapshot["identity"]["datasetId"].as_str().unwrap(),
    )
    .unwrap();
    assert!(sse_frame(&f, &format!("{path}?gapAck={revision}"))
        .await
        .contains("event: resync"));
    let restored_revision = events(&f.c, &key, 0, 100).unwrap()["gapAck"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(sse_frame(&f, &format!("{path}?gapAck={restored_revision}"))
        .await
        .contains("event: heartbeat"));
    assert_eq!(f.writes(), 2);
}

#[tokio::test]
async fn failed_worker_commits_pause_before_waiting_manual_recovery() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let key = admitted_run(&f).await;
    let mut held = HeldReply::new(f.mock.clone(), "/hermes.run.events", None);
    Arc::get_mut(&mut held).unwrap().failure =
        Some(Error::new(StatusCode::UNAUTHORIZED, "agent_auth_required"));
    f.c.live
        .agents
        .mock(Arc::new(HoldingTransport(held.clone())));
    let c = f.c.clone();
    let worker_key = key.clone();
    let worker = tokio::spawn(async move { observe(&c, &worker_key, false).await });
    held.entered.notified().await;
    f.mock.data.lock().unwrap().status = json!({"status":"completed"});
    let mut manual = Box::pin(poll(&f.c, &key));
    std::future::poll_fn(|cx| {
        assert!(manual.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert_eq!(
        held.status_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    held.release.add_permits(1);
    assert_eq!(
        worker.await.unwrap().unwrap_err().code,
        "agent_auth_required"
    );
    assert_eq!(run(&f.c, &key).unwrap()["streamState"], "auth_required");
    manual.await.unwrap();
    assert_eq!(run(&f.c, &key).unwrap()["status"], "completed");
    assert_eq!(run(&f.c, &key).unwrap()["streamState"], "settled");
    assert_eq!(run(&f.c, &key).unwrap()["error"], Value::Null);
    assert_eq!(f.writes(), 2);
}

#[tokio::test]
async fn late_rejected_control_receipt_cannot_release_an_accepted_prompt_claim() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let key = admitted_run(&f).await;
    let r = run(&f.c, &key).unwrap();
    let sid = r["sessionId"].as_str().unwrap();
    let operation = op();
    let request = json!({"opId":operation,"kind":"clarify","requestId":"q","executionGeneration":7,"answer":"fixture answer"});
    f.mock.data.lock().unwrap().fail_reply = true;
    assert_eq!(
        mutate(
            &f.c,
            "agent",
            Some(sid),
            Some(&key),
            "clarify",
            request.clone()
        )
        .await
        .unwrap()["status"],
        "uncertain"
    );
    let accepted = action(&f.c, &operation, true).await.unwrap();
    assert_eq!(accepted["status"], "accepted");
    let b = backend_for(&f.c, r["scope"].as_str().unwrap())
        .await
        .unwrap();
    let frozen =
        json!({"source":"agent","session":sid,"run":key,"kind":"clarify","request":request});
    assert_eq!(
        finish(
            &f.c,
            &b,
            &operation,
            &frozen,
            json!({"operationId":operation,"kind":"run.clarify","status":"rejected"})
        )
        .unwrap(),
        accepted
    );
    let claim_present: bool = db(&f.c)
        .unwrap()
        .query_row(
            "SELECT claim IS NOT NULL FROM agent_actions WHERE op=?",
            [&operation],
            |r| r.get(0),
        )
        .unwrap();
    assert!(claim_present);
    let duplicate = json!({"opId":op(),"kind":"clarify","requestId":"q","executionGeneration":7,"answer":"another answer"});
    assert_eq!(
        mutate(&f.c, "agent", Some(sid), Some(&key), "clarify", duplicate)
            .await
            .unwrap_err()
            .code,
        "prompt_already_attempted"
    );
    assert_eq!(f.writes(), 3);
}

#[tokio::test]
async fn failed_late_reconciliation_returns_latest_durable_receipt() {
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let operation = op();
    f.mock.data.lock().unwrap().fail_reply = true;
    mutate(
        &f.c,
        "agent",
        None,
        None,
        "session.create",
        json!({"opId":operation}),
    )
    .await
    .unwrap();
    let mut held = HeldReply::new(f.mock.clone(), "/hermes.action.get", None);
    Arc::get_mut(&mut held).unwrap().failure =
        Some(Error::new(StatusCode::NOT_FOUND, "action_not_found"));
    f.c.live
        .agents
        .mock(Arc::new(HoldingTransport(held.clone())));
    let c = f.c.clone();
    let delayed_op = operation.clone();
    let delayed = tokio::spawn(async move { action(&c, &delayed_op, true).await.unwrap() });
    held.entered.notified().await;
    let accepted = action(&f.c, &operation, true).await.unwrap();
    held.release.add_permits(1);
    assert_eq!(delayed.await.unwrap(), accepted);
    assert_eq!(accepted["status"], "accepted");
    assert_eq!(f.writes(), 1);
}

#[tokio::test]
async fn active_sse_gap_transition_and_invalid_cursors_emit_resync_without_transcript() {
    use tokio_stream::StreamExt;
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    let key = admitted_run(&f).await;
    let path = format!("/v1/agents/runs/{key}/stream");
    let response = router(f.c.clone())
        .with_state(f.c.clone())
        .oneshot(
            HttpRequest::builder()
                .uri(&path)
                .header("authorization", "Bearer device")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut stream = response.into_body().into_data_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert!(std::str::from_utf8(&first)
        .unwrap()
        .contains("event: heartbeat"));
    let r = run(&f.c, &key).unwrap();
    let b = backend_for(&f.c, r["scope"].as_str().unwrap())
        .await
        .unwrap();
    let mut status = f.mock.data.lock().unwrap().status.clone();
    status["run_id"] = r["remoteRunId"].clone();
    commit_page(&f.c,&b,&key,&status,&json!({"runId":r["remoteRunId"],"events":[{"seq":1,"run_id":r["remoteRunId"],"event":"message.delta","delta":"PRIVATE_TRANSCRIPT"}],"nextSeq":1,"snapshotRevision":1,"gap":true,"coverage":{"complete":false}})).unwrap();
    assert!(
        run(&f.c, &key).unwrap()["projectionRevision"]
            .as_i64()
            .unwrap()
            > r["projectionRevision"].as_i64().unwrap()
    );
    let frame = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = std::str::from_utf8(&frame).unwrap();
    assert!(frame.contains("event: resync"));
    assert!(!frame.contains("PRIVATE_TRANSCRIPT"));
    assert!(stream.next().await.is_none());
    // A stale pre-gap acknowledgement cannot bypass recovery.
    assert!(sse_frame(
        &f,
        &format!("{path}?gapAck={}", gap_ack(&f.c, &key, &r).unwrap())
    )
    .await
    .contains("event: resync"));
    let latest = events(&f.c, &key, 0, 100).unwrap()["gapAck"]
        .as_str()
        .unwrap()
        .to_owned();
    let replay = sse_frame(&f, &format!("{path}?gapAck={latest}")).await;
    assert!(replay.contains("agent.event"));
    assert!(replay.contains("PRIVATE_TRANSCRIPT"));
    // Historical gap acknowledgements survive ordinary new events/revisions.
    commit_page(&f.c,&b,&key,&status,&json!({"runId":r["remoteRunId"],"events":[{"seq":2,"run_id":r["remoteRunId"],"event":"message.delta","delta":"next"}],"nextSeq":2,"snapshotRevision":1,"gap":false,"coverage":{"complete":false}})).unwrap();
    assert_eq!(events(&f.c, &key, 0, 100).unwrap()["gapAck"], latest);
    assert!(sse_frame(&f, &format!("{path}?gapAck={latest}"))
        .await
        .contains("agent.event"));
    let ahead = sse_frame(&f, &format!("{path}?after=999999&gapAck={latest}")).await;
    assert!(ahead.contains("event: resync"));
    assert!(ahead.contains("cursor_ahead"));
    let watermark = events(&f.c, &key, 0, 100).unwrap()["cursor"]
        .as_i64()
        .unwrap();
    db(&f.c)
        .unwrap()
        .execute(
            "UPDATE agent_runs SET watermark=? WHERE id=?",
            params![watermark, key],
        )
        .unwrap();
    let expired = sse_frame(&f, &format!("{path}?gapAck={latest}")).await;
    assert!(expired.contains("cursor_gap"));
    assert!(!expired.contains("PRIVATE_TRANSCRIPT"));
    assert_eq!(f.writes(), 2);
}

#[tokio::test]
async fn context_routes_send_only_the_selected_screenshot_to_switchboard() {
    use base64::Engine;
    use sha2::Digest;
    let _serial = crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f = Fixture::new();
    async fn context_post(c: Arc<Config>, path: &str, body: Value) -> (StatusCode, Value) {
        let req = HttpRequest::builder().method("POST").uri(path)
            .header("authorization", "Bearer device").header("content-type", "application/json")
            .body(Body::from(body.to_string())).unwrap();
        let response = crate::context_agent::router().with_state(c).oneshot(req).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes).to_string())))
    }
    let bytes = [137u8,80,78,71,13,10,26,10,0];
    let data = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes));
    let image = json!({"dataUrl":data,"sha256":format!("{:x}",sha2::Sha256::digest(bytes)),"reviewed":true,"sensitiveDataChecked":true,"redacted":false});
    let capture = json!({"version":1,"captureId":op(),"capturedAt":chrono::Utc::now().to_rfc3339(),"app":"Screen","context":{"kind":"screen","label":"Fixture","refs":{}},"screenshot":image});
    let replacement_bytes=[137u8,80,78,71,13,10,26,10,1];
    let replacement_data=format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(replacement_bytes));
    let replacement=json!({"dataUrl":replacement_data,"sha256":format!("{:x}",sha2::Sha256::digest(replacement_bytes)),"reviewed":true,"sensitiveDataChecked":true,"redacted":false});
    for mode in ["off","initial","new"] {
        let session_request=json!({"opId":op(),"agentSourceId":"agent","capture":capture});
        let (status, session) = context_post(f.c.clone(),"/v1/context-agent/sessions",session_request.clone()).await;
        assert_eq!(status,StatusCode::OK,"{session}");
        let before=f.writes();let (status,replayed)=context_post(f.c.clone(),"/v1/context-agent/sessions",session_request).await;
        assert_eq!(status,StatusCode::OK,"{replayed}");assert_eq!(session["contextSessionId"],replayed["contextSessionId"]);assert_eq!(f.writes(),before);
        let id=session["contextSessionId"].as_str().unwrap();let path=format!("/v1/context-agent/sessions/{id}/runs");
        let mut request=json!({"opId":op(),"input":"Fixture question"});
        if mode=="off" {request["screenshot"]=Value::Null;} else if mode=="new" {request["screenshot"]=replacement.clone();}
        if mode=="new" {
            let mut invalid=request.clone();invalid["screenshot"]["sha256"]=json!("invalid");
            let before=f.writes();let (status,_)=context_post(f.c.clone(),&path,invalid).await;
            assert_eq!(status,StatusCode::BAD_REQUEST);assert_eq!(f.writes(),before);
        }
        let (status, receipt)=context_post(f.c.clone(),&path,request.clone()).await;
        assert_eq!(status,StatusCode::OK,"{receipt}");assert_eq!(receipt["status"],"accepted");
        let before=f.writes();let (status,replay)=context_post(f.c.clone(),&path,request).await;
        assert_eq!(status,StatusCode::OK,"{replay}");assert_eq!(replay["runId"],receipt["runId"]);assert_eq!(f.writes(),before);
        let m=f.mock.data.lock().unwrap();let (_,sent)=m.calls.iter().rev().find(|(path,_)|path.ends_with("/hermes.run.create")).unwrap();
        match mode {
            "initial"=>assert_eq!(sent["input"][1]["image_url"],data),
            "new"=>assert_eq!(sent["input"][1]["image_url"],replacement_data),
            _=>{assert!(sent["input"].is_string());assert!(!sent["input"].to_string().contains("data:image"));}
        }
    }
    let missing=HttpRequest::builder().uri("/v1/context-agent/sessions").body(Body::empty()).unwrap();
    assert_eq!(crate::context_agent::router().with_state(f.c.clone()).oneshot(missing).await.unwrap().status(),StatusCode::UNAUTHORIZED);
    let request=HttpRequest::builder().uri("/v1/context-agent/sessions?offset=0").header("authorization","Bearer device").body(Body::empty()).unwrap();
    let response=crate::context_agent::router().with_state(f.c.clone()).oneshot(request).await.unwrap();assert_eq!(response.status(),StatusCode::OK);
    let listing:Value=serde_json::from_slice(&to_bytes(response.into_body(),1024*1024).await.unwrap()).unwrap();
    assert_eq!(listing["sessions"].as_array().unwrap().len(),3);assert!(!listing.to_string().contains("data:image"));assert!(listing["nextOffset"].is_null());
    let m=f.mock.data.lock().unwrap();let titles:Vec<_>=m.calls.iter().filter(|(path,_)|path.ends_with("/hermes.session.create")).map(|(_,args)|args["title"].as_str().unwrap().to_string()).collect();
    let distinct:std::collections::HashSet<_>=titles.iter().collect();assert_eq!(titles.len(),3);assert_eq!(distinct.len(),3);
}

#[tokio::test]
async fn context_actions_http_separate_prepare_from_device_confirmation() {
    let _serial=crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f=Fixture::new();
    let old=std::env::var_os("POCKET_CONTEXT_TOOL_TOKEN");
    std::env::set_var("POCKET_CONTEXT_TOOL_TOKEN","fixture-bridge-token-1234567890");
    async fn call(c:Arc<Config>,path:&str,token:&str,native:Option<&str>,body:Value)->(StatusCode,Value){
        let mut req=HttpRequest::builder().method("POST").uri(path).header("authorization",format!("Bearer {token}")).header("content-type","application/json");
        if let Some(id)=native { req=req.header("x-hermes-session-id",id).header("x-hermes-profile","pda"); }
        let response=crate::context_agent::router().with_state(c).oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status=response.status();let bytes=to_bytes(response.into_body(),4*1024*1024).await.unwrap();
        (status,serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    let source=op();let d=db(&f.c).unwrap();
    d.execute_batch("CREATE TABLE IF NOT EXISTS calendars(id TEXT PRIMARY KEY,config TEXT NOT NULL,last_run TEXT,last_error TEXT,running INTEGER NOT NULL DEFAULT 0);").unwrap();
    d.execute("INSERT INTO calendars(id,config) VALUES(?,?)",params![source,json!({"contract":true,"allowWrite":true,"calendarId":"fixture-calendar","connection":"fixture-connection","provider":"fixture"}).to_string()]).unwrap();drop(d);
    let capture=json!({"version":1,"captureId":op(),"capturedAt":chrono::Utc::now().to_rfc3339(),"app":"Agenda","context":{"kind":"agenda","label":"Fixture","refs":{"sourceId":source,"calendarId":"fixture-calendar"}}});
    let (status,session)=call(f.c.clone(),"/v1/context-agent/sessions","device",None,json!({"opId":op(),"agentSourceId":"agent","capture":capture})).await;
    assert_eq!(status,StatusCode::OK,"{session}");let native=session["native"]["sessionId"].as_str().unwrap();
    let event=json!({"title":"Fixture appointment","start":{"date":"2026-12-01"},"end":{"date":"2026-12-02"}});
    let prepare=json!({"toolCallId":op(),"tool":"calendar.create.prepare","arguments":{"sourceId":source,"event":event}});
    let (status,_)=call(f.c.clone(),"/v1/context-agent/tools/prepare","device",Some(native),prepare.clone()).await;assert_eq!(status,StatusCode::UNAUTHORIZED);
    let (status,proposal)=call(f.c.clone(),"/v1/context-agent/tools/prepare","fixture-bridge-token-1234567890",Some(native),prepare.clone()).await;
    assert_eq!(status,StatusCode::OK,"{proposal}");assert_eq!(proposal["preview"]["event"],event);
    let (_,repeat)=call(f.c.clone(),"/v1/context-agent/tools/prepare","fixture-bridge-token-1234567890",Some(native),prepare).await;assert_eq!(repeat["id"],proposal["id"]);
    let count:i64=db(&f.c).unwrap().query_row("SELECT count(*) FROM calendar_commands",[],|r|r.get(0)).unwrap();assert_eq!(count,0);
    let path=format!("/v1/context-agent/proposals/{}/confirm",proposal["id"].as_str().unwrap());
    let confirmation=json!({"opId":op(),"proposalRevision":proposal["revision"],"argumentHash":proposal["argumentHash"],"contextDigest":proposal["contextDigest"]});
    let (status,_)=call(f.c.clone(),&path,"fixture-bridge-token-1234567890",Some(native),confirmation.clone()).await;assert_eq!(status,StatusCode::UNAUTHORIZED);
    let (status,receipt)=call(f.c.clone(),&path,"device",None,confirmation.clone()).await;assert_eq!(status,StatusCode::OK,"{receipt}");assert_eq!(receipt["status"],"pending");
    let (status,repeat)=call(f.c.clone(),&path,"device",None,confirmation).await;assert_eq!(status,StatusCode::OK);assert_eq!(repeat,receipt);
    let count:i64=db(&f.c).unwrap().query_row("SELECT count(*) FROM calendar_commands",[],|r|r.get(0)).unwrap();assert_eq!(count,1);
    let (_,cancelled_proposal)=call(f.c.clone(),"/v1/context-agent/tools/prepare","fixture-bridge-token-1234567890",Some(native),json!({"toolCallId":op(),"tool":"calendar.create.prepare","arguments":{"sourceId":source,"event":event}})).await;
    let cancel_path=format!("/v1/context-agent/proposals/{}/cancel",cancelled_proposal["id"].as_str().unwrap());
    let (status,_)=call(f.c.clone(),&cancel_path,"fixture-bridge-token-1234567890",Some(native),json!({})).await;assert_eq!(status,StatusCode::UNAUTHORIZED);
    let (status,cancelled)=call(f.c.clone(),&cancel_path,"device",None,json!({})).await;assert_eq!(status,StatusCode::OK);assert_eq!(cancelled["status"],"cancelled");
    let cancel_confirm=format!("/v1/context-agent/proposals/{}/confirm",cancelled_proposal["id"].as_str().unwrap());
    let (status,_)=call(f.c.clone(),&cancel_confirm,"device",None,json!({"opId":op(),"proposalRevision":cancelled_proposal["revision"],"argumentHash":cancelled_proposal["argumentHash"],"contextDigest":cancelled_proposal["contextDigest"]})).await;assert_eq!(status,StatusCode::GONE);
    let count:i64=db(&f.c).unwrap().query_row("SELECT count(*) FROM calendar_commands",[],|r|r.get(0)).unwrap();assert_eq!(count,1);
    // A chat proposal is also bound to its original destination and remains read-only until confirmed.
    let source_path=f.dir.join("sources.json");let mut sources:Value=serde_json::from_str(&std::fs::read_to_string(&source_path).unwrap()).unwrap();
    sources.as_array_mut().unwrap().iter_mut().find(|s|s["id"]=="human").unwrap()["allowSend"]=json!(true);std::fs::write(&source_path,sources.to_string()).unwrap();
    let chat_id=op();let d=crate::chat::db(&f.c).unwrap();d.execute("INSERT INTO chat_conversations(id,source,target,title) VALUES(?,?,?,?)",params![chat_id,"human","original-target","Fixture chat"]).unwrap();drop(d);
    let chat_capture=json!({"version":1,"captureId":op(),"capturedAt":chrono::Utc::now().to_rfc3339(),"app":"Chat","context":{"kind":"chat","label":"Fixture chat","refs":{"conversationId":chat_id,"sourceId":"human"}}});
    let (status,chat_session)=call(f.c.clone(),"/v1/context-agent/sessions","device",None,json!({"opId":op(),"agentSourceId":"agent","capture":chat_capture})).await;assert_eq!(status,StatusCode::OK);
    let chat_native=chat_session["native"]["sessionId"].as_str().unwrap();
    let (status,chat_proposal)=call(f.c.clone(),"/v1/context-agent/tools/prepare","fixture-bridge-token-1234567890",Some(chat_native),json!({"toolCallId":op(),"tool":"chat.reply.prepare","arguments":{"text":"Fixture reply"}})).await;
    assert_eq!(status,StatusCode::OK,"{chat_proposal}");assert_eq!(chat_proposal["preview"]["destination"],"original-target");assert_eq!(chat_proposal["preview"]["text"],"Fixture reply");
    let d=crate::chat::db(&f.c).unwrap();d.execute("UPDATE chat_conversations SET target='changed-target' WHERE id=?",[&chat_id]).unwrap();drop(d);
    let chat_confirm=format!("/v1/context-agent/proposals/{}/confirm",chat_proposal["id"].as_str().unwrap());
    let (status,_)=call(f.c.clone(),&chat_confirm,"device",None,json!({"opId":op(),"proposalRevision":chat_proposal["revision"],"argumentHash":chat_proposal["argumentHash"],"contextDigest":chat_proposal["contextDigest"]})).await;assert_eq!(status,StatusCode::CONFLICT);
    let count:i64=crate::chat::db(&f.c).unwrap().query_row("SELECT count(*) FROM chat_writes",[],|r|r.get(0)).unwrap();assert_eq!(count,0);
    let chat_cancel=format!("/v1/context-agent/proposals/{}/cancel",chat_proposal["id"].as_str().unwrap());let (status,chat_cancelled)=call(f.c.clone(),&chat_cancel,"device",None,json!({})).await;assert_eq!(status,StatusCode::OK);assert_eq!(chat_cancelled["status"],"cancelled");
    let d=crate::chat::db(&f.c).unwrap();d.execute("UPDATE chat_conversations SET target='original-target' WHERE id=?",[&chat_id]).unwrap();drop(d);
    let (_,send_proposal)=call(f.c.clone(),"/v1/context-agent/tools/prepare","fixture-bridge-token-1234567890",Some(chat_native),json!({"toolCallId":op(),"tool":"chat.reply.prepare","arguments":{"text":"Approved fixture reply"}})).await;
    let calls=Arc::new(Mutex::new(Vec::<Value>::new()));let observed=calls.clone();
    let mock=axum::Router::new().route("/api/connections/{id}/contracts/v1/call",axum::routing::post(move |Json(body):Json<Value>|{let observed=observed.clone();async move{observed.lock().unwrap().push(body);Json(json!({"status":"accepted"}))}}));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let base=format!("http://{}",listener.local_addr().unwrap());let server=tokio::spawn(async move {axum::serve(listener,mock).await.unwrap()});
    let c=Arc::new(Config{admin_proxy_key:f.c.admin_proxy_key.clone(),admin_users:f.c.admin_users.clone(),public_url:f.c.public_url.clone(),calendar_lock:tokio::sync::Mutex::new(()),live:crate::live::Runtime::new(),db:f.c.db.clone(),key:f.c.key.clone(),sprint_worker_key:String::new(),switchboard:base,switchboard_token:"fixture".into()});
    let send_path=format!("/v1/context-agent/proposals/{}/confirm",send_proposal["id"].as_str().unwrap());let send=json!({"opId":op(),"proposalRevision":send_proposal["revision"],"argumentHash":send_proposal["argumentHash"],"contextDigest":send_proposal["contextDigest"]});
    let (status,receipt)=call(c.clone(),&send_path,"device",None,send.clone()).await;assert_eq!(status,StatusCode::OK,"{receipt}");assert_eq!(receipt["status"],"accepted");
    let (status,replay)=call(c,&send_path,"device",None,send).await;assert_eq!(status,StatusCode::OK);assert_eq!(replay,receipt);
    let sent=calls.lock().unwrap();assert_eq!(sent.len(),1);assert_eq!(sent[0]["operation"],"messaging.messages.send");assert_eq!(sent[0]["arguments"]["conversationId"],"original-target");assert_eq!(sent[0]["arguments"]["text"],"Approved fixture reply");drop(sent);server.abort();
    match old {Some(v)=>std::env::set_var("POCKET_CONTEXT_TOOL_TOKEN",v),None=>std::env::remove_var("POCKET_CONTEXT_TOOL_TOKEN")}
}

#[tokio::test]
async fn legacy_context_session_replay_keeps_its_original_title() {
    let _serial=crate::chat::SOURCE_TEST_LOCK.lock().await;
    let f=Fixture::new();let operation=op();let id=op();
    let capture=json!({"version":1,"captureId":op(),"capturedAt":chrono::Utc::now().to_rfc3339(),"app":"Screen","context":{"kind":"screen","label":"Fixture","refs":{}}});
    let original=mutate(&f.c,"agent",None,None,"session.create",json!({"opId":operation,"title":"Context · Screen"})).await.unwrap();assert_eq!(original["status"],"accepted");
    let d=db(&f.c).unwrap();let dataset=pocket_server::archive::identity(&d).unwrap();
    let fence=json!({"dataset":dataset,"profile":"pda","backendId":"reviewed-test-backend","digest":"fixture"});let input=json!({"opId":operation,"agentSourceId":"agent","capture":capture});
    d.execute("INSERT INTO context_agent_sessions(id,op,input,capture,digest,source,fence,status,receipt,created,expires) VALUES(?,?,?,?,?,?,?,?,?,?,?)",params![id,operation,input.to_string(),capture.to_string(),"fixture","agent",fence.to_string(),"accepted",original.to_string(),1,i64::MAX]).unwrap();drop(d);
    let req=HttpRequest::builder().method("POST").uri("/v1/context-agent/sessions").header("authorization","Bearer device").header("content-type","application/json").body(Body::from(input.to_string())).unwrap();
    let before=f.writes();let response=crate::context_agent::router().with_state(f.c.clone()).oneshot(req).await.unwrap();assert_eq!(response.status(),StatusCode::OK);
    let value:Value=serde_json::from_slice(&to_bytes(response.into_body(),1024*1024).await.unwrap()).unwrap();assert_eq!(value["contextSessionId"],id);assert_eq!(value["status"],"accepted");assert_eq!(f.writes(),before);
}
