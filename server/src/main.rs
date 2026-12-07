mod active_chat;
mod apk_http;
#[cfg(test)]
#[path = "../tests/support/active_chat_routes.rs"]
mod active_chat_routes;
mod admin;
mod calendar;
mod calendar_writer;
mod chat;
mod common_chat;
mod contracts;
mod context_agent;
mod email;
mod feedback_http;
mod live;
mod store;
mod upstream;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
async fn build_identity(State(c):State<Arc<Config>>,h:HeaderMap)->Result<Json<Value>,(StatusCode,String)>{
    if !authorized_token(&h,&c.sprint_worker_key){return Err((StatusCode::UNAUTHORIZED,"Unauthorized".into()))}
    Ok(Json(json!({"commit":option_env!("POCKET_BUILD_COMMIT")})))
}
struct Config {
    admin_proxy_key: String,
    admin_users: Vec<String>,
    public_url: String,
    calendar_lock: tokio::sync::Mutex<()>,
    live: live::Runtime,
    db: String,
    key: String,
    sprint_worker_key: String,
    switchboard: String,
    switchboard_token: String,
}
fn authorized(h: &HeaderMap, c: &Config) -> bool {
    authorized_token(h,&c.key)
}
fn authorized_token(h:&HeaderMap, token:&str)->bool{
    if token.is_empty(){return false}
    let expected = format!("Bearer {}", token);
    let got = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut difference = got.len() ^ expected.len();
    for (i, b) in expected.bytes().enumerate() {
        difference |= (b ^ got.as_bytes().get(i).copied().unwrap_or(0)) as usize;
    }
    difference == 0
}
#[derive(Deserialize)]
struct Exchange {
    #[serde(default)]
    cursor: i64,
    #[serde(default)]
    operations: Vec<pocket_server::Change>,
    #[serde(default)]
    kinds: Option<Vec<String>>,
}
async fn sync(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Json(input): Json<Exchange>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if !authorized(&h, &c) {
        return Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()));
    };
    let db = c.db.clone();
    tokio::task::spawn_blocking(move || {
        pocket_server::exchange_client(&db, input.cursor, input.operations).map(|mut value| {
            if let Some(kinds) = input.kinds {
                if let Some(changes) = value["changes"].as_array_mut() {
                    changes.retain(|c| {
                        c["kind"]
                            .as_str()
                            .is_some_and(|k| kinds.iter().any(|v| v == k))
                    })
                }
            }
            value
        })
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Storage worker failed".into(),
        )
    })?
    .map(Json)
    .map_err(|e| (StatusCode::CONFLICT, e))
}
async fn capabilities(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    if !authorized(&h, &c) {
        return Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()));
    }
    let identity =
        pocket_server::archive::identity(&pocket_server::open(&c.db).map_err(admin::error)?)
            .map_err(admin::error)?;
    let bridge_ready = std::env::var("POCKET_CONTEXT_TOOL_TOKEN").is_ok_and(|token| token.len() >= 16);
    let mut result = serde_json::json!({"dataset":identity,"email":true,"feedbackBacklog":true,"feedbackSprintProtocol":1,"feedbackSprintArchive":true,"officeSync":true,"documentCheckpoints":true,"calendarAppearance":true,"agendaViewSets":true,"agendaDocumentLocations":true,"agendaDocumentMembership":true,"protocol":1,"agendaAnnotations":true,"liveSync":true,"activeChatProtocol":1,"hermesProtocol":1,"humanChatBrokerProtocol":1,"calendarCommands":true,"calendarWriteProtocol":1,"contextAgentProtocol":1,"contextAgentTools":bridge_ready});
    result.as_object_mut().unwrap().extend(
        feedback_http::capability_fields()
            .as_object()
            .unwrap()
            .clone(),
    );
    Ok(Json(result))
}
async fn connections(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    if !authorized(&h, &c) {
        return Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()));
    };
    if admin::switchboard(&c).0.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Switchboard is not configured".into(),
        ));
    };
    let r = reqwest::Client::new()
        .get(format!(
            "{}/api/connections",
            admin::switchboard(&c).0.trim_end_matches('/')
        ))
        .bearer_auth(admin::switchboard(&c).1)
        .send()
        .await
        .map_err(|_| (StatusCode::BAD_GATEWAY, "Switchboard unavailable".into()))?;
    if !r.status().is_success() {
        return Err((
            StatusCode::BAD_GATEWAY,
            "Switchboard authentication or connection failed".into(),
        ));
    };
    r.json::<Value>().await.map(Json).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "Invalid Switchboard response".into(),
        )
    })
}
async fn conflict_list(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    if !authorized(&h, &c) {
        return Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()));
    };
    let db = c.db.clone();
    tokio::task::spawn_blocking(move || pocket_server::conflicts(&db))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Storage worker failed".into(),
            )
        })?
        .map(Json)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Storage failed".into()))
}
#[tokio::main]
async fn main() {
    if std::env::args().any(|a| a == "--healthcheck") {
        let ok = reqwest::Client::new()
            .get("http://127.0.0.1:8788/health")
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        std::process::exit(if ok { 0 } else { 1 });
    }
    let key = std::env::var("POCKET_DEVICE_TOKEN")
        .expect("Set POCKET_DEVICE_TOKEN (at least 32 characters)");
    assert!(key.len() >= 32, "Device token too short");
    let sprint_worker_key=std::env::var("POCKET_SPRINT_WORKER_TOKEN").unwrap_or_default();
    assert!(sprint_worker_key.is_empty()||(sprint_worker_key.len()>=32&&sprint_worker_key!=key),"Sprint worker token must be distinct and at least 32 characters");
    let c = Arc::new(Config {
        admin_proxy_key: std::env::var("POCKET_ADMIN_PROXY_KEY").unwrap_or_default(),
        admin_users: std::env::var("POCKET_ADMIN_USERS")
            .unwrap_or("example-user".into())
            .split(',')
            .map(str::to_owned)
            .collect(),
        public_url: std::env::var("POCKET_PUBLIC_URL").unwrap_or("http://localhost:8788".into()),
        calendar_lock: tokio::sync::Mutex::new(()),
        live: live::Runtime::new(),
        db: std::env::var("POCKET_DB").unwrap_or("pocket-server.sqlite".into()),
        key,
        sprint_worker_key,
        switchboard: std::env::var("SWITCHBOARD_URL").unwrap_or_default(),
        switchboard_token: std::env::var("SWITCHBOARD_TOKEN").unwrap_or_default(),
    });
    // Kept for the process lifetime, shared by serving and offline restore commands.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(format!("{}.service-lock", c.db))
        .expect("Open dataset lock");
    lock.try_lock()
        .expect("Dataset is already in use: stop the service before restoring");
    pocket_server::open(&c.db).expect("Open database");
    admin::db(&c).expect("Initialize administration storage");
    chat::db(&c).expect("Initialize chat storage");
    let args: Vec<String> = std::env::args().collect();
    if let Some(n) = args.iter().position(|a| a == "--dataset-export") {
        let target = args.get(n + 1).expect("Export path required");
        let snapshot = pocket_server::archive::export(&c.db).expect("Export dataset");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(target)
            .expect("Create export (existing files are not overwritten)");
        serde_json::to_writer(&mut file, &snapshot).expect("Write export");
        file.sync_all().expect("Persist export");
        println!("Dataset exported");
        return;
    }
    if let Some(n) = args.iter().position(|a| a == "--dataset-restore") {
        let file = args.get(n + 1).expect("Snapshot path required");
        let expected = args.get(n + 2).expect("Reviewed dataset ID required");
        let snapshot: Value = serde_json::from_slice(&std::fs::read(file).expect("Read snapshot"))
            .expect("Parse snapshot");
        pocket_server::archive::review(&snapshot).expect("Validate snapshot before backup");
        let before = pocket_server::archive::export(&c.db).expect("Back up current dataset");
        let backup = format!(
            "{}.before-restore-{}.json",
            c.db,
            chrono::Utc::now().timestamp_millis()
        );
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&backup).expect("Create pre-restore backup");
        serde_json::to_writer(&mut file, &before).expect("Write pre-restore backup");
        file.sync_all().expect("Persist pre-restore backup");
        let result =
            pocket_server::archive::restore(&c.db, &snapshot, expected).expect("Restore dataset");
        println!("{}", result);
        return;
    }
    live::start(c.clone());
    calendar::start(c.clone());
    calendar_writer::start(c.clone());
    chat::agent::start(c.clone());
    let app = Router::new()
        .merge(context_agent::router().with_state(c.clone()))
        .merge(admin::router(c.clone()))
        .merge(chat::agent::router(c.clone()))
        .route(
            "/health",
            get(|| async { Json(json!({"status":"ok","apiVersion":1})) }),
        )
        .route("/v1/chat/active", post(chat::active_interest))
        .route(
            "/v1/feedback/capabilities",
            get(feedback_http::capabilities),
        )
        .route(
            "/v1/feedback/{id}/images/{image}",
            post(feedback_http::upload),
        )
        .route("/v1/feedback/sprints", get(feedback_http::sprints))
        .route("/v1/feedback/plan", get(feedback_http::planning).post(feedback_http::save_planning))
        .route("/v1/feedback/sprints/{id}", get(feedback_http::sprint))
        .route("/v1/feedback/sprints/{id}/start", post(feedback_http::start_run))
        .route("/v1/feedback/runs", get(feedback_http::list_runs))
        .route("/v1/feedback/runs/{id}", get(feedback_http::get_run))
        .route("/v1/feedback/runs/{id}/approve", post(feedback_http::approve_run))
        .route("/v1/feedback/runs/{run}/items/{feedback}/comments", get(feedback_http::run_comments).post(feedback_http::add_run_comment))
        .route("/v1/feedback/runs/{run}/items/{feedback}/answers", post(feedback_http::answer_run_question))
        .route("/v1/sprint-worker/claim", post(feedback_http::worker_claim))
        .route("/v1/sprint-worker/item-runs/claim", post(feedback_http::worker_item_claim))
        .route("/v1/sprint-worker/item-actions", get(feedback_http::worker_item_actions))
        .route("/v1/sprint-worker/item-runs/{id}/renew", post(feedback_http::worker_item_renew))
        .route("/v1/sprint-worker/item-runs/{id}/context", post(feedback_http::worker_item_context))
        .route("/v1/sprint-worker/item-runs/{id}/transition", post(feedback_http::worker_item_transition))
        .route("/v1/sprint-worker/item-runs/{id}/plan", post(feedback_http::worker_item_plan))
        .route("/v1/sprint-worker/item-runs/{id}/build-complete", post(feedback_http::worker_item_build_complete))
        .route("/v1/sprint-worker/item-runs/{id}/questions", post(feedback_http::worker_item_questions))
        .route("/v1/sprint-worker/item-runs/{id}/progress", post(feedback_http::worker_item_progress))
        .route("/v1/sprint-worker/item-runs/{id}/fail", post(feedback_http::worker_item_fail))
        .route("/v1/sprint-worker/item-runs/{id}/integrate/claim", post(feedback_http::worker_item_integration_claim))
        .route("/v1/sprint-worker/item-runs/{id}/integrate/context", post(feedback_http::worker_item_integration_context))
        .route("/v1/sprint-worker/item-runs/{id}/integrate/fail", post(feedback_http::worker_item_integration_fail))
        .route("/v1/sprint-worker/item-runs/{id}/integrate/questions", post(feedback_http::worker_item_integration_questions))
        .route("/v1/sprint-worker/item-runs/{id}/integrate/finish", post(feedback_http::worker_item_integration_finish))
        .route("/v1/sprint-worker/runs/{id}/item-releases", post(feedback_http::worker_item_release_auto))
        .route("/v1/sprint-worker/item-releases/{id}/claim", post(feedback_http::worker_item_release_claim))
        .route("/v1/sprint-worker/item-releases/{id}/attention", post(feedback_http::worker_item_release_attention))
        .route("/v1/sprint-worker/item-releases/{id}/prepare", post(feedback_http::worker_item_release_prepare))
        .route("/v1/sprint-worker/item-releases/{id}/finish", post(feedback_http::worker_item_release_finish))
        .route("/v1/sprint-worker/item-releases/{id}/apk", post(apk_http::publish_items).layer(axum::extract::DefaultBodyLimit::max(pocket_server::apk_release::MAX_APK)))
        .route("/v1/sprint-worker/runs/{id}/integration-head", get(feedback_http::worker_get_integration_head).post(feedback_http::worker_integration_head))
        .route("/v1/sprint-worker/build-identity", get(build_identity))
        .route("/v1/sprint-worker/runs/{id}/release", post(apk_http::publish).layer(axum::extract::DefaultBodyLimit::max(pocket_server::apk_release::MAX_APK)))
        .route("/v1/store/catalog", get(store::catalog))
        .layer(axum::Extension(Arc::new(store::Store::new())))
        .route("/v1/releases/latest", get(apk_http::latest))
        .route("/v1/releases/{version}/apk", get(apk_http::download))
        .route("/v1/sprint-worker/runs/{id}/planning-context", get(feedback_http::worker_planning_context))
        .route("/v1/sprint-worker/runs/{id}/build-context", get(feedback_http::worker_build_context))
        .route("/v1/sprint-worker/release", post(feedback_http::worker_release))
        .route("/v1/sprint-worker/runs/{id}/transition", post(feedback_http::worker_transition))
        .route("/v1/sprint-worker/runs/{run}/items/{feedback}/comments", post(feedback_http::worker_comment))
        .route(
            "/v1/feedback/sprints/{id}/archive",
            post(feedback_http::archive),
        )
        .route(
            "/v1/feedback/sprints/{id}/restore",
            post(feedback_http::restore),
        )
        .route("/v1/feedback/items/{id}", get(feedback_http::record))
        .route(
            "/v1/feedback/images/{id}/{image}",
            get(feedback_http::image),
        )
        .route("/v1/email/accounts", get(email::accounts))
        .route("/v1/email/accounts/{id}/mailboxes", get(email::mailboxes))
        .route("/v1/email/accounts/{id}/messages", get(email::messages))
        .route(
            "/v1/email/accounts/{id}/messages/{message}",
            get(email::message),
        )
        .route("/v1/email/accounts/{id}/actions", post(email::action))
        .route("/v1/email/accounts/{id}/actions/{op}", get(email::receipt))
        .route("/v1/chat/sources", get(chat::sources))
        .route("/v1/chat/sources/{id}/conversations", get(chat::discover))
        .route(
            "/v1/chat/conversations/{id}/interrupt",
            post(chat::interrupt),
        )
        .route("/v1/chat/conversations", get(chat::list).post(chat::create))
        .route("/v1/chat/human-conversations", get(chat::human_list))
        .route("/v1/chat/human-conversations/{id}", get(chat::human_get))
        .route("/v1/chat/messages", post(chat::send))
        .route("/v1/chat/reactions", post(chat::react))
        .route("/v1/chat/conversations/{id}/reaction-capability", get(chat::reaction_capability))
        .route("/v1/chat/conversations/{id}/messages", get(chat::messages))
        .route("/v1/chat/conversations/{id}/threads", get(chat::threads))
        .route("/v1/sync", post(sync))
        .route("/v1/capabilities", get(capabilities))
        .route("/v1/live/activity", post(live::device_activity))
        .route("/v1/live/refresh", post(live::device_refresh))
        .route("/v1/live/state", get(live::device_state))
        .route("/v1/live/changes", get(live::device_changes))
        .route("/v1/live/events", get(live::device_events))
        .route("/v1/connections", get(connections))
        .route("/v1/conflicts", get(conflict_list))
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(c);
    let addr = std::env::var("POCKET_LISTEN").unwrap_or("127.0.0.1:8788".into());
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("Bind");
    eprintln!("Pocket server listening on {addr}");
    axum::serve(listener, app).await.expect("Serve");
}
