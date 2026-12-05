use crate::{admin,authorized,authorized_token,Config};
use axum::{body::Bytes,extract::{Path,Query,State},http::{header,HeaderMap,StatusCode},response::{IntoResponse,Response},Json};
use serde::Deserialize;
use std::sync::Arc;
type Result<T>=std::result::Result<T,(StatusCode,String)>;
fn no_store(mut response:Response)->Response{response.headers_mut().insert(header::CACHE_CONTROL,header::HeaderValue::from_static("no-store"));response.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS,header::HeaderValue::from_static("nosniff"));response}
fn device(c:&Config,h:&HeaderMap)->Result<()>{if authorized(h,c){Ok(())}else{Err((StatusCode::UNAUTHORIZED,"Unauthorized".into()))}}
pub async fn latest(State(c):State<Arc<Config>>,h:HeaderMap)->Result<Response>{
 if !authorized(&h,&c)&&!authorized_token(&h,&c.sprint_worker_key){return Err((StatusCode::UNAUTHORIZED,"Unauthorized".into()))};let release=tokio::task::spawn_blocking(move||{let db=pocket_server::open(&c.db)?;pocket_server::apk_release::latest(&db)}).await.map_err(admin::error)?.map_err(admin::error)?;
 Ok(no_store(Json(serde_json::json!({"release":release})).into_response()))
}
pub async fn download(State(c):State<Arc<Config>>,h:HeaderMap,Path(version):Path<i64>)->Result<Response>{
 device(&c,&h)?;if version<=0{return Err(admin::error("Invalid release"))}
 let apk=tokio::task::spawn_blocking(move||{let db=pocket_server::open(&c.db)?;pocket_server::apk_release::download(&db,version)}).await.map_err(admin::error)?.map_err(admin::error)?.ok_or((StatusCode::NOT_FOUND,"Release not found".into()))?;
 Ok(no_store(([(header::CONTENT_TYPE,"application/vnd.android.package-archive")],apk).into_response()))
}
#[derive(Deserialize)]#[serde(rename_all="camelCase")]
pub struct Upload {worker_id:String,version_code:i64,version_name:String,sha256:String}
pub async fn publish(State(c):State<Arc<Config>>,h:HeaderMap,Path(run):Path<String>,Query(q):Query<Upload>,bytes:Bytes)->Result<Response>{
 if !authorized_token(&h,&c.sprint_worker_key){return Err((StatusCode::UNAUTHORIZED,"Unauthorized".into()))}
 let value=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;if pocket_server::archive::paused(&db){return Err("External writes paused".into())};pocket_server::apk_release::publish(&mut db,&run,&q.worker_id,chrono::Utc::now().timestamp_millis(),q.version_code,&q.version_name,&q.sha256,&bytes)}).await.map_err(admin::error)?.map_err(crate::feedback_http::run_error)?;
 Ok(no_store(Json(value).into_response()))
}
pub async fn publish_items(State(c):State<Arc<Config>>,h:HeaderMap,Path(release):Path<String>,Query(q):Query<Upload>,bytes:Bytes)->Result<Response>{
 if !authorized_token(&h,&c.sprint_worker_key){return Err((StatusCode::UNAUTHORIZED,"Unauthorized".into()))}
 let value=tokio::task::spawn_blocking(move||{let mut db=pocket_server::open(&c.db)?;if pocket_server::archive::paused(&db){return Err("External writes paused".into())};pocket_server::apk_release::publish_items(&mut db,&release,&q.worker_id,chrono::Utc::now().timestamp_millis(),q.version_code,&q.version_name,&q.sha256,&bytes)}).await.map_err(admin::error)?.map_err(crate::feedback_http::run_error)?;
 Ok(no_store(Json(value).into_response()))
}
