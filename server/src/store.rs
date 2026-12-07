use crate::{authorized, Config};
use axum::{
    extract::{Extension, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const CHAT_REPO: &str = "pocket-office-chat";
const REPOS: [&str; 3] = ["pocket-office-launcher", "pocket-office-freecell", CHAT_REPO];
const FRESH: Duration = Duration::from_secs(15 * 60);
const STALE: Duration = Duration::from_secs(7 * 86400);
const MAX_BODY: usize = 1024 * 1024;

pub struct Store {
    client: Client,
    github_token: Option<String>,
    connection: Option<String>,
    broker_token: Option<String>,
    broker_url: Option<Url>,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    entries: BTreeMap<&'static str, Entry>,
    rate_limit_until: Option<Instant>,
}

#[derive(Default)]
struct Entry {
    confirmed: Option<(Instant, Value)>,
    etag: Option<header::HeaderValue>,
    failure: Option<(Instant, &'static str)>,
}

impl Entry {
    fn mark_missing(&mut self, now: Instant) -> Option<&'static str> {
        // GitHub can mask authorization failures as 404. Keep a known release
        // and its original timestamp so normal stale expiry still applies.
        if self
            .confirmed
            .as_ref()
            .is_some_and(|(_, value)| !value.is_null())
        {
            self.failure = Some((now + Duration::from_secs(60), "unavailable"));
            return Some("unavailable");
        }
        self.confirmed = Some((now, Value::Null));
        self.etag = None;
        self.failure = None;
        None
    }

    fn view(&self, now: Instant, issue: Option<&str>) -> Value {
        if let Some((_, value)) = self.confirmed.as_ref().filter(|(at, _)| {
            now.saturating_duration_since(*at) < if issue.is_some() { STALE } else { FRESH }
        }) {
            return json!({"release": value, "issue": issue});
        }
        json!({"issue": issue.unwrap_or("unavailable")})
    }
}

impl Store {
    pub fn new() -> Self {
        let setting = |name| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        };
        Self {
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .build()
                .expect("App store HTTP client"),
            github_token: setting("POCKET_STORE_GITHUB_TOKEN"),
            connection: setting("POCKET_STORE_SWITCHBOARD_CONNECTION"),
            broker_token: setting("POCKET_STORE_SWITCHBOARD_TOKEN"),
            broker_url: setting("POCKET_STORE_SWITCHBOARD_URL")
                .as_deref()
                .and_then(broker_url),
            cache: Mutex::default(),
        }
    }

    async fn fetch(&self, repo: &str, etag: Option<&header::HeaderValue>) -> Fetch {
        let path = format!("repos/tader/{repo}/releases/latest");
        let request = if let Some(connection) = &self.connection {
            let (Some(url), Some(token)) = (&self.broker_url, &self.broker_token) else {
                return Fetch::Failed("permission", Duration::from_secs(60));
            };
            if !connection
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Fetch::Failed("permission", Duration::from_secs(60));
            }
            self.client
                .get(format!(
                    "{}/proxy/{connection}/https://api.github.com/{path}",
                    url.as_str().trim_end_matches('/')
                ))
                .bearer_auth(token)
        } else {
            let request = self.client.get(format!("https://api.github.com/{path}"));
            match &self.github_token {
                Some(token) => request.bearer_auth(token),
                None => request,
            }
        };
        let request = request
            .header(header::USER_AGENT, "PocketOffice-AppStore")
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        let request = match etag {
            Some(value) => request.header(header::IF_NONE_MATCH, value),
            None => request,
        };
        let Ok(response) = request.send().await else {
            return unavailable();
        };
        decode(response, repo, self.connection.is_some()).await
    }

    async fn catalog(&self) -> Value {
        // A single scan serializes GitHub requests and makes both cache and cooldown
        // shared across devices. The allowlist and transport timeouts bound the scan.
        let mut cache = self.cache.lock().await;
        let mut result = BTreeMap::new();
        for repo in REPOS {
            let now = Instant::now();
            let globally_limited = cache.rate_limit_until.is_some_and(|until| now < until);
            let entry = cache.entries.entry(repo).or_default();
            if entry
                .confirmed
                .as_ref()
                .is_some_and(|(at, _)| now.duration_since(*at) < FRESH)
            {
                result.insert(repo, entry.view(now, None));
                continue;
            }
            let issue = if globally_limited {
                Some("rate-limit")
            } else if let Some((_, issue)) = entry.failure.filter(|(until, _)| now < *until) {
                Some(issue)
            } else {
                let fetched = self.fetch(repo, entry.etag.as_ref()).await;
                let now = Instant::now();
                match fetched {
                    Fetch::Missing => entry.mark_missing(now),
                    Fetch::Confirmed(value, etag) => {
                        entry.confirmed = Some((now, value));
                        entry.etag = etag;
                        entry.failure = None;
                        None
                    }
                    Fetch::Unchanged => {
                        if let Some((at, _)) = entry.confirmed.as_mut() {
                            *at = now;
                            entry.failure = None;
                            None
                        } else {
                            entry.failure = Some((now + Duration::from_secs(30), "unavailable"));
                            Some("unavailable")
                        }
                    }
                    Fetch::RateLimited(delay) => {
                        result.insert(repo, entry.view(now, Some("rate-limit")));
                        cache.rate_limit_until = Some(now + delay);
                        continue;
                    }
                    Fetch::Failed(issue, delay) => {
                        entry.failure = Some((now + delay, issue));
                        Some(issue)
                    }
                }
            };
            result.insert(repo, entry.view(Instant::now(), issue));
        }
        let retry = cache
            .rate_limit_until
            .and_then(|until| until.checked_duration_since(Instant::now()))
            .map(|delay| (delay.as_secs() + 1).min(3600));
        json!({"releases": result, "retryAfter": retry})
    }
}

pub async fn catalog(
    State(c): State<Arc<Config>>,
    Extension(store): Extension<Arc<Store>>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&headers, &c) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(store.catalog().await),
    )
        .into_response()
}

enum Fetch {
    Confirmed(Value, Option<header::HeaderValue>),
    Unchanged,
    Missing,
    RateLimited(Duration),
    Failed(&'static str, Duration),
}

fn broker_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let host = url.host_str()?;
    let secure = url.scheme() == "https"
        || url.scheme() == "http"
            && host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
    (secure
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn unavailable() -> Fetch {
    Fetch::Failed("unavailable", Duration::from_secs(30))
}

async fn decode(mut response: reqwest::Response, repo: &str, brokered: bool) -> Fetch {
    let code = response.status();
    let headers = response.headers();
    let retry = retry_delay(headers, SystemTime::now());
    let rate_headers = headers
        .get("x-ratelimit-remaining")
        .is_some_and(|v| v == "0")
        || headers.contains_key(header::RETRY_AFTER);
    if code == StatusCode::TOO_MANY_REQUESTS || code == StatusCode::FORBIDDEN && rate_headers {
        return Fetch::RateLimited(retry);
    }
    if code == StatusCode::NOT_MODIFIED {
        return Fetch::Unchanged;
    }
    if code == StatusCode::UNAUTHORIZED {
        return Fetch::Failed("permission", Duration::from_secs(60));
    }
    if code == StatusCode::NOT_FOUND {
        // A missing broker connection also returns 404. Only accept GitHub's 404.
        if !brokered || headers.contains_key("x-github-request-id") {
            return Fetch::Missing;
        }
        return Fetch::Failed("permission", Duration::from_secs(60));
    }
    if code != StatusCode::OK && code != StatusCode::FORBIDDEN {
        return unavailable();
    }
    let etag = headers
        .get(header::ETAG)
        .filter(|v| v.len() <= 512)
        .cloned();
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= MAX_BODY - body.len() => {
                body.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            _ => return unavailable(),
        }
    }
    if code == StatusCode::FORBIDDEN {
        let secondary = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|json| json["message"].as_str().map(str::to_ascii_lowercase))
            .is_some_and(|message| message.contains("rate limit"));
        return if secondary {
            Fetch::RateLimited(retry)
        } else {
            Fetch::Failed("permission", Duration::from_secs(60))
        };
    }
    match serde_json::from_slice::<Release>(&body)
        .ok()
        .and_then(|release| release.project(repo))
    {
        Some(release) => Fetch::Confirmed(release, etag),
        None => unavailable(),
    }
}

fn retry_delay(headers: &HeaderMap, now: SystemTime) -> Duration {
    let epoch = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let number = |name| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
    };
    let retry = number("retry-after").or_else(|| {
        let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
        let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
        Some(u64::try_from(date.timestamp()).ok()?.saturating_sub(epoch))
    });
    let reset = if headers
        .get("x-ratelimit-remaining")
        .is_some_and(|v| v == "0")
    {
        number("x-ratelimit-reset").map(|reset| reset.saturating_sub(epoch))
    } else {
        None
    };
    Duration::from_secs(
        retry
            .into_iter()
            .chain(reset)
            .max()
            .unwrap_or(60)
            .clamp(1, 3600),
    )
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

impl Release {
    fn project(self, repo: &str) -> Option<Value> {
        if self.tag_name.is_empty() || self.tag_name.len() > 100 || !REPOS.contains(&repo) {
            return None;
        }
        let assets: Vec<_> = self.assets.into_iter().take(500).filter_map(|asset| {
            let name = &asset.name;
            if name.len() > 255 || !name.ends_with(".apk") ||
                !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
                return None;
            }
            let url = Url::parse(&asset.browser_download_url).ok()?;
            let mut path = url.path_segments()?;
            if !asset.browser_download_url.starts_with("https://github.com/")
                || url.as_str() != asset.browser_download_url
                    || url.query().is_some() || url.fragment().is_some()
                || path.by_ref().take(4).ne(["tader", repo, "releases", "download"])
                || percent_encoding::percent_decode_str(path.next()?).decode_utf8().ok()?.as_ref() != self.tag_name
                || path.next()? != name || path.next().is_some() {
                return None;
            }
            Some(json!({"name": name, "state": asset.state, "size": asset.size,
                "browser_download_url": asset.browser_download_url, "digest": asset.digest.unwrap_or_default()}))
        }).collect();
        Some(
            json!({"tag_name": self.tag_name, "draft": self.draft, "prerelease": self.prerelease, "assets": assets}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::Path, http::Request, routing::get, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    fn release(repo: &str) -> Value {
        json!({
            "tag_name": "v1.2.3", "draft": false, "prerelease": false,
            "assets": [{
                "name": "app.apk", "state": "uploaded", "size": 42,
                "digest": format!("sha256:{}", "a".repeat(64)),
                "browser_download_url": format!("https://github.com/tader/{repo}/releases/download/v1.2.3/app.apk")
            }]
        })
    }

    #[tokio::test]
    async fn authenticates_deduplicates_and_revalidates_while_preserving_stale_releases() {
        let phase = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let redirects = Arc::new(AtomicUsize::new(0));
        let fixture = Router::new()
            .route(
                "/unexpected",
                get({
                    let redirects = redirects.clone();
                    move || async move {
                        redirects.fetch_add(1, Ordering::SeqCst);
                    }
                }),
            )
            .route(
                "/proxy/fixture/https://api.github.com/repos/tader/{repo}/releases/latest",
                get({
                    let (phase, calls) = (phase.clone(), calls.clone());
                    move |Path(repo): Path<String>, headers: HeaderMap| async move {
                        assert!(REPOS.contains(&repo.as_str()));
                        assert_eq!(headers[header::AUTHORIZATION], "Bearer broker-fixture");
                        calls.fetch_add(1, Ordering::SeqCst);
                        match phase.load(Ordering::SeqCst) {
                            0 => ([(header::ETAG, "\"release\"")], Json(release(&repo)))
                                .into_response(),
                            1 => {
                                assert_eq!(headers[header::IF_NONE_MATCH], "\"release\"");
                                StatusCode::NOT_MODIFIED.into_response()
                            }
                            2 => (
                                StatusCode::FORBIDDEN,
                                Json(json!({"message":"Resource not accessible"})),
                            )
                                .into_response(),
                            3 => (StatusCode::FORBIDDEN, [(header::RETRY_AFTER, "7200")])
                                .into_response(),
                            4 => (StatusCode::FOUND, [(header::LOCATION, "/unexpected")])
                                .into_response(),
                            5 => (StatusCode::NOT_FOUND, [("x-github-request-id", "fixture")])
                                .into_response(),
                            6 if repo == CHAT_REPO => StatusCode::NOT_FOUND.into_response(),
                            6 => Json(release(&repo)).into_response(),
                            _ => unreachable!(),
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, fixture).await.unwrap() });
        let db_path =
            std::env::temp_dir().join(format!("store-test-{}.sqlite", uuid::Uuid::new_v4()));
        let config = Arc::new(Config {
            admin_proxy_key: String::new(),
            admin_users: vec![],
            public_url: String::new(),
            calendar_lock: Mutex::default(),
            live: crate::live::Runtime::new(),
            db: db_path.to_string_lossy().into_owned(),
            key: "device-fixture".into(),
            sprint_worker_key: String::new(),
            switchboard: base.clone(),
            switchboard_token: "unrelated-fixture".into(),
        });
        let store = Arc::new(Store {
            connection: Some("fixture".into()),
            broker_token: Some("broker-fixture".into()),
            broker_url: broker_url(&base),
            github_token: None,
            ..Store::new()
        });
        let app = Router::new()
            .route("/v1/store/catalog", get(catalog))
            .layer(Extension(store.clone()))
            .with_state(config.clone());
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/store/catalog")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let auth = app.oneshot(
            Request::builder()
                .uri("/v1/store/catalog")
                .header(header::AUTHORIZATION, "Bearer device-fixture")
                .body(Body::empty())
                .unwrap(),
        );
        let (response, first, second) = tokio::join!(auth, store.catalog(), store.catalog());
        assert_eq!(response.unwrap().status(), StatusCode::OK);
        assert_eq!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), REPOS.len());

        async fn expire(store: &Store, age: Duration) {
            let mut cache = store.cache.lock().await;
            cache.rate_limit_until = None;
            for entry in cache.entries.values_mut() {
                entry.confirmed.as_mut().unwrap().0 = Instant::now() - age;
                entry.failure = None;
            }
        }
        let replaced_admin_url = format!("{base}/unexpected");
        crate::admin::db(&config)
            .unwrap()
            .execute(
                "INSERT INTO settings (key, value) VALUES ('switchboardUrl', ?)",
                [&replaced_admin_url],
            )
            .unwrap();
        assert_eq!(crate::admin::switchboard(&config).0, replaced_admin_url);
        expire(&store, FRESH).await;
        phase.store(1, Ordering::SeqCst);
        assert_eq!(store.catalog().await, first);
        assert_eq!(calls.load(Ordering::SeqCst), 2 * REPOS.len());

        expire(&store, FRESH).await;
        phase.store(2, Ordering::SeqCst);
        let denied = store.catalog().await;
        assert_eq!(denied["releases"][REPOS[0]]["issue"], "permission");
        assert_eq!(denied["releases"][CHAT_REPO]["issue"], "permission");
        assert_eq!(
            denied["releases"][REPOS[0]]["release"],
            first["releases"][REPOS[0]]["release"]
        );
        assert!(denied["retryAfter"].is_null());
        assert_eq!(calls.load(Ordering::SeqCst), 3 * REPOS.len());

        expire(&store, FRESH).await;
        phase.store(3, Ordering::SeqCst);
        let limited = store.catalog().await;
        assert_eq!(limited["releases"][REPOS[1]]["issue"], "rate-limit");
        assert!((3599..=3600).contains(&limited["retryAfter"].as_u64().unwrap()));
        store.catalog().await;
        assert_eq!(calls.load(Ordering::SeqCst), 3 * REPOS.len() + 1);

        expire(&store, STALE).await;
        phase.store(4, Ordering::SeqCst);
        let expired = store.catalog().await;
        assert!(expired["releases"][REPOS[0]].get("release").is_none());
        assert_eq!(expired["releases"][REPOS[0]]["issue"], "unavailable");
        assert_eq!(redirects.load(Ordering::SeqCst), 0);
        expire(&store, FRESH).await;
        phase.store(5, Ordering::SeqCst);
        let ambiguous = store.catalog().await;
        assert_eq!(ambiguous["releases"][REPOS[0]]["issue"], "unavailable");
        assert_eq!(
            ambiguous["releases"][REPOS[0]]["release"],
            first["releases"][REPOS[0]]["release"]
        );
        store.cache.lock().await.entries.clear();
        let cold = store.catalog().await;
        assert_eq!(
            cold["releases"][REPOS[0]],
            json!({"release": null, "issue": null})
        );
        assert_eq!(
            cold["releases"][CHAT_REPO],
            json!({"release": null, "issue": null})
        );
        store.cache.lock().await.entries.clear();
        phase.store(6, Ordering::SeqCst);
        let restricted = store.catalog().await;
        assert_eq!(
            restricted["releases"][CHAT_REPO],
            json!({"issue": "permission"})
        );
        for repo in ["pocket-office-launcher", "pocket-office-freecell"] {
            assert!(restricted["releases"][repo]["release"].is_object());
        }
        task.abort();
        std::fs::remove_file(db_path).unwrap();
    }

    #[test]
    fn broker_destination_requires_tls_or_a_literal_loopback_address() {
        for rejected in [
            "http://switchboard.example",
            "http://192.168.1.1",
            "http://localhost",
            "https://user:secret@switchboard.example",
            "https://switchboard.example/?redirect=elsewhere",
        ] {
            assert!(broker_url(rejected).is_none(), "{rejected}");
        }
        for accepted in [
            "https://switchboard.example",
            "http://127.0.0.1:8000",
            "http://[::1]:8000",
        ] {
            assert!(broker_url(accepted).is_some(), "{accepted}");
        }
    }

    #[test]
    fn rejects_asset_urls_outside_the_repository_and_bounds_reset() {
        let mut sample = release(REPOS[0]);
        for url in [
            "https://github.com/tader/pocket-office-freecell/releases/download/v1.2.3/app.apk",
            "https://github.com@other.example/tader/pocket-office-launcher/releases/download/v1.2.3/app.apk",
            "https://github.com/tader/pocket-office-launcher/releases/download/v1.2.3/app.apk?redirect=1",
            "https://github.com/tader/pocket-office-launcher/releases/download/v1.2.3/../v1.2.3/app.apk",
        ] {
            sample["assets"][0]["browser_download_url"] = json!(url);
            let projected = serde_json::from_value::<Release>(sample.clone()).unwrap().project(REPOS[0]).unwrap();
            assert!(projected["assets"].as_array().unwrap().is_empty(), "{url}");
        }
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        headers.insert("x-ratelimit-reset", "301".parse().unwrap());
        headers.insert(header::RETRY_AFTER, "15".parse().unwrap());
        assert_eq!(
            retry_delay(&headers, UNIX_EPOCH + Duration::from_secs(1)),
            Duration::from_secs(300)
        );
    }
}
