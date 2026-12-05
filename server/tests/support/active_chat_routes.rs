//! In-process Axum handler + real SQLite fixture. No localhost socket required.
//! Included by the server binary's cfg(test), not a standalone integration target.
#[cfg(test)]
mod route {
    use axum::{
        extract::State,
        http::{HeaderMap, StatusCode},
        Json,
    };
    use serde_json::json;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn authenticated_interest_resolves_exact_targets_and_coalesces_source_aliases() {
        let _serial=crate::chat::SOURCE_TEST_LOCK.lock().await;
        let dir = std::env::temp_dir().join(format!("active-chat-route-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let sources = dir.join("sources.json");
        std::fs::write(&sources, json!([
            {"id":"alias-a","connection":"remote","kind":"human","label":"No provider name","contract":true,"enabled":true,"allowSend":false},
            {"id":"alias-b","connection":"remote","kind":"human","label":"Another alias","contract":true,"enabled":true,"allowSend":false},
            {"id":"disabled","connection":"remote","kind":"human","label":"Disabled","contract":true,"enabled":false},
            {"id":"legacy","connection":"remote","kind":"agent","label":"Existing agent"}
        ]).to_string()).unwrap();
        let old = std::env::var_os("POCKET_CHAT_SOURCES");
        std::env::set_var("POCKET_CHAT_SOURCES", &sources);
        struct Cleanup {
            dir: std::path::PathBuf,
            old: Option<std::ffi::OsString>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(value) = &self.old {
                    std::env::set_var("POCKET_CHAT_SOURCES", value);
                } else {
                    std::env::remove_var("POCKET_CHAT_SOURCES");
                }
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
        let _cleanup = Cleanup {
            dir: dir.clone(),
            old,
        };
        let config = Arc::new(crate::Config {
            admin_proxy_key: String::new(),
            admin_users: vec![],
            public_url: String::new(),
            calendar_lock: tokio::sync::Mutex::new(()),
            live: crate::live::Runtime::new(),
            db: dir.join("fixture.sqlite").to_string_lossy().into_owned(),
            key: "fixture".into(),
            sprint_worker_key: String::new(),
            switchboard: String::new(),
            switchboard_token: String::new(),
        });
        let db = crate::chat::db(&config).unwrap();
        for (id, source) in [
            ("a", "alias-a"),
            ("b", "alias-b"),
            ("off", "disabled"),
            ("agent", "legacy"),
        ] {
            db.execute(
                "INSERT INTO chat_conversations VALUES(?,?,?,?)",
                rusqlite::params![id, source, "opaque/target", "Fixture"],
            )
            .unwrap();
        }
        drop(db);
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer fixture".parse().unwrap());
        let client_a = uuid::Uuid::new_v4().to_string();
        let client_b = uuid::Uuid::new_v4().to_string();
        let body = json!({"clientId":client_a,"sequence":1,"conversationId":"a","threadId":"opaque/thread"});
        assert_eq!(
            crate::chat::active_interest(
                State(config.clone()),
                HeaderMap::new(),
                Json(body.clone())
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::UNAUTHORIZED
        );
        for bad in [
            json!({"clientId":"invalid","sequence":1}),
            json!({"clientId":client_a,"sequence":0}),
            json!({"clientId":client_a,"sequence":1,"conversationId":"off"}),
            json!({"clientId":client_a,"sequence":1,"conversationId":"agent"}),
            json!({"clientId":client_a,"sequence":1,"threadId":"orphan"}),
            json!({"clientId":client_a,"sequence":1,"conversationId":"a","threadId":""}),
        ] {
            assert_eq!(
                crate::chat::active_interest(State(config.clone()), headers.clone(), Json(bad))
                    .await
                    .unwrap_err()
                    .0,
                StatusCode::BAD_REQUEST
            );
        }
        let _ = crate::chat::active_interest(
            State(config.clone()),
            headers.clone(),
            Json(body.clone()),
        )
        .await
        .unwrap();
        let _ = crate::chat::active_interest(State(config.clone()), headers.clone(), Json(json!({"clientId":client_b,"sequence":1,"conversationId":"b","threadId":"opaque/thread"}))).await.unwrap();
        config.live.active_chat.discovery(&json!({"connections":[{"id":"remote","operations":["messaging.messages.list"],"changes":{"native":false}}]}));
        let calls = Arc::new(AtomicUsize::new(0));
        let ready = Arc::new(tokio::sync::Notify::new());
        let reader: crate::active_chat::Reader = {
            let calls = calls.clone();
            Arc::new(move |target| {
                let calls = calls.clone();
                Box::pin(async move {
                    assert_eq!(target.connection, "remote");
                    assert_eq!(target.conversation, "opaque/target");
                    assert_eq!(target.thread.as_deref(), Some("opaque/thread"));
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"messages":[{"text":"PRIVATE"}]}))
                })
            })
        };
        let changed: crate::active_chat::Changed = {
            let ready = ready.clone();
            Arc::new(move |_| ready.notify_one())
        };
        let job = tokio::spawn(config.live.active_chat.clone().run(
            reader,
            Arc::new(|_| true),
            changed,
        ));
        tokio::time::timeout(std::time::Duration::from_secs(2), ready.notified())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        for client in [&client_a, &client_b] {
            let _ = crate::chat::active_interest(
                State(config.clone()),
                headers.clone(),
                Json(json!({"clientId":client,"sequence":2})),
            )
            .await
            .unwrap();
        }
        // A stale visible request is accepted as an idempotent no-op, not renewed.
        let _ = crate::chat::active_interest(State(config.clone()), headers, Json(body))
            .await
            .unwrap();
        assert!(config
            .live
            .active_chat
            .snapshot(&crate::active_chat::Target {
                connection: "remote".into(),
                conversation: "opaque/target".into(),
                thread: Some("opaque/thread".into())
            })
            .is_none());
        job.abort();
        let _ = job.await;
    }
}
