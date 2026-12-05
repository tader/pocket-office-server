//! Agent reads and explicit sprint lifecycle actions, using the same device bearer authorization as sync.
use crate::{admin, authorized, Config};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::sync::Arc;
type Result<T> = std::result::Result<T, (StatusCode, String)>;
fn check(c: &Config, h: &HeaderMap) -> Result<()> {
    if authorized(h, c) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "Unauthorized".into()))
    }
}
fn check_worker(c:&Config,h:&HeaderMap)->Result<()>{if crate::authorized_token(h,&c.sprint_worker_key){Ok(())}else{Err((StatusCode::UNAUTHORIZED,"Unauthorized".into()))}}
fn check_read(c:&Config,h:&HeaderMap)->Result<()>{if authorized(h,c)||crate::authorized_token(h,&c.sprint_worker_key){Ok(())}else{Err((StatusCode::UNAUTHORIZED,"Unauthorized".into()))}}
fn now_ms()->i64{chrono::Utc::now().timestamp_millis()}
fn worker_db(c:&Config)->std::result::Result<rusqlite::Connection,String>{let db=pocket_server::open(&c.db)?;if pocket_server::archive::paused(&db){return Err("External writes paused".into())}Ok(db)}
fn private(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("x-content-type-options", "nosniff".parse().unwrap());
    response
}
pub async fn sprints(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Query(q): Query<admin::SprintListQuery>,
) -> Result<Response> {
    check_read(&c, &h)?;
    if q.archived.as_deref().is_some_and(|v| v != "all") {
        return Err(admin::error("Invalid archive filter"));
    }
    Ok(private(
        Json(
            pocket_server::feedback_plan::all_sprints(&c.db, q.archived.is_some())
                .map_err(admin::error)?,
        )
        .into_response(),
    ))
}

pub async fn sprint(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    check_read(&c, &h)?;
    Ok(private(
        Json(
            pocket_server::feedback_plan::sprint(&c.db, &id)
                .map_err(|e| (StatusCode::NOT_FOUND, e))?,
        )
        .into_response(),
    ))
}
pub async fn record(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    check_read(&c, &h)?;
    Ok(private(
        Json(
            pocket_server::feedback_plan::record(&c.db, &id)
                .map_err(|e| (StatusCode::NOT_FOUND, e))?,
        )
        .into_response(),
    ))
}
pub async fn image(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(ids): Path<(String, String)>,
) -> Result<Response> {
    check_read(&c, &h)?;
    Ok(private(admin::feedback_image(State(c), Path(ids)).await?))
}

pub(crate) fn run_error(error:String)->(StatusCode,String){
    let status=if error=="External writes paused"{StatusCode::SERVICE_UNAVAILABLE}else if error.contains("changed")||error.contains("conflict")||error.contains("already")||error.contains("lease")||error.contains("Unanswered"){StatusCode::CONFLICT}else if error.contains("not found"){StatusCode::NOT_FOUND}else{StatusCode::BAD_REQUEST};
    (status,error)
}
fn field<'a>(v:&'a serde_json::Value,key:&str)->Result<&'a str>{v[key].as_str().ok_or_else(||admin::error(format!("Missing {key}")))}

pub async fn planning(State(c):State<Arc<Config>>,h:HeaderMap)->Result<Response>{
    check(&c,&h)?;let value=tokio::task::spawn_blocking(move||pocket_server::feedback_plan::read(&c.db)).await.map_err(admin::error)?.map_err(admin::error)?;
    Ok(private(Json(value).into_response()))
}
pub async fn save_planning(State(c):State<Arc<Config>>,h:HeaderMap,Json(body):Json<serde_json::Value>)->Result<Response>{
    check(&c,&h)?;let value=tokio::task::spawn_blocking(move||pocket_server::feedback_plan::save(&c.db,&body)).await.map_err(admin::error)?.map_err(|e|if e.starts_with("Planning gewijzigd"){(StatusCode::CONFLICT,e)}else{admin::error(e)})?;
    Ok(private(Json(value).into_response()))
}

pub async fn start_run(State(c):State<Arc<Config>>,h:HeaderMap,Path(sprint):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check(&c,&h)?;
    let id=field(&v,"id")?.to_owned();let op=field(&v,"opId")?.to_owned();let revision=v["planningRevision"].as_i64().ok_or_else(||admin::error("Missing planningRevision"))?;
    let result=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;pocket_server::sprint_run::start(&mut db,&id,&sprint,&op,revision)}).await.map_err(admin::error)?.map_err(run_error)?;
    Ok(private(Json(result).into_response()))
}
pub async fn get_run(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>)->Result<Response>{
    check_read(&c,&h)?;let result=tokio::task::spawn_blocking(move||{let db=pocket_server::open(&c.db)?;pocket_server::sprint_run::get(&db,&id)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn list_runs(State(c):State<Arc<Config>>,h:HeaderMap,Query(q):Query<std::collections::HashMap<String,String>>)->Result<Response>{
    check_read(&c,&h)?;let cursor=q.get("after").map(|v|v.parse::<i64>().map_err(admin::error)).transpose()?.unwrap_or(0);
    let result=tokio::task::spawn_blocking(move||{let db=pocket_server::open(&c.db)?;pocket_server::sprint_run::list(&db,cursor)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn approve_run(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check(&c,&h)?;let op=field(&v,"opId")?.to_owned();let hash=field(&v,"planHash")?.to_owned();let revision=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;
    let result=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;pocket_server::sprint_run::approve(&mut db,&id,&op,revision,&hash)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn run_comments(State(c):State<Arc<Config>>,h:HeaderMap,Path((run,feedback)):Path<(String,String)>,Query(q):Query<std::collections::HashMap<String,String>>)->Result<Response>{
    check_read(&c,&h)?;let cursor=q.get("after").map(|v|v.parse::<i64>().map_err(admin::error)).transpose()?.unwrap_or(0);
    let result=tokio::task::spawn_blocking(move||{let db=pocket_server::open(&c.db)?;pocket_server::sprint_run::comments(&db,&run,&feedback,cursor)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_claim(State(c):State<Arc<Config>>,h:HeaderMap,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    let planning_only=match v.get("planningOnly"){None=>false,Some(serde_json::Value::Bool(b))=>*b,_=>return Err(admin::error("Invalid planningOnly"))};
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_run::claim_matching(&mut db,&worker,now_ms(),60_000,planning_only)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"claim":result})).into_response()))
}
pub async fn worker_item_claim(State(c):State<Arc<Config>>,h:HeaderMap,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;let now=now_ms();let id=pocket_server::sprint_items::claim(&mut db,&worker,now,60_000)?;let item=id.map(|id|pocket_server::sprint_items::get_claimed(&db,&id,&worker,now)).transpose()?;Ok::<_,String>(serde_json::json!({"claim":item}))}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_item_actions(State(c):State<Arc<Config>>,h:HeaderMap)->Result<Response>{
    check_worker(&c,&h)?;let result=tokio::task::spawn_blocking(move||{let db=worker_db(&c)?;pocket_server::sprint_items::next_actions(&db)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_item_renew(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let db=worker_db(&c)?;let now=now_ms();pocket_server::sprint_items::renew(&db,&id,&worker,now,60_000)?;pocket_server::sprint_items::get_claimed(&db,&id,&worker,now)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_item_context(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::context(&mut db,&id,&worker,now_ms())}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_item_transition(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let next=field(&v,"state")?.to_owned();let rev=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::transition(&mut db,&id,&worker,now_ms(),rev,&next)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_plan(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let op=field(&v,"opId")?.to_owned();let rev=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;let plan=v.get("plan").cloned().ok_or_else(||admin::error("Missing plan"))?;
    let hash=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::submit_plan(&mut db,&id,&worker,now_ms(),rev,&plan,&op)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"planHash":hash})).into_response()))
}
pub async fn worker_item_build_complete(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let op=field(&v,"opId")?.to_owned();let base=field(&v,"baseCommit")?.to_owned();let commit=field(&v,"commit")?.to_owned();let revision=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::complete_build(&mut db,&id,&worker,now_ms(),revision,&base,&commit,&op)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_questions(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let message=field(&v,"id")?.to_owned();let rev=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;let body=v.get("body").cloned().ok_or_else(||admin::error("Missing body"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::ask(&mut db,&id,&worker,now_ms(),rev,&message,&body)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_progress(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let message=field(&v,"id")?.to_owned();let text=field(&v,"text")?.to_owned();
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::progress(&mut db,&id,&worker,now_ms(),&message,&text)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_fail(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let message=field(&v,"id")?.to_owned();let text=field(&v,"text")?.to_owned();let revision=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::fail(&mut db,&id,&worker,now_ms(),revision,&message,&text)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_integration_head(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let commit=field(&v,"commit")?.to_owned();
    tokio::task::spawn_blocking(move||{let db=worker_db(&c)?;pocket_server::sprint_items::initialize_head(&db,&id,&commit)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_get_integration_head(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>)->Result<Response>{
    check_worker(&c,&h)?;let value=tokio::task::spawn_blocking(move||{let db=worker_db(&c)?;pocket_server::sprint_items::integration_head(&db,&id)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(value).into_response()))
}
pub async fn worker_item_integration_claim(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    let claimed=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::claim_integration(&mut db,&id,&worker,now_ms(),60_000)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"claimed":claimed})).into_response()))
}
pub async fn worker_item_integration_context(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let db=worker_db(&c)?;pocket_server::sprint_items::integration_context(&db,&id,&worker,now_ms())}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_item_integration_fail(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let message=field(&v,"id")?.to_owned();let text=field(&v,"text")?.to_owned();let revision=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::fail_integration(&mut db,&id,&worker,now_ms(),revision,&message,&text)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_integration_questions(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let message=field(&v,"id")?.to_owned();let rev=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;let body=v.get("body").cloned().ok_or_else(||admin::error("Missing body"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::ask_integration(&mut db,&id,&worker,now_ms(),rev,&message,&body)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_integration_finish(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let op=field(&v,"opId")?.to_owned();let base=field(&v,"baseCommit")?.to_owned();let commit=field(&v,"commit")?.to_owned();let revision=v["revision"].as_i64().ok_or_else(||admin::error("Missing revision"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_items::finish_integration(&mut db,&id,&worker,now_ms(),revision,&base,&commit,&op)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_release_auto(State(c):State<Arc<Config>>,h:HeaderMap,Path(run):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let id=field(&v,"id")?.to_owned();let op=field(&v,"opId")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_releases::request(&mut db,&run,&id,&op,true)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_item_release_claim(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;let now=now_ms();pocket_server::sprint_releases::claim(&mut db,&id,&worker,now,60_000)?;pocket_server::sprint_releases::get_claimed(&db,&id,&worker,now)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_item_release_attention(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();
    tokio::task::spawn_blocking(move||{let db=worker_db(&c)?;pocket_server::sprint_releases::require_attention(&db,&id,&worker,now_ms())}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_release_prepare(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let commit=field(&v,"commit")?.to_owned();let sha=field(&v,"sha256")?.to_owned();let version=v["versionCode"].as_i64().ok_or_else(||admin::error("Missing versionCode"))?;
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_releases::prepare(&mut db,&id,&worker,now_ms(),&commit,version,&sha)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_item_release_finish(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let op=field(&v,"opId")?.to_owned();
    tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_releases::finish(&mut db,&id,&worker,now_ms(),&op)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"ok":true})).into_response()))
}
pub async fn worker_planning_context(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>)->Result<Response>{
    check_worker(&c,&h)?;
    let result=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;pocket_server::sprint_run::planning_context(&mut db,&id)}).await.map_err(admin::error)?.map_err(run_error)?;
    Ok(private(Json(result).into_response()))
}
pub async fn worker_build_context(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>)->Result<Response>{
    check_worker(&c,&h)?;
    let result=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;pocket_server::sprint_run::build_context(&mut db,&id)}).await.map_err(admin::error)?.map_err(run_error)?;
    Ok(private(Json(result).into_response()))
}
pub async fn worker_release(State(c):State<Arc<Config>>,h:HeaderMap,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let run=field(&v,"runId")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_run::release(&mut db,&worker,&run)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(serde_json::json!({"released":result})).into_response()))
}
pub async fn worker_transition(State(c):State<Arc<Config>>,h:HeaderMap,Path(id):Path<String>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let request=v.get("request").cloned().ok_or_else(||admin::error("Missing request"))?;if request["id"].as_str()!=Some(id.as_str()){return Err(admin::error("Run ID mismatch"))}
    if request["state"]=="done"{let actual=option_env!("POCKET_BUILD_COMMIT").unwrap_or("");if actual.is_empty()||request["payload"]["buildCommit"].as_str()!=Some(actual){return Err((StatusCode::CONFLICT,"Running server build does not match sprint commit".into()))}}
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_run::save_claimed(&mut db,&request,&worker,now_ms())}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn worker_comment(State(c):State<Arc<Config>>,h:HeaderMap,Path((run,feedback)):Path<(String,String)>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check_worker(&c,&h)?;let worker=field(&v,"workerId")?.to_owned();let id=field(&v,"id")?.to_owned();let body=v.get("body").cloned().ok_or_else(||admin::error("Missing body"))?;
    let result=tokio::task::spawn_blocking(move||{let mut db=worker_db(&c)?;pocket_server::sprint_run::comment_claimed(&mut db,&run,&feedback,&id,&worker,now_ms(),&body)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn add_run_comment(State(c):State<Arc<Config>>,h:HeaderMap,Path((run,feedback)):Path<(String,String)>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check(&c,&h)?;let id=field(&v,"id")?.to_owned();let body=v.get("body").cloned().ok_or_else(||admin::error("Missing body"))?;
    let result=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;pocket_server::sprint_run::comment(&mut db,&run,&feedback,&id,"user",&body)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}
pub async fn answer_run_question(State(c):State<Arc<Config>>,h:HeaderMap,Path((run,feedback)):Path<(String,String)>,Json(v):Json<serde_json::Value>)->Result<Response>{
    check(&c,&h)?;let id=field(&v,"id")?.to_owned();let question=field(&v,"questionCommentId")?.to_owned();let key=field(&v,"questionId")?.to_owned();let value=field(&v,"value")?.to_owned();
    let result=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;pocket_server::sprint_run::answer(&mut db,&run,&feedback,&id,&question,&key,&value)}).await.map_err(admin::error)?.map_err(run_error)?;Ok(private(Json(result).into_response()))
}

pub async fn archive(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(v): Json<serde_json::Value>,
) -> Result<Response> {
    lifecycle(c, h, id, true, v).await
}
pub async fn restore(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(v): Json<serde_json::Value>,
) -> Result<Response> {
    lifecycle(c, h, id, false, v).await
}
async fn lifecycle(
    c: Arc<Config>,
    h: HeaderMap,
    id: String,
    archive: bool,
    v: serde_json::Value,
) -> Result<Response> {
    check(&c, &h)?;
    let result = tokio::task::spawn_blocking(move || {
        pocket_server::feedback_plan::lifecycle(&c.db, &id, archive, &v)
    })
    .await
    .map_err(admin::error)?
    .map_err(admin::feedback_lifecycle_error)?;
    Ok(private(Json(result).into_response()))
}

/// Feedback capture/sync is a distinct negotiated protocol from backlog management.
pub fn capability_fields() -> serde_json::Value {
    serde_json::json!({"feedbackCaptureProtocol":1,"feedbackSyncProtocol":1,
        "feedbackBlobProtocol":1,"feedbackMaxImageBytes":3*1024*1024,
        "feedbackImageTypes":["image/png","image/jpeg","image/webp"]})
}
pub async fn capabilities(State(c): State<Arc<Config>>, h: HeaderMap) -> Result<Response> {
    check(&c, &h)?;
    Ok(private(Json(capability_fields()).into_response()))
}
/// Bearer upload shares validation, note binding, replay and orphan retention with admin uploads.
pub async fn upload(
    State(c): State<Arc<Config>>,
    h: HeaderMap,
    Path(ids): Path<(String, String)>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Result<Response> {
    check(&c, &h)?;
    Ok(private(
        admin::upload_image(State(c), Path(ids), Query(q), h, body)
            .await?
            .into_response(),
    ))
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use axum::body::{to_bytes, Bytes};
    use serde_json::{json, Value};
    fn config() -> Arc<Config> {
        Arc::new(Config {
            admin_proxy_key: String::new(),
            admin_users: vec![],
            public_url: String::new(),
            calendar_lock: tokio::sync::Mutex::new(()),
            live: crate::live::Runtime::new(),
            db: std::env::temp_dir()
                .join(format!("feedback-parity-{}.sqlite", uuid::Uuid::new_v4()))
                .to_string_lossy()
                .into(),
            key: "fixture-device".into(),
            sprint_worker_key: String::new(),
            switchboard: String::new(),
            switchboard_token: String::new(),
        })
    }
    fn headers(mime: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", "Bearer fixture-device".parse().unwrap());
        h.insert("content-type", mime.parse().unwrap());
        h
    }
    #[tokio::test]
    async fn device_planning_uses_device_auth_and_replays_identical_operation(){
        let c=config();assert_eq!(planning(State(c.clone()),HeaderMap::new()).await.unwrap_err().0,StatusCode::UNAUTHORIZED);
        let response=planning(State(c.clone()),headers("application/json")).await.unwrap();
        let current:Value=serde_json::from_slice(&to_bytes(response.into_body(),16384).await.unwrap()).unwrap();
        let request=json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":current["revision"],"plan":current["plan"]});
        assert_eq!(save_planning(State(c.clone()),HeaderMap::new(),Json(request.clone())).await.unwrap_err().0,StatusCode::UNAUTHORIZED);
        let result=save_planning(State(c.clone()),headers("application/json"),Json(request.clone())).await.unwrap();
        let first:Value=serde_json::from_slice(&to_bytes(result.into_body(),16384).await.unwrap()).unwrap();
        let result=save_planning(State(c),headers("application/json"),Json(request)).await.unwrap();
        assert_eq!(first,serde_json::from_slice::<Value>(&to_bytes(result.into_body(),16384).await.unwrap()).unwrap());
    }
    #[tokio::test]
    async fn sprint_run_endpoints_require_auth_and_preserve_replay(){
        let c=config();let sprint=uuid::Uuid::new_v4().to_string();let feedback=uuid::Uuid::new_v4().to_string();let run=uuid::Uuid::new_v4().to_string();let op=uuid::Uuid::new_v4().to_string();
        let db=pocket_server::open(&c.db).unwrap();
        db.execute("INSERT INTO entities VALUES(?,'feedback',?,1,0)",rusqlite::params![feedback,json!({"text":"Fixture","status":"open"}).to_string()]).unwrap();
        db.execute("UPDATE feedback_planning SET revision=1,plan=? WHERE id=1",[json!({"inbox":[],"sprints":[{"id":sprint,"name":"Fixture","items":[feedback]}],"backlog":[]}).to_string()]).unwrap();drop(db);
        let body=json!({"id":run,"opId":op,"planningRevision":1});
        assert_eq!(start_run(State(c.clone()),HeaderMap::new(),Path(sprint.clone()),Json(body.clone())).await.unwrap_err().0,StatusCode::UNAUTHORIZED);
        let first=start_run(State(c.clone()),headers("application/json"),Path(sprint.clone()),Json(body.clone())).await.unwrap();
        assert_eq!(first.headers().get("cache-control").unwrap(),"no-store");
        let first:Value=serde_json::from_slice(&to_bytes(first.into_body(),16384).await.unwrap()).unwrap();
        let replay=start_run(State(c.clone()),headers("application/json"),Path(sprint),Json(body)).await.unwrap();
        assert_eq!(first,serde_json::from_slice::<Value>(&to_bytes(replay.into_body(),16384).await.unwrap()).unwrap());
        let got=get_run(State(c.clone()),headers("application/json"),Path(run)).await.unwrap();
        assert_eq!(first,serde_json::from_slice::<Value>(&to_bytes(got.into_body(),16384).await.unwrap()).unwrap());
    }
    #[tokio::test]
    async fn worker_credential_is_separate_and_lease_is_required(){
        let mut c=config();Arc::get_mut(&mut c).unwrap().sprint_worker_key="fixture-worker".into();
        let sprint=uuid::Uuid::new_v4().to_string();let run=uuid::Uuid::new_v4().to_string();let worker=uuid::Uuid::new_v4().to_string();
        let db=pocket_server::open(&c.db).unwrap();db.execute("INSERT INTO sprint_runs VALUES(?,?,1,'queued','{}')",rusqlite::params![run,sprint]).unwrap();drop(db);
        let mut wh=HeaderMap::new();wh.insert("authorization","Bearer fixture-worker".parse().unwrap());
        assert_eq!(worker_claim(State(c.clone()),headers("application/json"),Json(json!({"workerId":worker}))).await.unwrap_err().0,StatusCode::UNAUTHORIZED);
        assert_eq!(approve_run(State(c.clone()),wh.clone(),Path(run.clone()),Json(json!({"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"planHash":"x"}))).await.unwrap_err().0,StatusCode::UNAUTHORIZED);
        let other=uuid::Uuid::new_v4().to_string();let request=json!({"id":run,"sprintId":sprint,"opId":uuid::Uuid::new_v4().to_string(),"revision":1,"state":"planning","payload":{}});
        assert!(worker_transition(State(c.clone()),wh.clone(),Path(run.clone()),Json(json!({"workerId":other,"request":request}))).await.is_err());
        worker_claim(State(c.clone()),wh.clone(),Json(json!({"workerId":worker}))).await.unwrap();
        let result=worker_transition(State(c.clone()),wh,Path(run),Json(json!({"workerId":worker,"request":request}))).await.unwrap();
        let result:Value=serde_json::from_slice(&to_bytes(result.into_body(),16384).await.unwrap()).unwrap();assert_eq!(result["state"],"planning");
    }
    async fn send(
        c: Arc<Config>,
        note: &str,
        image: &str,
        h: HeaderMap,
        bytes: &[u8],
    ) -> Result<Response> {
        upload(
            State(c),
            h,
            Path((note.into(), image.into())),
            Query(std::collections::HashMap::new()),
            Bytes::copy_from_slice(bytes),
        )
        .await
    }
    #[tokio::test]
    async fn bearer_upload_replay_binding_validation_and_note_commit() {
        let c = config();
        let note = uuid::Uuid::new_v4().to_string();
        let image = uuid::Uuid::new_v4().to_string();
        let png = b"\x89PNG\r\n\x1a\nfixture";
        assert_eq!(
            send(c.clone(), &note, &image, HeaderMap::new(), png)
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
        let first = send(c.clone(), &note, &image, headers("image/png"), png)
            .await
            .unwrap();
        let receipt: Value =
            serde_json::from_slice(&to_bytes(first.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(receipt["id"], image);
        send(c.clone(), &note, &image, headers("image/png"), png)
            .await
            .unwrap();
        assert!(
            send(c.clone(), "another-note", &image, headers("image/png"), png)
                .await
                .is_err()
        );
        assert!(send(
            c.clone(),
            &note,
            &image,
            headers("image/png"),
            b"\x89PNG\r\n\x1a\nchanged"
        )
        .await
        .is_err());
        assert!(send(
            c.clone(),
            &note,
            &uuid::Uuid::new_v4().to_string(),
            headers("image/jpeg"),
            png
        )
        .await
        .is_err());
        assert!(send(
            c.clone(),
            &note,
            &uuid::Uuid::new_v4().to_string(),
            headers("image/png"),
            &vec![0; 3 * 1024 * 1024 + 1]
        )
        .await
        .is_err());
        let change = pocket_server::Change {
            op_id: uuid::Uuid::new_v4().to_string(),
            entity_id: note.clone(),
            base_revision: 0,
            kind: "feedback".into(),
            deleted: false,
            checkpoint_reason: None,
            payload: json!({"text":"fixture","context":{},"image":"","attachments":[receipt]}),
        };
        let mut wrong_note = change.clone();
        wrong_note.op_id = uuid::Uuid::new_v4().to_string();
        wrong_note.entity_id = "another-note".into();
        assert!(pocket_server::exchange_client(&c.db, 0, vec![wrong_note]).is_err());
        let first = pocket_server::exchange_client(&c.db, 0, vec![change.clone()]).unwrap();
        let replay = pocket_server::exchange_client(&c.db, 0, vec![change]).unwrap();
        assert_eq!(first["receipts"], replay["receipts"]);
        let db = pocket_server::open(&c.db).unwrap();
        let used: i64 = db
            .query_row(
                "SELECT used FROM feedback_images WHERE id=?",
                [&image],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(used, 1);
        drop(db);
        let caps = capabilities(State(c.clone()), headers("image/png"))
            .await
            .unwrap();
        let v: Value =
            serde_json::from_slice(&to_bytes(caps.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(v["feedbackBlobProtocol"], 1);
        assert_eq!(
            capabilities(State(c.clone()), HeaderMap::new())
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    #[tokio::test]
    async fn expired_unused_upload_can_be_replayed_with_the_same_identity() {
        let c = config();
        for (mime, bytes) in [
            ("image/jpeg", vec![255, 216, 255, 0]),
            ("image/webp", b"RIFFxxxxWEBPfixture".to_vec()),
        ] {
            let image = uuid::Uuid::new_v4().to_string();
            send(c.clone(), "note", &image, headers(mime), &bytes)
                .await
                .unwrap();
            pocket_server::open(&c.db)
                .unwrap()
                .execute("UPDATE feedback_images SET created=0 WHERE id=?", [&image])
                .unwrap();
            send(c.clone(), "note", &image, headers(mime), &bytes)
                .await
                .unwrap();
        }
    }
}
