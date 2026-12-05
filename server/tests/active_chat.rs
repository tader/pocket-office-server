//! Isolated scheduling tests; no binary/server integration changes are required.
#[path = "../src/active_chat.rs"]
mod active_chat;
use active_chat::*;
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

fn client(n: u8) -> String {
    format!("00000000-0000-4000-a000-{n:012}")
}
fn target(n: &str) -> Target {
    Target {
        connection: "account-a".into(),
        conversation: n.into(),
        thread: None,
    }
}
fn renew(c: &mut Coordinator, seq: u64, at: u64) {
    c.interest(&client(1), seq, Some(target("one")), at)
        .unwrap();
}

#[test]
fn capability_requires_explicit_false_and_the_real_read_operation() {
    assert!(needs_polling(
        &json!({"changes":{"native":false},"operations":["messaging.messages.list"]})
    ));
    for row in [
        json!({}),
        json!({"changes":{"native":true},"operations":["messaging.messages.list"]}),
        json!({"changes":{"native":false},"operations":["email.messages.list"]}),
        json!({"changes":{"native":"false"},"operations":["messaging.messages.list"]}),
    ] {
        assert!(!needs_polling(&row));
    }
}

#[test]
fn clients_share_exact_targets_but_threads_and_accounts_are_distinct() {
    let mut c = Coordinator::default();
    renew(&mut c, 1, 0);
    c.interest(&client(2), 1, Some(target("one")), 0).unwrap();
    assert_eq!(c.plan(0, |_| true).start.len(), 1);
    assert!(c.plan(50_000, |_| true).start.is_empty()); // no renewal: expired, not a tail
    let mut c = Coordinator::default();
    renew(&mut c, 1, 0);
    let mut other = target("one");
    other.thread = Some("thread/exact".into());
    c.interest(&client(2), 1, Some(other.clone()), 0).unwrap();
    let work = c.plan(0, |_| true).start;
    assert_eq!(work.len(), 2);
    assert_ne!(work[0].target, work[1].target);
    other.connection = "account-b".into();
    c.interest(&client(3), 1, Some(other), 0).unwrap();
    assert!(c.plan(0, |_| true).start.is_empty()); // global concurrency budget
}

#[test]
fn no_overlap_no_catchup_and_six_reads_per_minute_per_target() {
    let mut c = Coordinator::default();
    let mut calls = 0;
    for at in (0..60_000).step_by(1000) {
        renew(&mut c, at + 1, at);
        let plan = c.plan(at, |_| true);
        calls += plan.start.len();
        for work in plan.start {
            c.complete(&work, Ok(json!({"messages":[]})), at);
        }
    }
    assert_eq!(calls, 6);
    renew(&mut c, 100_000, 200_000);
    let slow = c.plan(200_000, |_| true).start.remove(0);
    renew(&mut c, 100_001, 220_000);
    assert!(c.plan(220_000, |_| true).start.is_empty());
    c.complete(&slow, Ok(json!({"messages":[]})), 220_000);
    assert!(c.plan(229_999, |_| true).start.is_empty());
    assert_eq!(c.plan(230_000, |_| true).start.len(), 1);
}

#[test]
fn inactive_expiry_and_out_of_order_renewals_cannot_resurrect_work() {
    let mut c = Coordinator::default();
    renew(&mut c, 1, 0);
    let work = c.plan(0, |_| true).start.remove(0);
    c.interest(&client(1), 3, None, 1).unwrap();
    renew(&mut c, 2, 2); // late old visible message
    assert_eq!(c.plan(2, |_| true).cancel, vec![work.ticket]);
    assert!(!c.complete(&work, Ok(json!({"messages":["late"]})), 2));
    assert!(c.snapshot(&target("one"), 2).is_none());
    renew(&mut c, 4, 3);
    assert!(c.plan(3, |_| true).start.is_empty()); // tab-toggle cost bound
    let work = c.plan(10_002, |_| true).start.remove(0);
    assert_eq!(c.plan(25_003, |_| true).cancel, vec![work.ticket]);
    assert!(c.plan(25_004, |_| true).start.is_empty());
}

#[test]
fn one_client_leaving_does_not_stop_another_and_snapshots_are_shared() {
    let mut c = Coordinator::default();
    renew(&mut c, 1, 0);
    c.interest(&client(2), 1, Some(target("one")), 0).unwrap();
    let work = c.plan(0, |_| true).start.remove(0);
    c.interest(&client(1), 2, None, 1).unwrap();
    assert!(c.plan(1, |_| true).cancel.is_empty());
    assert!(c.complete(&work, Ok(json!({"messages":[{"text":"private body"}]})), 1));
    assert_eq!(
        c.snapshot(&target("one"), 1).unwrap()["messages"][0]["text"],
        "private body"
    );
    let next = c.plan(10_001, |_| true).start.remove(0);
    assert!(!c.complete(
        &next,
        Ok(json!({"messages":[{"text":"private body"}]})),
        10_001
    ));
    assert!(c.snapshot(&target("one"), LEASE_MS).is_none());
}

#[test]
fn auth_requires_recovery_backoff_survives_renewals_and_healthy_targets_continue() {
    let mut c = Coordinator::default();
    renew(&mut c, 1, 0);
    let work = c.plan(0, |_| true).start.remove(0);
    c.complete(&work, Err(PollError::Paused), 0);
    renew(&mut c, 2, 10_000);
    assert!(c.plan(10_000, |_| true).start.is_empty());
    let mut healthy = target("two");
    healthy.connection = "healthy".into();
    c.interest(&client(2), 1, Some(healthy), 10_000).unwrap();
    assert_eq!(c.plan(10_000, |_| true).start.len(), 1);
    c.resume("account-a");
    let work = c
        .plan(10_000, |t| t.connection == "account-a")
        .start
        .remove(0);
    c.complete(&work, Err(PollError::RetryAfter(120_000)), 10_000);
    renew(&mut c, 3, 120_000);
    assert!(c.plan(129_999, |_| true).start.is_empty());
    assert_eq!(c.plan(130_000, |_| true).start.len(), 1);
}

#[test]
fn gate_revocation_and_reset_invalidate_in_flight_responses() {
    let mut c = Coordinator::default();
    renew(&mut c, 1, 0);
    let work = c.plan(0, |_| true).start.remove(0);
    assert_eq!(c.plan(1, |_| false).cancel, vec![work.ticket]);
    assert!(!c.complete(&work, Ok(json!({"messages":["revoked"]})), 2));
    c.reset();
    renew(&mut c, 1, 3);
    let newer = c.plan(3, |_| true).start.remove(0);
    assert_ne!(work.ticket, newer.ticket);
    assert!(!c.complete(&work, Ok(json!({"messages":["old server"]})), 4));
}

#[test]
fn invalid_and_unbounded_interests_are_rejected() {
    let mut c = Coordinator::default();
    assert!(c.interest("not-a-uuid", 1, Some(target("one")), 0).is_err());
    assert!(c.interest(&client(1), 0, Some(target("one")), 0).is_err());
    for n in 1..=32 {
        c.interest(&client(n), 1, Some(target(&n.to_string())), 0)
            .unwrap();
    }
    assert!(c
        .interest(&client(33), 1, Some(target("overflow")), 0)
        .is_err());
}

#[tokio::test]
async fn runtime_cancels_read_futures_and_notifies_without_bodies() {
    let runtime = Arc::new(Runtime::default());
    runtime.discovery(&json!({"connections":[{"id":"account-a","operations":["messaging.messages.list"],"changes":{"native":false}}]}));
    let entered = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    struct Guard(Arc<AtomicBool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let reader: Reader = {
        let entered = entered.clone();
        let dropped = dropped.clone();
        Arc::new(move |_| {
            let entered = entered.clone();
            let dropped = dropped.clone();
            Box::pin(async move {
                let _guard = Guard(dropped);
                entered.notify_one();
                std::future::pending().await
            })
        })
    };
    let count = Arc::new(AtomicUsize::new(0));
    let changed: Changed = {
        let count = count.clone();
        Arc::new(move |target| {
            assert_eq!(target.connection, "account-a");
            count.fetch_add(1, Ordering::SeqCst);
        })
    };
    let job = tokio::spawn(runtime.clone().run(reader, Arc::new(|_| true), changed));
    runtime
        .interest(&client(1), 1, Some(target("one")))
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    runtime.interest(&client(1), 2, None).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(runtime.snapshot(&target("one")).is_none());
    runtime.resume("account-a");
    runtime.reset();
    job.abort();
    let _ = job.await;
}

#[test]
fn auth_failure_cancels_other_targets_on_the_same_connection() {
    let mut c = Coordinator::default();
    renew(&mut c, 1, 0);
    c.interest(&client(2), 1, Some(target("two")), 0).unwrap();
    let work = c.plan(0, |_| true).start;
    assert_eq!(work.len(), 2);
    c.complete(&work[0], Err(PollError::Paused), 1);
    assert_eq!(c.plan(1, |_| true).cancel, vec![work[1].ticket]);
    assert!(c.plan(20_000, |_| true).start.is_empty());
}

#[tokio::test]
async fn discovered_native_support_stops_existing_reads_and_unknown_never_polls() {
    let runtime = Arc::new(Runtime::default());
    let entered = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    struct Guard(Arc<AtomicBool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let reader: Reader = {
        let entered = entered.clone();
        let dropped = dropped.clone();
        Arc::new(move |_| {
            let entered = entered.clone();
            let dropped = dropped.clone();
            Box::pin(async move {
                let _guard = Guard(dropped);
                entered.notify_one();
                std::future::pending().await
            })
        })
    };
    let job = tokio::spawn(runtime.clone().run(
        reader,
        Arc::new(|_| true),
        Arc::new(|_| panic!("cancelled read must not publish")),
    ));
    runtime
        .interest(&client(1), 1, Some(target("one")))
        .unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), entered.notified())
            .await
            .is_err()
    );
    runtime.discovery(&json!({"connections":[{"id":"account-a","operations":["messaging.messages.list"],"changes":{"native":false}}]}));
    tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    runtime.discovery(&json!({"connections":[{"id":"account-a","operations":["messaging.messages.list"],"changes":{"native":true}}]}));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!runtime.supports("account-a"));
    job.abort();
    let _ = job.await;
}

#[tokio::test]
async fn foreground_gets_and_background_polls_share_one_read_and_error_budget() {
    let runtime = Arc::new(Runtime::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let reader: Reader = {
        let calls = calls.clone();
        let started = started.clone();
        let release = release.clone();
        Arc::new(move |_| {
            let calls = calls.clone();
            let started = started.clone();
            let release = release.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                started.notify_one();
                release.notified().await;
                Ok(json!({"messages":["fixture"]}))
            })
        })
    };
    let a = {
        let runtime = runtime.clone();
        let reader = reader.clone();
        tokio::spawn(async move {
            runtime
                .read_shared(&target("one"), || reader(target("one")))
                .await
        })
    };
    started.notified().await;
    let b = {
        let runtime = runtime.clone();
        let reader = reader.clone();
        tokio::spawn(async move {
            runtime
                .read_shared(&target("one"), || reader(target("one")))
                .await
        })
    };
    release.notify_one();
    assert_eq!(a.await.unwrap().unwrap(), b.await.unwrap().unwrap());
    for _ in 0..100 {
        runtime
            .read_shared(&target("one"), || reader(target("one")))
            .await
            .unwrap();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    for _ in 0..100 {
        assert!(runtime
            .read_shared(&target("error"), || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(PollError::RetryAfter(120_000))
            })
            .await
            .is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(runtime
        .read_shared(&target("denied"), || async { Err(PollError::TargetPaused) })
        .await
        .is_err());
    assert!(runtime
        .read_shared(&target("denied"), || async {
            panic!("resource denial must stay paused")
        })
        .await
        .is_err());
}

#[tokio::test]
async fn unrelated_history_cache_pressure_cannot_bypass_an_active_targets_budget() {
    let runtime = Runtime::default();
    runtime
        .interest(&client(1), 1, Some(target("one")))
        .unwrap();
    runtime
        .read_shared(&target("one"), || async {
            Ok(json!({"messages":["original"]}))
        })
        .await
        .unwrap();
    for n in 0..100 {
        runtime
            .read_shared(&target(&format!("unrelated-{n}")), || async {
                Ok(json!({"messages":[]}))
            })
            .await
            .unwrap();
    }
    let result = runtime
        .read_shared(&target("one"), || async {
            panic!("cache eviction must not buy an extra active read")
        })
        .await
        .unwrap();
    assert_eq!(result["messages"][0], "original");
}
